//! GPU Scene Cache, Vulkan 1.3 Dynamic Rendering Pipeline Cache, and Frame Render Targets.

use crate::blackboard::RenderImageResource;
use crate::geometry_streaming::GeometryStreamingSystem;
use crate::rdg::RdgAliasRegion;
use crate::snapshot::{
    CAMERA_FLAG_RESET_HISTORY, FAR_SHADOW_MIN_RADIUS_M, GpuAssemblyPart, GpuAtmosphereParams,
    GpuCamera, GpuDrawInstance, GpuFeedbackPacket, GpuInstancePatch, GpuLight, GpuMaterial,
    GpuMeshTableEntry, GpuPrevModel, GpuVertex, GpuVisFrameDesc, GpuVsmFrame,
    INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR, INST_FLAG_CLUSTER_LOD,
    INST_FLAG_FOLIAGE, INST_FLAG_HLOD_PROXY, INST_FLAG_TOMBSTONE, INST_FLAG_VSM_STATIC_SKIN,
    INST_FLAG_WATER, MESH_FLAG_INDEX_U16, MESH_FLAG_VOXEL_DAG, RenderSnapshot, encode_material_gpu,
    mat4_to_rows3, pack_oct_normal_snorm16x2, pack_skin_vertex, pack_unorm8x4,
};
use crate::virtual_texture::VirtualTextureSystem;
use crate::{cluster_args, shaders};
use anyhow::Result;
use ash::vk;
use engine_assets::{
    AssetRegistry, GpuWorldSurfaceParams, MaterialAsset, MeshAsset, NaniteAssemblyAsset,
    TextureUsage, is_dag_eligible_mesh, is_voxel_dag_mesh, load_or_bake_paged_dag_metadata,
};
use engine_assets::{MaterialKey, MaterialParameters, TextureAsset, TextureSet};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, MAX_FRAMES_IN_FLIGHT, StagingCopyCmd,
    StagingRingBuffer, TransientMemoryHeap, VulkanDevice, align_up_u64,
};
use engine_world::{ClusterGeometryComponent, GeometryMode};
use gpu_allocator::MemoryLocation;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::Arc;

/// Per-mesh GPU handle record:
/// - Traditional VS/FS meshes (`dag_asset_id == None`) own `vertex_buf`, optional `skin_buf`, and `index_buf`.
/// - Paged Virtual Geometry DAG meshes (`dag_asset_id == Some(id)`) own **ZERO** full-asset vertex/skin/index
///   buffers — all cluster payloads stream on demand through `GeometryStreamingSystem` (64/128 KiB pools)!
pub struct GpuMeshBuffers {
    pub vertex_buf: Option<GpuBuffer>,
    pub skin_buf: Option<GpuBuffer>,
    pub index_buf: Option<GpuBuffer>,
    pub index_type: vk::IndexType,
    pub index_count: u32,
    pub mesh_idx: u32,
    pub bvh_depth: u32,
    pub dag_asset_id: Option<u32>,
    pub has_voxel_bricks: bool,
}

pub type MeshDrawInfo = (u32, vk::Buffer, vk::IndexType, u32, bool, u32);

impl GpuMeshBuffers {
    fn draw_info(&self) -> MeshDrawInfo {
        (
            self.mesh_idx,
            self.index_buf
                .as_ref()
                .map_or(vk::Buffer::null(), |b| b.handle),
            self.index_type,
            self.index_count,
            self.dag_asset_id.is_some(),
            self.bvh_depth,
        )
    }
}

pub struct RenderPipelines {
    device: Arc<VulkanDevice>,
    pub gpu_scene_scatter: vk::Pipeline,
    pub cull_frustum: vk::Pipeline,
    pub hiz_build: vk::Pipeline,
    /// Decoupled UE 5.7 Geometry-Only VisBuffer64 + Depth Pipeline (ZERO GBuffer attachments!)
    pub geometry_vis: vk::Pipeline,
    pub shadow_depth: vk::Pipeline,
    /// Nanite-Grade Cluster DAG + 8-Way Spatial BVH + `VK_EXT_mesh_shader` + Compute SW Micro-Tris & Voxel Bricks!
    pub cluster_instances: vk::Pipeline,
    pub cluster_bvh: vk::Pipeline,
    pub cluster_occlusion: vk::Pipeline,
    pub cluster_mesh: vk::Pipeline,
    pub cluster_soft_rast: vk::Pipeline,
    pub brick_mesh: vk::Pipeline,
    pub brick_depth_prefix: vk::Pipeline,
    pub brick_depth_scatter: vk::Pipeline,
    pub brick_soft_rast: vk::Pipeline,
    pub cluster_shadow_mesh: vk::Pipeline,
    pub brick_shadow_mesh: vk::Pipeline,
    /// Decoupled Official UE Per-Pixel Material Shading Binning (`render-material`)
    pub material_bin_count: vk::Pipeline,
    pub material_bin_reserve: vk::Pipeline,
    pub material_bin_scatter: vk::Pipeline,
    /// 6× Compile-Time Specialized Per-Bin Material Resolve PSOs (`Pbr/Toon/Foliage/Water/Emitter/Terrain`)!
    pub material_resolve_bins: [vk::Pipeline; 6],
    pub vsm_check: vk::Pipeline,
    pub vsm_cull: vk::Pipeline,
    pub vsm_clear: vk::Pipeline,
    pub vsm_raster: vk::Pipeline,
    pub vsm_tri: vk::Pipeline,
    pub vsm_brick: vk::Pipeline,
    pub vsm_invalidate: vk::Pipeline,
    pub vsm_mark: vk::Pipeline,
    pub vsm_allocate: vk::Pipeline,
    pub vsm_populate: vk::Pipeline,
    pub shadow_mask: vk::Pipeline,
    pub sky_transmittance: vk::Pipeline,
    pub sky_multiscatter: vk::Pipeline,
    pub sky_view: vk::Pipeline,
    pub sky_aerial: vk::Pipeline,
    pub sky_ibl_sh: vk::Pipeline,
    pub sky_ibl_prefilter: vk::Pipeline,
    pub gtao: vk::Pipeline,
    pub gtao_blur: vk::Pipeline,
    pub light_grid_cull: vk::Pipeline,
    pub lighting_rt: vk::Pipeline,
    pub fog_rt: vk::Pipeline,
    pub ray_shadow: vk::Pipeline,
    pub gi_trace: vk::Pipeline,
    pub gi_filter: vk::Pipeline,
    pub gi_resolve: vk::Pipeline,
    pub gi_rt: vk::Pipeline,
    pub pcg_points: vk::Pipeline,
    pub particle_splat: vk::Pipeline,
    pub particle_resolve: vk::Pipeline,
    pub ray_skin: vk::Pipeline,
    pub lighting_direct: vk::Pipeline,
    pub denoise_atrous: vk::Pipeline,
    pub vol_fog_inject: vk::Pipeline,
    pub vol_fog_integrate: vk::Pipeline,
    pub sky_effects: vk::Pipeline,
    pub auto_exposure_hist: vk::Pipeline,
    pub auto_exposure_adapt: vk::Pipeline,
    pub bloom_prefilter: vk::Pipeline,
    pub bloom_down: vk::Pipeline,
    pub bloom_up: vk::Pipeline,
    pub post_taa_aces: vk::Pipeline,
    pub post_tonemap: vk::Pipeline,
}

impl RenderPipelines {
    pub fn new(device: Arc<VulkanDevice>, bindless: &BindlessHeap) -> Result<Self> {
        // Decoupled UE 5.7 Geometry-Only pipelines write ONLY 64-bit `vis64_buf` + Reverse-Z `D32_SFLOAT`!
        let geometry_vis = create_graphics_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::GEOMETRY_VIS_VERT,
            Some(shaders::GEOMETRY_VIS_FRAG),
            &[],
            vk::Format::D32_SFLOAT,
            vk::CullModeFlags::NONE, // Safe for double-sided foliage & mixed glTF windings
            true,
        )?;
        let shadow_depth = create_graphics_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::SHADOW_DEPTH_VERT,
            None,
            &[],
            vk::Format::D32_SFLOAT,
            vk::CullModeFlags::NONE,
            true,
        )?;
        let gpu_scene_scatter = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::GPU_SCENE_SCATTER_COMP,
        )?;
        let cull_frustum = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::CULL_FRUSTUM_COMP,
        )?;
        let hiz_build =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::HIZ_BUILD_COMP)?;
        let cluster_instances = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::CLUSTER_INSTANCES_COMP,
        )?;
        let cluster_bvh =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::CLUSTER_BVH_COMP)?;
        let cluster_occlusion = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::CLUSTER_OCCLUSION_COMP,
        )?;
        let cluster_soft_rast = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::CLUSTER_SOFT_RAST_COMP,
        )?;
        let brick_depth_prefix = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::BRICK_DEPTH_PREFIX_COMP,
        )?;
        let brick_depth_scatter = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::BRICK_DEPTH_SCATTER_COMP,
        )?;
        let brick_soft_rast = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::BRICK_SOFT_RAST_COMP,
        )?;
        let (cluster_mesh, brick_mesh, cluster_shadow_mesh, brick_shadow_mesh) =
            if device.supports_mesh_shader {
                (
                    create_mesh_graphics_pipeline(
                        &device,
                        bindless.pipeline_layout,
                        shaders::CLUSTER_MESH_MESH,
                        Some(shaders::VIS_TRI_FRAG),
                        &[],
                        vk::Format::D32_SFLOAT,
                        vk::CullModeFlags::NONE,
                        true,
                    )?,
                    create_mesh_graphics_pipeline(
                        &device,
                        bindless.pipeline_layout,
                        shaders::BRICK_MESH_MESH,
                        Some(shaders::BRICK_FRAG_FRAG),
                        &[],
                        vk::Format::D32_SFLOAT,
                        vk::CullModeFlags::NONE,
                        true,
                    )?,
                    create_mesh_graphics_pipeline(
                        &device,
                        bindless.pipeline_layout,
                        shaders::CLUSTER_SHADOW_MESH,
                        None,
                        &[],
                        vk::Format::D32_SFLOAT,
                        vk::CullModeFlags::NONE,
                        true,
                    )?,
                    create_mesh_graphics_pipeline(
                        &device,
                        bindless.pipeline_layout,
                        shaders::BRICK_SHADOW_MESH,
                        Some(shaders::BRICK_SHADOW_FRAG),
                        &[],
                        vk::Format::D32_SFLOAT,
                        vk::CullModeFlags::NONE,
                        true,
                    )?,
                )
            } else {
                (
                    vk::Pipeline::null(),
                    vk::Pipeline::null(),
                    vk::Pipeline::null(),
                    vk::Pipeline::null(),
                )
            };
        let material_bin_count = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::MATERIAL_BIN_COUNT_COMP,
        )?;
        let material_bin_reserve = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::MATERIAL_BIN_RESERVE_COMP,
        )?;
        let material_bin_scatter = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::MATERIAL_BIN_SCATTER_COMP,
        )?;
        let material_resolve_bins = [
            create_compute_pipeline(
                &device,
                bindless.pipeline_layout,
                shaders::MATERIAL_RESOLVE_PBR_COMP,
            )?,
            create_compute_pipeline(
                &device,
                bindless.pipeline_layout,
                shaders::MATERIAL_RESOLVE_TOON_COMP,
            )?,
            create_compute_pipeline(
                &device,
                bindless.pipeline_layout,
                shaders::MATERIAL_RESOLVE_FOLIAGE_COMP,
            )?,
            create_compute_pipeline(
                &device,
                bindless.pipeline_layout,
                shaders::MATERIAL_RESOLVE_WATER_COMP,
            )?,
            create_compute_pipeline(
                &device,
                bindless.pipeline_layout,
                shaders::MATERIAL_RESOLVE_EMITTER_COMP,
            )?,
            create_compute_pipeline(
                &device,
                bindless.pipeline_layout,
                shaders::MATERIAL_RESOLVE_TERRAIN_COMP,
            )?,
        ];
        let vsm_check =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::VSM_CHECK_COMP)?;
        let vsm_cull =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::VSM_CULL_COMP)?;
        let vsm_clear =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::VSM_CLEAR_COMP)?;
        let vsm_raster = create_graphics_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::SHADOW_DEPTH_VERT,
            Some(shaders::VSM_RASTER_FRAG),
            &[],
            vk::Format::UNDEFINED,
            vk::CullModeFlags::NONE,
            true,
        )?;
        let (vsm_tri, vsm_brick) = if device.supports_mesh_shader {
            let mesh = |ms, fs| {
                create_mesh_graphics_pipeline(
                    &device,
                    bindless.pipeline_layout,
                    ms,
                    Some(fs),
                    &[],
                    vk::Format::UNDEFINED,
                    vk::CullModeFlags::NONE,
                    true,
                )
            };
            (
                mesh(shaders::CLUSTER_SHADOW_MESH, shaders::VSM_RASTER_FRAG)?,
                mesh(shaders::BRICK_SHADOW_MESH, shaders::VSM_BRICK_FRAG)?,
            )
        } else {
            (vk::Pipeline::null(), vk::Pipeline::null())
        };
        let vsm_invalidate = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::VSM_INVALIDATE_COMP,
        )?;
        let vsm_mark =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::VSM_MARK_COMP)?;
        let vsm_allocate = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::VSM_ALLOCATE_COMP,
        )?;
        let vsm_populate = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::VSM_POPULATE_COMP,
        )?;
        let shadow_mask =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::SHADOW_MASK_COMP)?;
        let sky_transmittance = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::SKY_TRANSMITTANCE_COMP,
        )?;
        let sky_multiscatter = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::SKY_MULTISCATTER_COMP,
        )?;
        let sky_view =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::SKY_VIEW_COMP)?;
        let sky_aerial =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::SKY_AERIAL_COMP)?;
        let sky_ibl_sh =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::SKY_IBL_SH_COMP)?;
        let sky_ibl_prefilter = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::SKY_IBL_PREFILTER_COMP,
        )?;
        let gtao = create_compute_pipeline(&device, bindless.pipeline_layout, shaders::GTAO_COMP)?;
        let gtao_blur =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::GTAO_BLUR_COMP)?;
        let light_grid_cull = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::LIGHT_GRID_CULL_COMP,
        )?;
        let lighting_rt = if device.mega.is_some() {
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::LIGHTING_RT_COMP)?
        } else {
            vk::Pipeline::null()
        };
        let fog_rt = if device.mega.is_some() {
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::FOG_RT_COMP)?
        } else {
            vk::Pipeline::null()
        };
        let ray_shadow = if device.mega.is_some() {
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::RAY_SHADOW_COMP)?
        } else {
            vk::Pipeline::null()
        };
        let gi_trace =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::GI_TRACE_COMP)?;
        let gi_filter =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::GI_FILTER_COMP)?;
        let gi_resolve =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::GI_RESOLVE_COMP)?;
        let gi_rt = if device.mega.is_some() {
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::GI_RT_COMP)?
        } else {
            vk::Pipeline::null()
        };
        let pcg_points =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::PCG_POINTS_COMP)?;
        let particle_splat = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::PARTICLE_SPLAT_COMP,
        )?;
        let particle_resolve = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::PARTICLE_RESOLVE_COMP,
        )?;
        let ray_skin = if device.mega.is_some() {
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::RAY_SKIN_COMP)?
        } else {
            vk::Pipeline::null()
        };
        let lighting_direct = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::LIGHTING_DIRECT_COMP,
        )?;
        let denoise_atrous = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::DENOISE_ATROUS_COMP,
        )?;
        let vol_fog_inject = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::VOL_FOG_INJECT_COMP,
        )?;
        let vol_fog_integrate = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::VOL_FOG_INTEGRATE_COMP,
        )?;
        let sky_effects =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::SKY_EFFECTS_COMP)?;
        let auto_exposure_hist = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::AUTO_EXPOSURE_HIST_COMP,
        )?;
        let auto_exposure_adapt = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::AUTO_EXPOSURE_ADAPT_COMP,
        )?;
        let bloom_prefilter = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::BLOOM_PREFILTER_COMP,
        )?;
        let bloom_down =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::BLOOM_DOWN_COMP)?;
        let bloom_up =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::BLOOM_UP_COMP)?;
        let post_taa_aces = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::POST_TAA_ACES_COMP,
        )?;
        let post_tonemap = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::POST_TONEMAP_COMP,
        )?;

        Ok(Self {
            device,
            gpu_scene_scatter,
            cull_frustum,
            hiz_build,
            geometry_vis,
            shadow_depth,
            cluster_instances,
            cluster_bvh,
            cluster_occlusion,
            cluster_mesh,
            cluster_soft_rast,
            brick_mesh,
            brick_depth_prefix,
            brick_depth_scatter,
            brick_soft_rast,
            cluster_shadow_mesh,
            brick_shadow_mesh,
            material_bin_count,
            material_bin_reserve,
            material_bin_scatter,
            material_resolve_bins,
            vsm_check,
            vsm_cull,
            vsm_clear,
            vsm_raster,
            vsm_tri,
            vsm_brick,
            vsm_invalidate,
            vsm_mark,
            vsm_allocate,
            vsm_populate,
            shadow_mask,
            sky_transmittance,
            sky_multiscatter,
            sky_view,
            sky_aerial,
            sky_ibl_sh,
            sky_ibl_prefilter,
            gtao,
            gtao_blur,
            light_grid_cull,
            lighting_rt,
            fog_rt,
            ray_shadow,
            gi_trace,
            gi_filter,
            gi_resolve,
            gi_rt,
            pcg_points,
            particle_splat,
            particle_resolve,
            ray_skin,
            lighting_direct,
            denoise_atrous,
            vol_fog_inject,
            vol_fog_integrate,
            sky_effects,
            auto_exposure_hist,
            auto_exposure_adapt,
            bloom_prefilter,
            bloom_down,
            bloom_up,
            post_taa_aces,
            post_tonemap,
        })
    }
}

impl Drop for RenderPipelines {
    fn drop(&mut self) {
        let pipes = [
            self.gpu_scene_scatter,
            self.cull_frustum,
            self.hiz_build,
            self.geometry_vis,
            self.shadow_depth,
            self.cluster_instances,
            self.cluster_bvh,
            self.cluster_occlusion,
            self.cluster_mesh,
            self.cluster_soft_rast,
            self.brick_mesh,
            self.brick_depth_prefix,
            self.brick_depth_scatter,
            self.brick_soft_rast,
            self.cluster_shadow_mesh,
            self.brick_shadow_mesh,
            self.material_bin_count,
            self.material_bin_reserve,
            self.material_bin_scatter,
            self.material_resolve_bins[0],
            self.material_resolve_bins[1],
            self.material_resolve_bins[2],
            self.material_resolve_bins[3],
            self.material_resolve_bins[4],
            self.material_resolve_bins[5],
            self.vsm_check,
            self.vsm_cull,
            self.vsm_clear,
            self.vsm_raster,
            self.vsm_tri,
            self.vsm_brick,
            self.vsm_invalidate,
            self.vsm_mark,
            self.vsm_allocate,
            self.vsm_populate,
            self.shadow_mask,
            self.sky_transmittance,
            self.sky_multiscatter,
            self.sky_view,
            self.sky_aerial,
            self.sky_ibl_sh,
            self.sky_ibl_prefilter,
            self.gtao,
            self.gtao_blur,
            self.light_grid_cull,
            self.lighting_rt,
            self.fog_rt,
            self.ray_shadow,
            self.gi_trace,
            self.gi_filter,
            self.gi_resolve,
            self.gi_rt,
            self.pcg_points,
            self.particle_splat,
            self.particle_resolve,
            self.ray_skin,
            self.lighting_direct,
            self.denoise_atrous,
            self.vol_fog_inject,
            self.vol_fog_integrate,
            self.sky_effects,
            self.auto_exposure_hist,
            self.auto_exposure_adapt,
            self.bloom_prefilter,
            self.bloom_down,
            self.bloom_up,
            self.post_taa_aces,
            self.post_tonemap,
        ];
        for p in pipes {
            if p != vk::Pipeline::null() {
                unsafe { self.device.device.destroy_pipeline(p, None) };
            }
        }
    }
}

/// Flat BDA Reverse-Z Furthest-Depth Hi-Z Pyramid mip-chain layout (`mip 0` = half-res down to `1×1` + 24-float footer).
#[derive(Clone, Debug)]
pub struct HiZLayout {
    pub mip0_width: u32,
    pub mip0_height: u32,
    /// `(width, height, float_offset)` for each mip level starting at half-res.
    pub mips: Vec<(u32, u32, u32)>,
    pub footer_offset: u32,
    pub total_floats: u32,
}

impl HiZLayout {
    pub fn for_extent(width: u32, height: u32) -> Self {
        let mut w = width.max(1).div_ceil(2);
        let mut h = height.max(1).div_ceil(2);
        let mip0_width = w.max(1);
        let mip0_height = h.max(1);
        let mut mips = Vec::with_capacity(14);
        let mut offset = 0u32;
        loop {
            mips.push((w, h, offset));
            offset += w * h;
            if w == 1 && h == 1 {
                break;
            }
            w = w.div_ceil(2).max(1);
            h = h.div_ceil(2).max(1);
        }
        let footer_offset = offset;
        let total_floats = footer_offset + 24;
        Self {
            mip0_width,
            mip0_height,
            mips,
            footer_offset,
            total_floats,
        }
    }
}

/// Resolution-dependent render targets registered into `BindlessHeap` once upon resize.
/// Slim 16 B/px Deferred GBuffer (`GBuf_Albedo` + `GBuf_Normal`, saving 24 B/px vs legacy 40 B/px
/// by eliminating dead `Visibility_RG32UI` & `GBuf_WorldPos` and reconstructing world pos from `vis64_buf`!).
/// Exact transient physical memory alias regions for every aliased target in `FrameRenderTargets`.
/// Passed to `GpuSystemGraph::register_aliased_image` so RDG validates zero lifetime overlap (including
/// across Async Compute Fork/Join windows) and synthesizes exact `VkMemoryBarrier2` handoffs!
#[derive(Clone, Copy, Debug)]
pub struct TargetAliasRegions {
    pub gbuf_albedo: RdgAliasRegion,
    pub hdr_color: RdgAliasRegion,
    pub ldr_output: RdgAliasRegion,
    pub raw_direct: RdgAliasRegion,
    pub vol_fog_raw: RdgAliasRegion,
    pub bloom_pyramid: RdgAliasRegion,
    pub shadow_mask: RdgAliasRegion,
    pub gtao_raw: RdgAliasRegion,
    pub gtao_filtered: RdgAliasRegion,
    pub resolved_lighting: RdgAliasRegion,
    pub raw_indirect: RdgAliasRegion,
    pub vol_fog_integrated: RdgAliasRegion,
}

pub struct FrameRenderTargets {
    pub(crate) compute_buffers: std::sync::Mutex<HashMap<&'static str, GpuBuffer>>,
    pub width: u32,
    pub height: u32,
    pub gbuf_albedo: GpuImage,
    pub gbuf_normal: GpuImage,
    pub depth: GpuImage,
    pub motion: GpuImage,
    pub shadow_map_far: GpuImage,
    /// 2048×4096 R32F Dual-Slice VSM Physical Page Pool (`y=[0..2048)` Static Slice 0, `y=[2048..4096)` Dynamic Slice 1).
    pub vsm_pool: GpuImage,
    pub shadow_mask: GpuImage,
    /// Bruneton/Hillaire Physical SkyAtmosphere 4-LUTs + Time-Sliced 4-Band Octahedral SkyLight Prefilter
    pub sky_transmittance: GpuImage,
    pub sky_multiscatter: GpuImage,
    pub sky_view: GpuImage,
    pub sky_aerial: GpuImage,
    pub sky_prefilter: GpuImage,
    /// Half-Resolution HZB Short-Range GTAO + Bent Normal
    pub gtao_raw: GpuImage,
    pub gtao_filtered: GpuImage,
    pub raw_direct: GpuImage,
    pub raw_indirect: GpuImage,
    pub resolved_lighting: GpuImage,
    /// 160×90×64 Froxel Volumetric Fog Atlas (`1280×720`, 8×8 tiles of 160×90!)
    pub vol_fog_raw: GpuImage,
    pub vol_fog_integrated: GpuImage,
    pub hdr_color: GpuImage,
    /// Single 6-Mip Dual-Kawase HDR Bloom Pyramid (`w/2 .. w/64`, per-mip subresource tracked in RDG!)
    pub bloom_pyramid: GpuImage,
    pub bloom_mip_views: [vk::ImageView; crate::blackboard::MAX_BLOOM_MIPS],
    pub taa_history: [GpuImage; 2],
    pub ldr_output: GpuImage,
    pub readback_rgba8: GpuBuffer,
    /// Canonical UE 5.7 64-bit Visibility Buffer (`uint64_t[W*H]`: high 32b = Reverse-Z depth, low 32b = vis_id).
    /// Written atomically via `InterlockedMax` by BOTH Hardware Mesh/Vertex AND Compute Software Rasterizers!
    pub vis64_buf: GpuBuffer,
    /// Packed 4-bit/pixel 8×8-tile ShadingMask (`8 uints / tile = 0.5 B/px`) written by `material_bin_count`
    /// and read in O(1) by `material_bin_scatter` (zero VisBuffer/Instance/Material BDA chases!).
    pub shading_mask_buf: GpuBuffer,
    /// Flat BDA Hi-Z pyramid buffer (`mips[0..N]` + camera footer) for Two-Pass Hi-Z Occlusion Culling.
    pub hiz_pyramid_buf: GpuBuffer,
    pub hiz_layout: HiZLayout,
    pub alias_regions: TargetAliasRegions,
    pub transient_vram_physical_bytes: u64,
    pub transient_vram_unaliased_bytes: u64,
    pub transient_vram_saved_bytes: u64,
    // Fixed bindless descriptor slots for every target
    pub slots: TargetBindlessSlots,
}

#[derive(Clone, Copy, Debug)]
pub struct TargetBindlessSlots {
    pub gbuf_albedo_s: u32,
    pub gbuf_albedo_u: u32,
    pub gbuf_normal_s: u32,
    pub gbuf_normal_u: u32,
    pub motion_s: u32,
    pub motion_u: u32,
    pub shadow_map_far_s: u32,
    pub vsm_pool_s: u32,
    pub vsm_pool_u: u32,
    pub shadow_mask_s: u32,
    pub shadow_mask_u: u32,
    pub sky_transmittance_s: u32,
    pub sky_transmittance_u: u32,
    pub sky_multiscatter_s: u32,
    pub sky_multiscatter_u: u32,
    pub sky_view_s: u32,
    pub sky_view_u: u32,
    pub sky_aerial_s: u32,
    pub sky_aerial_u: u32,
    pub sky_prefilter_s: u32,
    pub sky_prefilter_u: u32,
    pub gtao_raw_s: u32,
    pub gtao_raw_u: u32,
    pub gtao_filtered_s: u32,
    pub gtao_filtered_u: u32,
    pub raw_direct_s: u32,
    pub raw_direct_u: u32,
    pub raw_indirect_s: u32,
    pub raw_indirect_u: u32,
    pub resolved_s: u32,
    pub resolved_u: u32,
    pub vol_fog_raw_s: u32,
    pub vol_fog_raw_u: u32,
    pub vol_fog_integrated_s: u32,
    pub vol_fog_integrated_u: u32,
    pub hdr_s: u32,
    pub hdr_u: u32,
    pub bloom_s: [u32; crate::blackboard::MAX_BLOOM_MIPS],
    pub bloom_u: [u32; crate::blackboard::MAX_BLOOM_MIPS],
    pub taa_s: [u32; 2],
    pub taa_u: [u32; 2],
    pub ldr_s: u32,
    pub ldr_u: u32,
}

impl FrameRenderTargets {
    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        use crate::layout::{FOG_ATLAS_SIDE, FOG_TILE};
        let [fog_w, fog_h] = FOG_TILE.map(|v| v * FOG_ATLAS_SIDE);
        let w = width.max(16);
        let h = height.max(16);
        let compute_s_u = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE;

        // Persistent / long-lived non-aliased targets
        let gbuf_normal = GpuImage::new_2d(
            Arc::clone(&device),
            "GBuf_Normal",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let depth = GpuImage::new_2d(
            Arc::clone(&device),
            "Depth_ReverseZ",
            w,
            h,
            vk::Format::D32_SFLOAT,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
            vk::ImageAspectFlags::DEPTH,
            1,
        )?;
        let motion = GpuImage::new_2d(
            Arc::clone(&device),
            "MotionVectors",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let shadow_map_far = GpuImage::new_2d(
            Arc::clone(&device),
            "ShadowMap_Far",
            crate::layout::FAR_SHADOW_RES,
            crate::layout::FAR_SHADOW_RES,
            vk::Format::D32_SFLOAT,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::DEPTH,
            1,
        )?;
        let vsm_pool = GpuImage::new_2d(
            Arc::clone(&device),
            "VsmPhysicalPool_DualSlice_2048x4096",
            2048,
            4096,
            vk::Format::R32_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let sky_transmittance = GpuImage::new_2d(
            Arc::clone(&device),
            "SkyTransmittanceLut_256x64",
            256,
            64,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let sky_multiscatter = GpuImage::new_2d(
            Arc::clone(&device),
            "SkyMultiScatterLut_32x32",
            32,
            32,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let sky_view = GpuImage::new_2d(
            Arc::clone(&device),
            "SkyViewLut_192x108",
            192,
            108,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let sky_aerial = GpuImage::new_2d(
            Arc::clone(&device),
            "SkyAerialLut_1024x32",
            1024,
            32,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let sky_prefilter = GpuImage::new_2d(
            Arc::clone(&device),
            "SkyPrefilterEnv_256x64",
            256,
            64,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;

        // =========================================================================================
        // UE 5.7 `FRHITransientResourceAllocator`: 4 Physical VRAM Transient Aliasing Heaps!
        // Packs 12 lifetime-disjoint full/half/bloom/volfog targets (`VK_IMAGE_CREATE_ALIAS_BIT`)
        // into 4 shared device-memory blocks (~47% transient RT VRAM saved, validated by RDG!).
        // =========================================================================================
        let half_w = (w / 2).max(8);
        let half_h = (h / 2).max(8);
        let (bloom_w, bloom_h) = (half_w, half_h);
        let bloom_mip_count =
            (bloom_w.max(bloom_h).ilog2() + 1).min(crate::blackboard::MAX_BLOOM_MIPS as u32);

        // --- Transient Heap 0 (`RdgTransientHeap_A`): gbuf_albedo [Mat..Light] | hdr_color [Eff..TAA] | ldr_output [TM..Present]
        let (h_albedo, req_albedo) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "GBuf_Albedo",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let (h_hdr, req_hdr) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "HdrColor",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let (h_ldr, req_ldr) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "LdrOutput_RGBA8",
            w,
            h,
            vk::Format::R8G8B8A8_UNORM,
            compute_s_u | vk::ImageUsageFlags::TRANSFER_SRC,
            1,
        )?;
        let heap_a = TransientMemoryHeap::allocate_and_bind_images(
            Arc::clone(&device),
            "RdgTransientHeap_A",
            &[
                (h_albedo, req_albedo, 0),
                (h_hdr, req_hdr, 0),
                (h_ldr, req_ldr, 0),
            ],
        )?;
        let gbuf_albedo = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "GBuf_Albedo",
            h_albedo,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_a),
        )?;
        let hdr_color = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "HdrColor",
            h_hdr,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_a),
        )?;
        let ldr_output = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "LdrOutput_RGBA8",
            h_ldr,
            w,
            h,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_a),
        )?;

        // --- Transient Heap 1 (`RdgTransientHeap_B`): raw_direct [Light..Den] | vol_fog_raw [Inj..Int] | bloom_pyramid [Bloom..TM]
        let (h_raw_dir, req_raw_dir) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "RawDirect",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let (h_vf_raw, req_vf_raw) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "VolFogRaw",
            fog_w,
            fog_h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let (h_bloom, req_bloom) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "BloomPyramid",
            bloom_w,
            bloom_h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            bloom_mip_count,
        )?;
        let heap_b = TransientMemoryHeap::allocate_and_bind_images(
            Arc::clone(&device),
            "RdgTransientHeap_B",
            &[
                (h_raw_dir, req_raw_dir, 0),
                (h_vf_raw, req_vf_raw, 0),
                (h_bloom, req_bloom, 0),
            ],
        )?;
        let raw_direct = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "RawDirect",
            h_raw_dir,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_b),
        )?;
        let vol_fog_raw = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "VolFogRaw",
            h_vf_raw,
            fog_w,
            fog_h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_b),
        )?;
        let bloom_pyramid = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "BloomPyramid",
            h_bloom,
            bloom_w,
            bloom_h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            bloom_mip_count,
            Arc::clone(&heap_b),
        )?;
        let mut bloom_mip_views = [vk::ImageView::null(); crate::blackboard::MAX_BLOOM_MIPS];
        for lvl in 0..bloom_mip_count {
            bloom_mip_views[lvl as usize] = bloom_pyramid.create_mip_view(lvl)?;
        }

        // --- Transient Heap 2 (`RdgTransientHeap_C`):
        //     Disjoint sub-offsets [shadow_mask | gtao_raw | gtao_filtered] (concurrently live in Shadow || AsyncGTAO -> Light)
        //     aliased cleanly against resolved_lighting [Denoise -> Effects]!
        let (h_smask, req_smask) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "ShadowMaskSlot",
            w,
            h,
            vk::Format::R16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let (h_gtao_raw, req_gtao_raw) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "GtaoRaw_HalfRes",
            half_w,
            half_h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let (h_gtao_filt, req_gtao_filt) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "GtaoFiltered_HalfRes",
            half_w,
            half_h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let (h_resolved, req_resolved) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "ResolvedLighting",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let off_smask = 0u64;
        let off_gtao_raw = align_up_u64(off_smask + req_smask.size, req_gtao_raw.alignment);
        let off_gtao_filt = align_up_u64(off_gtao_raw + req_gtao_raw.size, req_gtao_filt.alignment);
        let heap_c = TransientMemoryHeap::allocate_and_bind_images(
            Arc::clone(&device),
            "RdgTransientHeap_C",
            &[
                (h_smask, req_smask, off_smask),
                (h_gtao_raw, req_gtao_raw, off_gtao_raw),
                (h_gtao_filt, req_gtao_filt, off_gtao_filt),
                (h_resolved, req_resolved, 0),
            ],
        )?;
        let shadow_mask = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "ShadowMaskSlot",
            h_smask,
            w,
            h,
            vk::Format::R16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_c),
        )?;
        let gtao_raw = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "GtaoRaw_HalfRes",
            h_gtao_raw,
            half_w,
            half_h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_c),
        )?;
        let gtao_filtered = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "GtaoFiltered_HalfRes",
            h_gtao_filt,
            half_w,
            half_h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_c),
        )?;
        let resolved_lighting = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "ResolvedLighting",
            h_resolved,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_c),
        )?;

        // --- Transient Heap 3 (`RdgTransientHeap_D`): raw_indirect [Light..Den] | vol_fog_integrated [Int..Eff]
        let (h_raw_ind, req_raw_ind) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "RawIndirect",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let (h_vf_int, req_vf_int) = GpuImage::create_unbacked_aliased_2d(
            &device,
            "VolFogIntegrated",
            fog_w,
            fog_h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let heap_d = TransientMemoryHeap::allocate_and_bind_images(
            Arc::clone(&device),
            "RdgTransientHeap_D",
            &[(h_raw_ind, req_raw_ind, 0), (h_vf_int, req_vf_int, 0)],
        )?;
        let raw_indirect = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "RawIndirect",
            h_raw_ind,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_d),
        )?;
        let vol_fog_integrated = GpuImage::from_bound_aliased_2d(
            Arc::clone(&device),
            "VolFogIntegrated",
            h_vf_int,
            fog_w,
            fog_h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            1,
            Arc::clone(&heap_d),
        )?;

        let transient_vram_physical_bytes =
            heap_a.size_bytes + heap_b.size_bytes + heap_c.size_bytes + heap_d.size_bytes;
        let transient_vram_unaliased_bytes = heap_a.unaliased_total_bytes
            + heap_b.unaliased_total_bytes
            + heap_c.unaliased_total_bytes
            + heap_d.unaliased_total_bytes;
        let transient_vram_saved_bytes =
            transient_vram_unaliased_bytes.saturating_sub(transient_vram_physical_bytes);

        let alias_regions = TargetAliasRegions {
            gbuf_albedo: RdgAliasRegion {
                heap_id: 0,
                byte_start: 0,
                byte_end: req_albedo.size,
            },
            hdr_color: RdgAliasRegion {
                heap_id: 0,
                byte_start: 0,
                byte_end: req_hdr.size,
            },
            ldr_output: RdgAliasRegion {
                heap_id: 0,
                byte_start: 0,
                byte_end: req_ldr.size,
            },
            raw_direct: RdgAliasRegion {
                heap_id: 1,
                byte_start: 0,
                byte_end: req_raw_dir.size,
            },
            vol_fog_raw: RdgAliasRegion {
                heap_id: 1,
                byte_start: 0,
                byte_end: req_vf_raw.size,
            },
            bloom_pyramid: RdgAliasRegion {
                heap_id: 1,
                byte_start: 0,
                byte_end: req_bloom.size,
            },
            shadow_mask: RdgAliasRegion {
                heap_id: 2,
                byte_start: off_smask,
                byte_end: off_smask + req_smask.size,
            },
            gtao_raw: RdgAliasRegion {
                heap_id: 2,
                byte_start: off_gtao_raw,
                byte_end: off_gtao_raw + req_gtao_raw.size,
            },
            gtao_filtered: RdgAliasRegion {
                heap_id: 2,
                byte_start: off_gtao_filt,
                byte_end: off_gtao_filt + req_gtao_filt.size,
            },
            resolved_lighting: RdgAliasRegion {
                heap_id: 2,
                byte_start: 0,
                byte_end: req_resolved.size,
            },
            raw_indirect: RdgAliasRegion {
                heap_id: 3,
                byte_start: 0,
                byte_end: req_raw_ind.size,
            },
            vol_fog_integrated: RdgAliasRegion {
                heap_id: 3,
                byte_start: 0,
                byte_end: req_vf_int.size,
            },
        };

        let hiz_layout = HiZLayout::for_extent(w, h);
        let vis64_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VisBuffer64",
            (w as u64) * (h as u64) * 8,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let shading_mask_bytes = (w.div_ceil(8) as u64) * (h.div_ceil(8) as u64) * 32;
        let shading_mask_buf = GpuBuffer::new(
            Arc::clone(&device),
            "ShadingMask4Bit",
            shading_mask_bytes,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let hiz_pyramid_buf = GpuBuffer::new(
            Arc::clone(&device),
            "HiZPyramidBuf",
            (hiz_layout.total_floats as u64) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let taa0 = GpuImage::new_2d(
            Arc::clone(&device),
            "TaaHistory_0",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let taa1 = GpuImage::new_2d(
            Arc::clone(&device),
            "TaaHistory_1",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let readback_rgba8 = GpuBuffer::new(
            Arc::clone(&device),
            "LdrReadback",
            (w as u64) * (h as u64) * 4,
            vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuToCpu,
        )?;

        let ro = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let slots = TargetBindlessSlots {
            gbuf_albedo_s: bindless.register_sampled_image(gbuf_albedo.view, ro),
            gbuf_albedo_u: bindless.register_storage_image(gbuf_albedo.view),
            gbuf_normal_s: bindless.register_sampled_image(gbuf_normal.view, ro),
            gbuf_normal_u: bindless.register_storage_image(gbuf_normal.view),
            motion_s: bindless.register_sampled_image(motion.view, ro),
            motion_u: bindless.register_storage_image(motion.view),
            shadow_map_far_s: bindless.register_sampled_image(
                shadow_map_far.view,
                vk::ImageLayout::DEPTH_READ_ONLY_OPTIMAL,
            ),
            vsm_pool_s: bindless.register_sampled_image(vsm_pool.view, ro),
            vsm_pool_u: bindless.register_storage_image(vsm_pool.view),
            shadow_mask_s: bindless.register_sampled_image(shadow_mask.view, ro),
            shadow_mask_u: bindless.register_storage_image(shadow_mask.view),
            sky_transmittance_s: bindless.register_sampled_image(sky_transmittance.view, ro),
            sky_transmittance_u: bindless.register_storage_image(sky_transmittance.view),
            sky_multiscatter_s: bindless.register_sampled_image(sky_multiscatter.view, ro),
            sky_multiscatter_u: bindless.register_storage_image(sky_multiscatter.view),
            sky_view_s: bindless.register_sampled_image(sky_view.view, ro),
            sky_view_u: bindless.register_storage_image(sky_view.view),
            sky_aerial_s: bindless.register_sampled_image(sky_aerial.view, ro),
            sky_aerial_u: bindless.register_storage_image(sky_aerial.view),
            sky_prefilter_s: bindless.register_sampled_image(sky_prefilter.view, ro),
            sky_prefilter_u: bindless.register_storage_image(sky_prefilter.view),
            gtao_raw_s: bindless.register_sampled_image(gtao_raw.view, ro),
            gtao_raw_u: bindless.register_storage_image(gtao_raw.view),
            gtao_filtered_s: bindless.register_sampled_image(gtao_filtered.view, ro),
            gtao_filtered_u: bindless.register_storage_image(gtao_filtered.view),
            raw_direct_s: bindless.register_sampled_image(raw_direct.view, ro),
            raw_direct_u: bindless.register_storage_image(raw_direct.view),
            raw_indirect_s: bindless.register_sampled_image(raw_indirect.view, ro),
            raw_indirect_u: bindless.register_storage_image(raw_indirect.view),
            resolved_s: bindless.register_sampled_image(resolved_lighting.view, ro),
            resolved_u: bindless.register_storage_image(resolved_lighting.view),
            vol_fog_raw_s: bindless.register_sampled_image(vol_fog_raw.view, ro),
            vol_fog_raw_u: bindless.register_storage_image(vol_fog_raw.view),
            vol_fog_integrated_s: bindless.register_sampled_image(vol_fog_integrated.view, ro),
            vol_fog_integrated_u: bindless.register_storage_image(vol_fog_integrated.view),
            hdr_s: bindless.register_sampled_image(hdr_color.view, ro),
            hdr_u: bindless.register_storage_image(hdr_color.view),
            bloom_s: bloom_mip_views.map(|v| {
                if v == vk::ImageView::null() {
                    u32::MAX
                } else {
                    bindless.register_sampled_image(v, ro)
                }
            }),
            bloom_u: bloom_mip_views.map(|v| {
                if v == vk::ImageView::null() {
                    u32::MAX
                } else {
                    bindless.register_storage_image(v)
                }
            }),
            taa_s: [
                bindless.register_sampled_image(taa0.view, ro),
                bindless.register_sampled_image(taa1.view, ro),
            ],
            taa_u: [
                bindless.register_storage_image(taa0.view),
                bindless.register_storage_image(taa1.view),
            ],
            ldr_s: bindless.register_sampled_image(ldr_output.view, ro),
            ldr_u: bindless.register_storage_image(ldr_output.view),
        };

        // Transition initial persistent targets (TAA histories, Dual-Slice VSM pool, Time-Sliced SkyPrefilter) cleanly!
        device.immediate_submit(|cmd| {
            let barriers = [
                taa0.handle,
                taa1.handle,
                vsm_pool.handle,
                sky_prefilter.handle,
            ]
            .map(|img| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(img)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
            });
            let dep = vk::DependencyInfo::default().image_memory_barriers(&barriers);
            unsafe {
                device.device.cmd_pipeline_barrier2(cmd, &dep);
                device
                    .device
                    .cmd_fill_buffer(cmd, hiz_pyramid_buf.handle, 0, vk::WHOLE_SIZE, 0);
                device
                    .device
                    .cmd_fill_buffer(cmd, vis64_buf.handle, 0, vk::WHOLE_SIZE, 0);
            }
        })?;

        Ok(Self {
            width: w,
            height: h,
            compute_buffers: Default::default(),
            gbuf_albedo,
            gbuf_normal,
            depth,
            motion,
            shadow_map_far,
            vsm_pool,
            shadow_mask,
            sky_transmittance,
            sky_multiscatter,
            sky_view,
            sky_aerial,
            sky_prefilter,
            gtao_raw,
            gtao_filtered,
            raw_direct,
            raw_indirect,
            resolved_lighting,
            vol_fog_raw,
            vol_fog_integrated,
            hdr_color,
            bloom_pyramid,
            bloom_mip_views,
            taa_history: [taa0, taa1],
            ldr_output,
            readback_rgba8,
            vis64_buf,
            shading_mask_buf,
            hiz_pyramid_buf,
            hiz_layout,
            alias_regions,
            transient_vram_physical_bytes,
            transient_vram_unaliased_bytes,
            transient_vram_saved_bytes,
            slots,
        })
    }

    pub fn as_rdg_resource(
        img: &GpuImage,
        sampled_slot: u32,
        storage_slot: u32,
    ) -> RenderImageResource {
        RenderImageResource {
            image: img.handle,
            view: img.view,
            format: img.format,
            aspect: img.aspect,
            extent: img.extent,
            mip_levels: img.mip_levels,
            sampled_slot,
            storage_slot,
        }
    }
}

impl Drop for FrameRenderTargets {
    fn drop(&mut self) {
        for &v in &self.bloom_mip_views {
            if v != vk::ImageView::null() {
                unsafe { self.bloom_pyramid.device.device.destroy_image_view(v, None) };
            }
        }
    }
}

/// Standard 20-byte Vulkan `VkDrawIndexedIndirectCommand` populated atomically by `cull_frustum.slang`.
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct DrawIndexedIndirectCmd {
    pub index_count: u32,
    pub instance_count: u32,
    pub first_index: u32,
    pub vertex_offset: i32,
    pub first_instance: u32,
}
const _: () = assert!(std::mem::size_of::<DrawIndexedIndirectCmd>() == 20);

/// Per-frame dynamic GPU buffers (double-buffered by `frame_slot`).
pub struct DynamicFrameBuffers {
    pub camera_buf: GpuBuffer,
    /// Host-visible sparse dirty instance patch upload buffer (`GpuInstancePatch[]`) scattered into `instances_gpu_buf`!
    pub dirty_patches_buf: GpuBuffer,
    /// Dynamic-only previous-frame affine transforms (`GpuPrevModel[]`, allocated ONLY for moving entities!)
    pub prev_models_buf: GpuBuffer,
    /// Per-frame-slot `GpuOnly` Skinning Matrix Bank (`Mat4[MAX_SKIN_MATRICES]`, DMA'd via Dedicated Transfer Queue!)
    pub skins_gpu_buf: GpuBuffer,
    pub lights_buf: GpuBuffer,
    /// GPU-driven indirect draw commands populated atomically by Two-Pass `cull_frustum.slang`.
    pub indirect_main_buf: GpuBuffer,
    pub indirect_pass2_buf: GpuBuffer,
    pub indirect_near_buf: GpuBuffer,
    pub indirect_far_buf: GpuBuffer,
    /// Compacted visible instance index tables written by `cull_frustum.slang` and read by vertex shaders.
    pub visible_main_buf: GpuBuffer,
    pub visible_pass2_buf: GpuBuffer,
    pub visible_near_buf: GpuBuffer,
    pub visible_far_buf: GpuBuffer,
    /// Pass-1 Hi-Z deferred occluded candidates re-tested in Pass-2 against current-frame Hi-Z!
    pub deferred_occ_buf: GpuBuffer,
    /// 5-Level Virtual Shadow Map clipmap descriptor for this frame.
    pub vsm_frame_buf: GpuBuffer,
    /// 320-bit (`uint[10]`) screen-space VSM page request bitmask (GpuOnly VRAM, cleared via FillBuffer).
    pub vsm_wanted_buf: GpuBuffer,
    /// Dynamic shadow masks and order-independent static caster signatures per virtual page.
    pub vsm_dynamic_mask_buf: GpuBuffer,
    /// 3D Froxel Clustered LightGrid (`16×10×24 = 3840` clusters × 32 uints + 16 global header = 491,584B `GpuOnly`)!
    pub light_grid_buf: GpuBuffer,
    /// 128-byte (`uint[32]`) GPU->CPU feedback & telemetry buffer (GpuOnly VRAM for full-speed L2 atomics!)
    pub feedback_buf: GpuBuffer,
    /// Host-visible 128-byte DMA readback mirror copied once per frame & read on retired slot `N - 2`.
    pub feedback_readback_buf: GpuBuffer,
    /// GPU Cluster DAG + 8-Way Indirect BVH Traversal & `VK_EXT_mesh_shader` + SW Micro-Triangle work queues
    pub bvh_nodes_a_buf: GpuBuffer,
    pub bvh_nodes_b_buf: GpuBuffer,
    /// Pass-1 Hi-Z deferred occluded internal BVH8 nodes recovered in Pass 2!
    pub bvh_deferred_buf: GpuBuffer,
    pub cluster_candidates_buf: GpuBuffer,
    pub cluster_deferred_buf: GpuBuffer,
    pub cluster_vis_pass1_buf: GpuBuffer,
    pub cluster_vis_pass2_buf: GpuBuffer,
    /// Compute SW Micro-Triangle Rasterizer (`cluster_soft_rast.slang`, <= 24 px clusters) work queues!
    pub cluster_soft_tri_pass1_buf: GpuBuffer,
    pub cluster_soft_tri_pass2_buf: GpuBuffer,
    pub brick_vis_unsorted_buf: GpuBuffer,
    pub brick_vis_pass1_buf: GpuBuffer,
    pub brick_vis_pass2_buf: GpuBuffer,
    /// Compute Software Brick Rasterizer Front-to-Back depth-bucketed work queues (`<= 6.5 px` bricks)
    pub brick_soft_unsorted_buf: GpuBuffer,
    pub brick_soft_pass1_buf: GpuBuffer,
    pub brick_soft_pass2_buf: GpuBuffer,
    /// 4 blocks × 64 logarithmic depth buckets (`uint[256] = 1024B`) for Front-to-Back Voxel Sort!
    pub brick_depth_buckets_buf: GpuBuffer,
    pub shadow_near_clusters_buf: GpuBuffer,
    pub shadow_far_clusters_buf: GpuBuffer,
    /// Dedicated VSM and horizon cascade `4×4×4` Voxel Brick work queues (`brick_shadow_mesh.slang`)
    pub shadow_near_bricks_buf: GpuBuffer,
    pub shadow_far_bricks_buf: GpuBuffer,
    /// Official UE Per-Pixel Material Shading Binning (`uint[MAX_SHADED_PIXELS]` + `GpuShadingBinMeta[6]` + `VkDispatchIndirectCommand[6]`)
    pub mat_pixel_list_buf: GpuBuffer,
    pub mat_bin_meta_buf: GpuBuffer,
    pub mat_args_buf: GpuBuffer,
    /// 192-byte per-frame Visibility + Per-Pixel Shading Bin + VirtualTexture + WorldSurface BDA descriptor table (`GpuVisFrameDesc`)
    pub vis_frame_buf: GpuBuffer,
    /// Double-buffered 128-byte scene-agnostic `GpuWorldSurfaceParams` uniform buffer (zero Frame N-1 race!).
    pub world_surface_buf: GpuBuffer,
    /// Double-buffered 64-byte data-driven `GpuAtmosphereParams` uniform buffer.
    pub atmosphere_buf: GpuBuffer,
    /// Feedback table of tile keys and sample counts.
    pub svt_feedback_buf: GpuBuffer,
    pub svt_feedback_readback_buf: GpuBuffer,
    /// GPU request hash table, read after this frame slot retires.
    pub geom_feedback_buf: GpuBuffer,
    pub geom_feedback_readback_buf: GpuBuffer,
    pub geom_page_used_bits_buf: GpuBuffer,
    pub geom_page_used_bits_readback_buf: GpuBuffer,
    /// 576-byte (`uint[144]`) unified GPU indirect dispatch/mesh-task args + telemetry (GpuOnly VRAM!)
    pub cluster_args_buf: GpuBuffer,
    /// Host-visible 512-byte DMA readback mirror copied once per frame & read on retired slot `N - 2`.
    pub cluster_args_readback_buf: GpuBuffer,
}

#[derive(Clone, Copy, Debug)]
pub struct DrawBatch {
    pub batch_idx: u32,
    pub index_buffer: vk::Buffer,
    pub index_type: vk::IndexType,
    pub index_count: u32,
    pub base_instance: u32,
    pub instance_count: u32,
    pub cast_shadow: bool,
    pub far_shadow_caster: bool,
}

/// Central Render Thread GPU Cache holding uploaded meshes, decoupled `VirtualTextureSystem`,
/// pipelines, render targets, and per-frame prepared `DrawBatch`es.
pub struct GpuSceneCache {
    pub rays: crate::ray_scene::RayScene,
    pub device: Arc<VulkanDevice>,
    pub bindless: Arc<BindlessHeap>,
    pub pipelines: RenderPipelines,
    pub targets: FrameRenderTargets,
    meshes: HashMap<(AssetId, bool, bool), GpuMeshBuffers>,
    /// Persistent `GpuOnly` Mesh Table (`GpuMeshTableEntry[MAX_MESHES]`) replacing 3×8B BDAs per instance!
    pub mesh_table_buf: GpuBuffer,
    next_mesh_idx: u32,
    pending_mesh_uploads: Vec<(u32, GpuMeshTableEntry)>,
    /// Persistent `GpuOnly` `AssemblyTransforms` SSBO (`GpuAssemblyPart[MAX_ASSEMBLY_PARTS]`, 80B each)
    /// for 100% zero-flattening GPU-native Nanite Assemblies!
    pub assembly_transforms_buf: GpuBuffer,
    asset_to_assembly_slice: HashMap<AssetId, (u32, u32, u32, u64)>,
    assembly_parts_used: u32,
    pending_assembly_uploads: Vec<(u32, GpuAssemblyPart)>,
    pub active_assembly_instance_count: u32,
    /// Persistent `GpuOnly` GPUScene Instance Buffer (`GpuDrawInstance[MAX_INSTANCES]`, 112B each) updated via dirty-scatter!
    pub instances_gpu_buf: GpuBuffer,
    pending_skin_bytes: Option<Vec<u8>>,
    /// Chunk-quantized LWC scene origin (1024m snap) keeping static instances bit-identical in `instances_gpu_buf`!
    scene_origin: glam::DVec3,
    scene_origin_initialized: bool,
    last_cam_world_pos: glam::DVec3,
    last_view_direction: glam::Vec3,
    last_frame_index: u64,
    last_render_time_s: f32,
    /// Persistent `EntityId -> GPUScene slot` allocator with tombstone free-list (zero cascade shifting on chunk stream!).
    entity_to_slot: HashMap<EntityId, u32>,
    slot_to_entity: Vec<Option<EntityId>>,
    slot_seen_stamp: Vec<u64>,
    free_instance_slots: Vec<u32>,
    prev_instances_cpu: Vec<GpuDrawInstance>,
    high_water_slot: u32,
    frame_stamp: u64,
    force_full_instance_sync: bool,
    pub dirty_patch_count: u32,
    pub max_scene_bvh_depth: u32,
    /// Decoupled Virtual Texture & Physical Cache Subsystem (opaque `VirtualTextureId` -> `GpuVtDescriptor[]`)!
    pub vt: VirtualTextureSystem,
    /// Real P2 Cluster-Page-Level On-Demand Virtual Geometry Streaming Engine (`64 KiB` Root + `128 KiB` Streaming)!
    pub geom_streaming: GeometryStreamingSystem,
    /// Persistent Dirty-Tracked `GpuOnly` Material Table (`GpuMaterial[MAX_MATERIALS]`, zero per-frame rewrite!)
    pub material_table_buf: GpuBuffer,
    asset_to_mat_slot: HashMap<MaterialKey, u32>,
    material_textures: HashMap<MaterialKey, [AssetId; 7]>,
    asset_revision: u64,
    pending_mat_uploads: Vec<(u32, GpuMaterial)>,
    material_slots_used: u32,
    pub frame_bufs: [DynamicFrameBuffers; MAX_FRAMES_IN_FLIGHT],
    /// Persistent cross-frame VSM physical page cache tags (`int4[256]`), virtual->physical mapping (`uint[320]`),
    /// dirty page worklist (`uint2[256]`), and dispatch indirect args (`uint[4]`).
    pub vsm_depth_buf: GpuBuffer,
    pub vsm_tags_buf: GpuBuffer,
    shadow_quality: crate::paging::QualityScale,
    geometry_quality: crate::paging::QualityScale,
    pub geometry_error_scale: f32,
    pub vsm_mapping_buf: GpuBuffer,
    pub vsm_dirty_buf: GpuBuffer,
    pub vsm_args_buf: GpuBuffer,
    /// Static Precomputed Physical Lighting LUTs (128×128 Split-Sum GGX BRDF + 64×64 Heitz LTC Mat/Amp)!
    pub brdf_lut: GpuImage,
    pub brdf_lut_slot: u32,
    pub ltc_mat_lut: GpuImage,
    pub ltc_mat_slot: u32,
    pub ltc_amp_lut: GpuImage,
    pub ltc_amp_slot: u32,
    /// Persistent Real-Time SkyLight L2 SH Irradiance (`float4[16] = 256B`) & 64-Bin Log-Luminance Auto-Exposure (`272B`)!
    pub sky_sh_buf: GpuBuffer,
    pub exposure_buf: GpuBuffer,
    /// Latest zero-stall GPU->CPU feedback packet retired from frame `N - 2`.
    pub last_gpu_feedback: GpuFeedbackPacket,
    /// Latest zero-stall GPU-deduplicated SVT tile feedback keys retired from frame `N - 2` (up to 256/frame!).
    pub last_svt_requests: Vec<(u32, u32)>,
    pub svt_feedback_probe_failures: u32,
    /// Latest zero-stall GPU-deduplicated Geometry Page Streaming requests `(req_key, prio)` retired from `N - 2`.
    pub geom_feedback_probe_failures: u32,
    pub last_geom_feedback_requests: Vec<(u32, u32)>,
    /// Latest zero-stall resident streaming geometry page active-use bitmask (1 bit / physical slot) retired from `N - 2`.
    pub last_geom_page_used_bits: [u32; GeometryStreamingSystem::USED_BITS_WORDS],
    /// Latest zero-stall GPU->CPU Cluster DAG + BVH8 + Depth-Bucket Brick + Per-Pixel Bin counters retired from frame `N - 2`.
    pub last_cluster_args: [u32; cluster_args::WORD_COUNT],
    /// Optional offline `.ndag` disk cache directory (zero runtime re-baking when populated!).
    pub dag_cache_dir: Option<PathBuf>,
    pub dag_assets_baked: u32,
    pub dag_cache_hits: u32,
    pub dag_cache_misses: u32,
    pub active_dag_instance_count: u32,
    pub draw_batches: Vec<DrawBatch>,
    pub active_instance_count: u32,
    pub active_skeletal_foliage_count: u32,
    pub active_voxel_foliage_count: u32,
    pub active_light_count: u32,
    pub total_triangles_drawn: u64,
}

impl GpuSceneCache {
    pub const MAX_INSTANCES: usize = 131_072;
    pub const MAX_MESHES: usize = 4_096;
    pub const MAX_ASSEMBLY_PARTS: usize = 16_384;
    pub const MAX_DYNAMIC_PREV_MODELS: usize = 16_384;
    pub const MAX_BATCHES: usize = 4_096;
    pub const MAX_LIGHTS: usize = crate::layout::MAX_LIGHTS as usize;
    pub const MAX_MATERIALS: usize = 1_024;
    pub const MAX_SKIN_MATRICES: usize = 262_144;
    pub const MAX_BVH_QUEUE: usize = 524_288;
    pub const MAX_CLUSTERS: usize = 2_097_152;
    pub const MAX_VISIBLE_TRIS: usize = 524_288;
    pub const MAX_BRICK_JOBS: usize = 524_288;
    /// Queue entries per cascade, in mesh workgroups (not individual bricks).
    pub const MAX_SHADOW_BRICK_JOBS: usize = 524_288;
    pub const MAX_SOFT_BRICKS: usize = 3_932_160; // 61,440 WGs (< 65,535 min Vulkan dispatch X) & fits 22-bit packVisBrick!
    // Mirrors packShadowTriangleJob in common.slang. Keep each queue at 4 MiB.
    const SHADOW_CLUSTER_BYTES: usize = std::mem::size_of::<[u32; 2]>();
    pub const MAX_SHADOW_CLUSTERS: usize = {
        assert!(Self::MAX_INSTANCES <= 1 << 17);
        assert!(Self::MAX_ASSEMBLY_PARTS < 1 << 15);
        assert!(crate::layout::VSM_PAGE_WIDTHS.len() < 8);
        let page_limit = 1 << (28 - engine_assets::CLUSTER_INDEX_BITS);
        assert!(GeometryStreamingSystem::MAX_ROOT_PAGES <= page_limit);
        assert!(GeometryStreamingSystem::MAX_STREAMING_PAGES <= page_limit);
        (4 * 1024 * 1024) / Self::SHADOW_CLUSTER_BYTES
    };
    pub const MAX_SHADED_PIXELS: usize = 4_194_304; // Supports up to 2560×1600 / 4K compacted per-pixel bins!

    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: Arc<BindlessHeap>,
        deletions: Arc<DeferredDeletionQueue>,
        width: u32,
        height: u32,
        dag_cache_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let pipelines = RenderPipelines::new(Arc::clone(&device), &bindless)?;
        let targets = FrameRenderTargets::new(Arc::clone(&device), &bindless, width, height)?;
        let vtex_cache_dir = dag_cache_dir
            .as_ref()
            .and_then(|d| d.parent().map(|p| p.join("baked_vtex")));
        let vt = VirtualTextureSystem::new(
            Arc::clone(&device),
            Arc::clone(&bindless),
            deletions,
            vtex_cache_dir,
        )?;
        let geom_streaming = GeometryStreamingSystem::new(Arc::clone(&device))?;

        let mesh_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            "PersistentMeshTable_GpuOnly",
            (Self::MAX_MESHES * std::mem::size_of::<GpuMeshTableEntry>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let assembly_transforms_buf = GpuBuffer::new(
            Arc::clone(&device),
            "PersistentAssemblyTransforms_GpuOnly_80B",
            (Self::MAX_ASSEMBLY_PARTS * std::mem::size_of::<GpuAssemblyPart>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let instances_gpu_buf = GpuBuffer::new(
            Arc::clone(&device),
            "PersistentInstances_GpuOnly_112B",
            (Self::MAX_INSTANCES * std::mem::size_of::<GpuDrawInstance>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let material_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            "PersistentMaterialTable_GpuOnly",
            (Self::MAX_MATERIALS * std::mem::size_of::<GpuMaterial>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let default_mat = encode_material_gpu(
            &MaterialAsset::default(),
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
        );

        let make_frame_bufs = |slot: usize| -> Result<DynamicFrameBuffers> {
            let usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::UNIFORM_BUFFER;
            let indirect_usage =
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::INDIRECT_BUFFER;
            let vis_bytes = (Self::MAX_INSTANCES * std::mem::size_of::<u32>()) as u64;
            let ind_bytes =
                (Self::MAX_BATCHES * std::mem::size_of::<DrawIndexedIndirectCmd>()) as u64;
            Ok(DynamicFrameBuffers {
                camera_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("CamBuf_{slot}"),
                    std::mem::size_of::<GpuCamera>() as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?,
                dirty_patches_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("DirtyPatches_{slot}"),
                    (Self::MAX_INSTANCES * std::mem::size_of::<GpuInstancePatch>()) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::CpuToGpu,
                )?,
                prev_models_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("DynamicPrevModels_{slot}"),
                    (Self::MAX_DYNAMIC_PREV_MODELS * std::mem::size_of::<GpuPrevModel>()) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::CpuToGpu,
                )?,
                skins_gpu_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("SkinsBank_GpuOnly_{slot}"),
                    (Self::MAX_SKIN_MATRICES * std::mem::size_of::<[[f32; 4]; 4]>()) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                    MemoryLocation::GpuOnly,
                )?,
                lights_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("LightBuf_{slot}"),
                    (Self::MAX_LIGHTS * std::mem::size_of::<GpuLight>()) as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?,
                indirect_main_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("IndirectMain_{slot}"),
                    ind_bytes,
                    indirect_usage,
                    MemoryLocation::CpuToGpu,
                )?,
                indirect_pass2_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("IndirectPass2_{slot}"),
                    ind_bytes,
                    indirect_usage,
                    MemoryLocation::CpuToGpu,
                )?,
                indirect_near_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("IndirectNear_{slot}"),
                    ind_bytes,
                    indirect_usage,
                    MemoryLocation::CpuToGpu,
                )?,
                indirect_far_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("IndirectFar_{slot}"),
                    ind_bytes,
                    indirect_usage,
                    MemoryLocation::CpuToGpu,
                )?,
                visible_main_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("VisibleMain_{slot}"),
                    vis_bytes,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                visible_pass2_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("VisiblePass2_{slot}"),
                    vis_bytes,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                visible_near_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("VisibleNear_{slot}"),
                    vis_bytes,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                visible_far_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("VisibleFar_{slot}"),
                    vis_bytes,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                deferred_occ_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("DeferredOcc_{slot}"),
                    vis_bytes,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                vsm_frame_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("VsmFrame_{slot}"),
                    (std::mem::size_of::<GpuVsmFrame>()
                        + GeometryStreamingSystem::MAX_REGISTERED_ASSETS * 4)
                        as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?,
                vsm_wanted_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("VsmWanted_{slot}"),
                    // 64 virtual pages per level followed by fallback receiver tiles.
                    crate::layout::VSM_PAGE_WIDTHS.len() as u64 * 8
                        + u64::from(crate::layout::FAR_RECEIVER_SIDE).pow(2) / 8,
                    vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                    MemoryLocation::GpuOnly,
                )?,
                vsm_dynamic_mask_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("VsmCasterState_{slot}"),
                    40 + 320 * 8,
                    vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                    MemoryLocation::GpuOnly,
                )?,
                light_grid_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusteredLightGrid_{slot}"),
                    u64::from(
                        crate::layout::LIGHT_GRID.into_iter().product::<u32>()
                            * crate::layout::LIGHT_CELL_WORDS
                            + crate::layout::GLOBAL_LIGHT_WORDS,
                    ) * 4,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                feedback_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("GpuFeedback_{slot}"),
                    std::mem::size_of::<GpuFeedbackPacket>() as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER
                        | vk::BufferUsageFlags::TRANSFER_DST
                        | vk::BufferUsageFlags::TRANSFER_SRC,
                    MemoryLocation::GpuOnly,
                )?,
                feedback_readback_buf: {
                    let mut b = GpuBuffer::new(
                        Arc::clone(&device),
                        &format!("GpuFeedbackReadback_{slot}"),
                        std::mem::size_of::<GpuFeedbackPacket>() as u64,
                        vk::BufferUsageFlags::TRANSFER_DST,
                        MemoryLocation::GpuToCpu,
                    )?;
                    b.write_mapped(0, &[0u8; 128])?;
                    b
                },
                bvh_nodes_a_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BvhNodesA_{slot}"),
                    (Self::MAX_BVH_QUEUE * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                bvh_nodes_b_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BvhNodesB_{slot}"),
                    (Self::MAX_BVH_QUEUE * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                bvh_deferred_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BvhDeferred_{slot}"),
                    (Self::MAX_BVH_QUEUE * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                cluster_candidates_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusterCandidates_{slot}"),
                    (Self::MAX_CLUSTERS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                cluster_deferred_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusterDeferred_{slot}"),
                    (Self::MAX_CLUSTERS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                cluster_vis_pass1_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusterVisP1_{slot}"),
                    (Self::MAX_VISIBLE_TRIS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                cluster_vis_pass2_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusterVisP2_{slot}"),
                    (Self::MAX_VISIBLE_TRIS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                cluster_soft_tri_pass1_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusterSoftTriP1_{slot}"),
                    (Self::MAX_VISIBLE_TRIS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                cluster_soft_tri_pass2_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusterSoftTriP2_{slot}"),
                    (Self::MAX_VISIBLE_TRIS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                brick_vis_unsorted_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BrickVisUnsorted_{slot}"),
                    (Self::MAX_BRICK_JOBS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                brick_vis_pass1_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BrickVisP1_{slot}"),
                    (Self::MAX_BRICK_JOBS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                brick_vis_pass2_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BrickVisP2_{slot}"),
                    (Self::MAX_BRICK_JOBS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                brick_soft_unsorted_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BrickSoftUnsorted_{slot}"),
                    (Self::MAX_SOFT_BRICKS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                brick_soft_pass1_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BrickSoftP1_{slot}"),
                    (Self::MAX_SOFT_BRICKS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                brick_soft_pass2_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BrickSoftP2_{slot}"),
                    (Self::MAX_SOFT_BRICKS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                brick_depth_buckets_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BrickDepthBuckets_{slot}"),
                    1024, // 4 blocks × 64 logarithmic depth buckets × 4 bytes
                    vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                    MemoryLocation::GpuOnly,
                )?,
                shadow_near_clusters_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ShadowNearClusters_{slot}"),
                    (Self::MAX_SHADOW_CLUSTERS * Self::SHADOW_CLUSTER_BYTES) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                shadow_far_clusters_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ShadowFarClusters_{slot}"),
                    (Self::MAX_SHADOW_CLUSTERS * Self::SHADOW_CLUSTER_BYTES) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                shadow_near_bricks_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ShadowNearBricks_{slot}"),
                    (Self::MAX_SHADOW_BRICK_JOBS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                shadow_far_bricks_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ShadowFarBricks_{slot}"),
                    (Self::MAX_SHADOW_BRICK_JOBS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                mat_pixel_list_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("MatPixelList_{slot}"),
                    (Self::MAX_SHADED_PIXELS * 4) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                mat_bin_meta_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("MatBinMeta_{slot}"),
                    96, // 6 Shading Bins × 16-byte GpuShadingBinMeta
                    vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                    MemoryLocation::GpuOnly,
                )?,
                mat_args_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("MatArgs_{slot}"),
                    96, // 6 Material Shading Bins × 16-byte VkDispatchIndirectCommand
                    vk::BufferUsageFlags::STORAGE_BUFFER
                        | vk::BufferUsageFlags::INDIRECT_BUFFER
                        | vk::BufferUsageFlags::TRANSFER_DST,
                    MemoryLocation::GpuOnly,
                )?,
                vis_frame_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("VisFrameDesc_{slot}"),
                    std::mem::size_of::<GpuVisFrameDesc>() as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?,
                world_surface_buf: {
                    let mut b = GpuBuffer::new(
                        Arc::clone(&device),
                        &format!("WorldSurfaceParams_{slot}"),
                        std::mem::size_of::<GpuWorldSurfaceParams>() as u64,
                        usage,
                        MemoryLocation::CpuToGpu,
                    )?;
                    b.write_mapped(0, bytemuck::bytes_of(&GpuWorldSurfaceParams::default()))?;
                    b
                },
                atmosphere_buf: {
                    let mut b = GpuBuffer::new(
                        Arc::clone(&device),
                        &format!("AtmosphereParams_{slot}"),
                        std::mem::size_of::<GpuAtmosphereParams>() as u64,
                        usage,
                        MemoryLocation::CpuToGpu,
                    )?;
                    b.write_mapped(0, bytemuck::bytes_of(&GpuAtmosphereParams::default()))?;
                    b
                },
                svt_feedback_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("SvtFeedback_{slot}"),
                    crate::paging::FEEDBACK_BYTES as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER
                        | vk::BufferUsageFlags::TRANSFER_DST
                        | vk::BufferUsageFlags::TRANSFER_SRC,
                    MemoryLocation::GpuOnly,
                )?,
                svt_feedback_readback_buf: {
                    let mut b = GpuBuffer::new(
                        Arc::clone(&device),
                        &format!("SvtFeedbackReadback_{slot}"),
                        crate::paging::FEEDBACK_BYTES as u64,
                        vk::BufferUsageFlags::TRANSFER_DST,
                        MemoryLocation::GpuToCpu,
                    )?;
                    b.write_mapped(0, &vec![0u8; crate::paging::FEEDBACK_BYTES])?;
                    b
                },
                geom_feedback_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("GeomFeedback_{slot}"),
                    crate::paging::FEEDBACK_BYTES as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER
                        | vk::BufferUsageFlags::TRANSFER_DST
                        | vk::BufferUsageFlags::TRANSFER_SRC,
                    MemoryLocation::GpuOnly,
                )?,
                geom_feedback_readback_buf: {
                    let mut b = GpuBuffer::new(
                        Arc::clone(&device),
                        &format!("GeomFeedbackReadback_{slot}"),
                        crate::paging::FEEDBACK_BYTES as u64,
                        vk::BufferUsageFlags::TRANSFER_DST,
                        MemoryLocation::GpuToCpu,
                    )?;
                    b.write_mapped(0, &vec![0u8; crate::paging::FEEDBACK_BYTES])?;
                    b
                },
                geom_page_used_bits_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("GeomPageUsedBits_{slot}"),
                    (GeometryStreamingSystem::USED_BITS_WORDS * 4) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER
                        | vk::BufferUsageFlags::TRANSFER_DST
                        | vk::BufferUsageFlags::TRANSFER_SRC,
                    MemoryLocation::GpuOnly,
                )?,
                geom_page_used_bits_readback_buf: {
                    let mut b = GpuBuffer::new(
                        Arc::clone(&device),
                        &format!("GeomPageUsedBitsReadback_{slot}"),
                        (GeometryStreamingSystem::USED_BITS_WORDS * 4) as u64,
                        vk::BufferUsageFlags::TRANSFER_DST,
                        MemoryLocation::GpuToCpu,
                    )?;
                    b.write_mapped(0, &[0u8; GeometryStreamingSystem::USED_BITS_WORDS * 4])?;
                    b
                },
                cluster_args_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusterArgs_{slot}"),
                    cluster_args::BYTE_COUNT as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER
                        | vk::BufferUsageFlags::INDIRECT_BUFFER
                        | vk::BufferUsageFlags::TRANSFER_DST
                        | vk::BufferUsageFlags::TRANSFER_SRC,
                    MemoryLocation::GpuOnly,
                )?,
                cluster_args_readback_buf: {
                    let mut b = GpuBuffer::new(
                        Arc::clone(&device),
                        &format!("ClusterArgsReadback_{slot}"),
                        cluster_args::BYTE_COUNT as u64,
                        vk::BufferUsageFlags::TRANSFER_DST,
                        MemoryLocation::GpuToCpu,
                    )?;
                    b.write_mapped(0, &[0u8; cluster_args::BYTE_COUNT])?;
                    b
                },
            })
        };

        let frame_bufs = [make_frame_bufs(0)?, make_frame_bufs(1)?];

        let vsm_depth_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VsmStaticDynamicDepth",
            2 * 256 * 128 * 128 * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let vsm_tags_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VsmPersistentTags256",
            256 * (16 + 8),
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let vsm_mapping_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VsmMapping320",
            (320 + 30) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let vsm_dirty_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VsmDirtyList256",
            256 * 8,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let vsm_args_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VsmDispatchArgs",
            16,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::INDIRECT_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let sky_sh_buf = GpuBuffer::new(
            Arc::clone(&device),
            "RealTimeSkyLightSH_256B",
            256,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let exposure_buf = GpuBuffer::new(
            Arc::clone(&device),
            "AutoExposureHistogram64_272B",
            272,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;

        // Bake & upload static physical LUTs ONCE (128×128 Split-Sum GGX BRDF + 64×64 Heitz LTC Mat & Amp)!
        let brdf_bytes = crate::lighting_luts::bake_brdf_lut_128();
        let (ltc_mat_bytes, ltc_amp_bytes) = crate::lighting_luts::bake_ltc_luts_64();
        let lut_usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        let brdf_lut = GpuImage::new_2d(
            Arc::clone(&device),
            "StaticBrdfLut_128x128",
            128,
            128,
            vk::Format::R16G16_SFLOAT,
            lut_usage,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let ltc_mat_lut = GpuImage::new_2d(
            Arc::clone(&device),
            "StaticLtcMatLut_64x64",
            64,
            64,
            vk::Format::R16G16B16A16_SFLOAT,
            lut_usage,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let ltc_amp_lut = GpuImage::new_2d(
            Arc::clone(&device),
            "StaticLtcAmpLut_64x64",
            64,
            64,
            vk::Format::R16G16_SFLOAT,
            lut_usage,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let mut stg_lut = GpuBuffer::new(
            Arc::clone(&device),
            "StageLightingLuts",
            (brdf_bytes.len() + ltc_mat_bytes.len() + ltc_amp_bytes.len()) as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        let off_ltc_mat = brdf_bytes.len() as u64;
        let off_ltc_amp = (brdf_bytes.len() + ltc_mat_bytes.len()) as u64;
        stg_lut.write_mapped(0, &brdf_bytes)?;
        stg_lut.write_mapped(off_ltc_mat as usize, &ltc_mat_bytes)?;
        stg_lut.write_mapped(off_ltc_amp as usize, &ltc_amp_bytes)?;

        device.immediate_submit(|cmd| unsafe {
            device
                .device
                .cmd_fill_buffer(cmd, vsm_tags_buf.handle, 0, vk::WHOLE_SIZE, 0);
            device
                .device
                .cmd_fill_buffer(cmd, vsm_mapping_buf.handle, 0, vk::WHOLE_SIZE, 0);
            device
                .device
                .cmd_fill_buffer(cmd, sky_sh_buf.handle, 0, vk::WHOLE_SIZE, 0);
            device
                .device
                .cmd_fill_buffer(cmd, exposure_buf.handle, 0, vk::WHOLE_SIZE, 0);

            let lut_imgs = [brdf_lut.handle, ltc_mat_lut.handle, ltc_amp_lut.handle];
            let to_dst = lut_imgs.map(|img| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(img)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
            });
            device.device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_dst),
            );
            let make_copy = |buf_off: u64, w: u32, h: u32| {
                [vk::BufferImageCopy::default()
                    .buffer_offset(buf_off)
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D {
                        width: w,
                        height: h,
                        depth: 1,
                    })]
            };
            device.device.cmd_copy_buffer_to_image(
                cmd,
                stg_lut.handle,
                brdf_lut.handle,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &make_copy(0, 128, 128),
            );
            device.device.cmd_copy_buffer_to_image(
                cmd,
                stg_lut.handle,
                ltc_mat_lut.handle,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &make_copy(off_ltc_mat, 64, 64),
            );
            device.device.cmd_copy_buffer_to_image(
                cmd,
                stg_lut.handle,
                ltc_amp_lut.handle,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &make_copy(off_ltc_amp, 64, 64),
            );
            let to_ro = lut_imgs.map(|img| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COPY)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(img)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
            });
            device.device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_ro),
            );
        })?;
        let ro = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let brdf_lut_slot = bindless.register_sampled_image(brdf_lut.view, ro);
        let ltc_mat_slot = bindless.register_sampled_image(ltc_mat_lut.view, ro);
        let ltc_amp_slot = bindless.register_sampled_image(ltc_amp_lut.view, ro);

        Ok(Self {
            device,
            bindless,
            pipelines,
            targets,
            meshes: HashMap::new(),
            mesh_table_buf,
            next_mesh_idx: 0,
            pending_mesh_uploads: Vec::new(),
            assembly_transforms_buf,
            asset_to_assembly_slice: HashMap::new(),
            assembly_parts_used: 0,
            pending_assembly_uploads: Vec::new(),
            active_assembly_instance_count: 0,
            instances_gpu_buf,
            pending_skin_bytes: None,
            scene_origin: glam::DVec3::ZERO,
            scene_origin_initialized: false,
            last_cam_world_pos: glam::DVec3::ZERO,
            last_view_direction: glam::Vec3::ZERO,
            last_frame_index: 0,
            last_render_time_s: 0.0,
            entity_to_slot: HashMap::with_capacity(32_768),
            slot_to_entity: Vec::with_capacity(32_768),
            slot_seen_stamp: Vec::with_capacity(32_768),
            free_instance_slots: Vec::with_capacity(4_096),
            prev_instances_cpu: Vec::with_capacity(32_768),
            high_water_slot: 0,
            frame_stamp: 0,
            force_full_instance_sync: false,
            dirty_patch_count: 0,
            max_scene_bvh_depth: 1,
            vt,
            geom_streaming,
            material_table_buf,
            asset_to_mat_slot: HashMap::new(),
            material_textures: HashMap::new(),
            asset_revision: 0,
            pending_mat_uploads: vec![(0, default_mat)],
            material_slots_used: 1,
            frame_bufs,
            vsm_depth_buf,
            shadow_quality: Default::default(),
            geometry_quality: Default::default(),
            geometry_error_scale: 1.0,
            vsm_tags_buf,
            vsm_mapping_buf,
            vsm_dirty_buf,
            vsm_args_buf,
            brdf_lut,
            brdf_lut_slot,
            ltc_mat_lut,
            ltc_mat_slot,
            ltc_amp_lut,
            ltc_amp_slot,
            sky_sh_buf,
            exposure_buf,
            last_gpu_feedback: GpuFeedbackPacket::default(),
            last_svt_requests: Vec::with_capacity(512),
            svt_feedback_probe_failures: 0,
            geom_feedback_probe_failures: 0,
            last_geom_feedback_requests: Vec::with_capacity(512),
            last_geom_page_used_bits: [0u32; GeometryStreamingSystem::USED_BITS_WORDS],
            last_cluster_args: [0u32; cluster_args::WORD_COUNT],
            rays: Default::default(),
            dag_cache_dir,
            dag_assets_baked: 0,
            dag_cache_hits: 0,
            dag_cache_misses: 0,
            active_dag_instance_count: 0,
            draw_batches: Vec::new(),
            active_instance_count: 0,
            active_skeletal_foliage_count: 0,
            active_voxel_foliage_count: 0,
            active_light_count: 0,
            total_triangles_drawn: 0,
        })
    }

    fn ensure_mesh_uploaded(
        &mut self,
        id: AssetId,
        policy: ClusterGeometryComponent,
        assets: &AssetRegistry,
    ) -> Result<Option<MeshDrawInfo>> {
        let dag = self.device.supports_mesh_shader && policy.mode != GeometryMode::Traditional;
        let key = (id, dag, dag && policy.allow_voxel_fallback);
        if let Some(m) = self.meshes.get(&key) {
            return Ok(Some(m.draw_info()));
        }
        let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
            return Ok(None);
        };
        if mesh.positions.is_empty() || mesh.indices.is_empty() {
            return Ok(None);
        }
        if (self.next_mesh_idx as usize) >= Self::MAX_MESHES {
            return Ok(None);
        }

        let dag_eligible = dag && is_dag_eligible_mesh(&mesh);
        let allow_voxels = policy.allow_voxel_fallback && is_voxel_dag_mesh(&mesh);
        let count = mesh.indices.len() as u32;

        // P2 Real Cluster-Page-Level Virtual Geometry Path:
        // Loads ONLY `.ndag` v10 metadata + pinned 64 KiB Root Pages (`ZERO` full-asset vertex/skin/index
        // VRAM allocation!). Fine 128 KiB Streaming Pages stream asynchronously via `DiskIoService` + Transfer DMA!
        if dag_eligible
            && let Some((meta, cache_hit)) =
                load_or_bake_paged_dag_metadata(&mesh, allow_voxels, self.dag_cache_dir.as_deref())
        {
            let bvh_depth = meta.bvh_depth.max(1);
            if let Some((runtime_aid, ca_bda, has_voxel_bricks)) =
                self.geom_streaming.register_asset(&mesh.name, meta)?
            {
                if cache_hit {
                    self.dag_cache_hits += 1;
                } else {
                    self.dag_cache_misses += 1;
                }
                self.dag_assets_baked += 1;
                let mesh_idx = self.next_mesh_idx;
                self.next_mesh_idx += 1;
                let mut mesh_flags = 0u32;
                if allow_voxels {
                    mesh_flags |= MESH_FLAG_VOXEL_DAG;
                }
                self.pending_mesh_uploads.push((
                    mesh_idx,
                    GpuMeshTableEntry {
                        vertex_bda: 0,
                        skin_verts_bda: 0,
                        index_bda: 0,
                        cluster_asset_bda: ca_bda,
                        mesh_flags,
                        index_count: count,
                    },
                ));
                self.meshes.insert(
                    key,
                    GpuMeshBuffers {
                        vertex_buf: None,
                        skin_buf: None,
                        index_buf: None,
                        index_type: vk::IndexType::UINT32,
                        index_count: count,
                        mesh_idx,
                        bvh_depth,
                        dag_asset_id: Some(runtime_aid),
                        has_voxel_bricks,
                    },
                );
                return Ok(Some(self.meshes[&key].draw_info()));
            }
        }

        // Traditional VS/FS Mesh Path (Terrain, Water, Proxies, small props < 144 indices, or fallback GPU):
        // Slim 24-byte Static Vertex + optional 8-byte Skinning Side-Stream + 16/32-bit Index Buffer!
        let mut verts = Vec::with_capacity(mesh.positions.len());
        let has_skin =
            mesh.joints.len() == mesh.positions.len() && mesh.weights.len() == mesh.positions.len();
        let mut skin_verts = if has_skin {
            Vec::with_capacity(mesh.positions.len())
        } else {
            Vec::new()
        };
        for i in 0..mesh.positions.len() {
            let n = mesh.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
            let uv = mesh.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
            verts.push(GpuVertex {
                pos: mesh.positions[i],
                oct_normal: pack_oct_normal_snorm16x2(n),
                uv,
            });
            if has_skin {
                skin_verts.push(pack_skin_vertex(mesh.joints[i], mesh.weights[i]));
            }
        }

        let use_u16 = mesh.positions.len() <= 65_535;
        let idx_u16: Vec<u16> = if use_u16 {
            let mut v: Vec<u16> = mesh.indices.iter().map(|&i| i as u16).collect();
            if !v.len().is_multiple_of(2) {
                v.push(0); // Pad to 4-byte multiple for BDA u32-word fetches in `loadMeshIndex`!
            }
            v
        } else {
            Vec::new()
        };
        let index_type = if use_u16 {
            vk::IndexType::UINT16
        } else {
            vk::IndexType::UINT32
        };

        let v_bytes = bytemuck::cast_slice(&verts);
        let i_bytes: &[u8] = if use_u16 {
            bytemuck::cast_slice(&idx_u16)
        } else {
            bytemuck::cast_slice(&mesh.indices)
        };
        let mut stage_v = GpuBuffer::new(
            Arc::clone(&self.device),
            "StageV",
            v_bytes.len() as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        stage_v.write_mapped(0, v_bytes)?;
        let mut stage_i = GpuBuffer::new(
            Arc::clone(&self.device),
            "StageI",
            i_bytes.len() as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        stage_i.write_mapped(0, i_bytes)?;

        let mut stage_s: Option<GpuBuffer> = None;
        let skin_buf = if has_skin {
            let s_bytes: &[u8] = bytemuck::cast_slice(&skin_verts);
            let mut stg = GpuBuffer::new(
                Arc::clone(&self.device),
                "StageSkinV",
                s_bytes.len() as u64,
                vk::BufferUsageFlags::TRANSFER_SRC,
                MemoryLocation::CpuToGpu,
            )?;
            stg.write_mapped(0, s_bytes)?;
            let dst = GpuBuffer::new(
                Arc::clone(&self.device),
                &format!("MeshSkin_{}", mesh.name),
                s_bytes.len() as u64,
                vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?;
            stage_s = Some(stg);
            Some(dst)
        } else {
            None
        };

        let vertex_buf = GpuBuffer::new(
            Arc::clone(&self.device),
            &format!("MeshV_{}", mesh.name),
            v_bytes.len() as u64,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let index_buf = GpuBuffer::new(
            Arc::clone(&self.device),
            &format!("MeshI_{}", mesh.name),
            i_bytes.len() as u64,
            vk::BufferUsageFlags::TRANSFER_DST
                | vk::BufferUsageFlags::INDEX_BUFFER
                | vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;

        self.device.immediate_transfer_submit(|cmd| {
            let rv = [vk::BufferCopy {
                src_offset: 0,
                dst_offset: 0,
                size: v_bytes.len() as u64,
            }];
            let ri = [vk::BufferCopy {
                src_offset: 0,
                dst_offset: 0,
                size: i_bytes.len() as u64,
            }];
            unsafe {
                self.device
                    .device
                    .cmd_copy_buffer(cmd, stage_v.handle, vertex_buf.handle, &rv);
                self.device
                    .device
                    .cmd_copy_buffer(cmd, stage_i.handle, index_buf.handle, &ri);
                if let (Some(stg), Some(dst)) = (&stage_s, &skin_buf) {
                    let rs = [vk::BufferCopy {
                        src_offset: 0,
                        dst_offset: 0,
                        size: dst.size,
                    }];
                    self.device
                        .device
                        .cmd_copy_buffer(cmd, stg.handle, dst.handle, &rs);
                }
            }
        })?;

        let v_bda = vertex_buf.device_address;
        let s_bda = skin_buf.as_ref().map(|b| b.device_address).unwrap_or(0);
        let i_bda = index_buf.device_address;

        let mesh_idx = self.next_mesh_idx;
        self.next_mesh_idx += 1;
        let mut mesh_flags = 0u32;
        if use_u16 {
            mesh_flags |= MESH_FLAG_INDEX_U16;
        }
        self.pending_mesh_uploads.push((
            mesh_idx,
            GpuMeshTableEntry {
                vertex_bda: v_bda,
                skin_verts_bda: s_bda,
                index_bda: i_bda,
                cluster_asset_bda: 0,
                mesh_flags,
                index_count: count,
            },
        ));
        self.meshes.insert(
            key,
            GpuMeshBuffers {
                vertex_buf: Some(vertex_buf),
                skin_buf,
                index_buf: Some(index_buf),
                index_type,
                index_count: count,
                mesh_idx,
                bvh_depth: 1,
                dag_asset_id: None,
                has_voxel_bricks: false,
            },
        );
        Ok(Some(self.meshes[&key].draw_info()))
    }

    #[inline]
    pub fn assembly_parts_used(&self) -> u32 {
        self.assembly_parts_used
    }

    /// Refresh a material slot in place for all instances, including assembly parts.
    /// Texture backing resources are retired against the last submitted timeline.
    fn refresh_material_pool(&mut self, assets: &AssetRegistry) -> Result<()> {
        if self.asset_revision == assets.revision() {
            return Ok(());
        }
        let (revision, updates) = assets.changes_since(self.asset_revision);
        if self.asset_to_mat_slot.is_empty() {
            self.asset_revision = revision;
            return Ok(());
        }
        let mut materials = HashSet::new();
        let mut textures = HashSet::new();
        if let Some(updates) = &updates {
            for change in updates {
                if change.cast::<MaterialAsset>().is_some()
                    || change.cast::<MaterialParameters>().is_some()
                    || change.cast::<TextureSet>().is_some()
                {
                    materials.insert(change.id);
                } else if change.cast::<TextureAsset>().is_some() {
                    textures.insert(change.id);
                }
            }
        } else {
            textures.extend(
                self.material_textures
                    .values()
                    .flatten()
                    .filter(|id| id.is_valid())
                    .copied(),
            );
        }
        if !textures.is_empty() {
            let retire = self
                .device
                .graphics_timeline_value
                .load(std::sync::atomic::Ordering::Acquire);
            for &id in &textures {
                for usage in [
                    TextureUsage::Color,
                    TextureUsage::LutPalette,
                    TextureUsage::LinearData,
                    TextureUsage::NormalMap,
                ] {
                    self.vt.unload_texture(id, usage, retire);
                }
            }
        }
        if updates.is_none() || !materials.is_empty() || !textures.is_empty() {
            let dirty = self
                .asset_to_mat_slot
                .iter()
                .filter_map(|(&k, &slot)| {
                    (updates.is_none()
                        || [k.base, k.parameters, k.textures]
                            .iter()
                            .any(|id| materials.contains(id))
                        || self.material_textures[&k]
                            .iter()
                            .any(|id| textures.contains(id)))
                    .then_some((k, slot))
                })
                .collect::<Vec<_>>();
            for (key, slot) in dirty {
                self.upload_material(key, assets, Some(slot))?;
            }
        }
        self.asset_revision = revision;
        Ok(())
    }
    fn ensure_material_slot(&mut self, id: MaterialKey, assets: &AssetRegistry) -> Result<u32> {
        if !id.base.is_valid() {
            return Ok(0);
        }
        if let Some(&slot) = self.asset_to_mat_slot.get(&id) {
            return Ok(slot);
        }
        self.upload_material(id, assets, None)
    }
    fn upload_material(
        &mut self,
        id: MaterialKey,
        assets: &AssetRegistry,
        existing_slot: Option<u32>,
    ) -> Result<u32> {
        let Some(m) = id.resolve(assets) else {
            return Ok(existing_slot.unwrap_or(0));
        };
        self.material_textures.insert(id, m.texture_ids());
        let albedo_vt = match m.albedo_tex {
            Some(th) => self
                .vt
                .resolve_or_upload(th.id, assets, TextureUsage::Color)?,
            None => u32::MAX,
        };
        let uv_lut_vt = match m.uv_lut_tex {
            Some(th) => self
                .vt
                .resolve_or_upload(th.id, assets, TextureUsage::LutPalette)?,
            None => u32::MAX,
        };
        let normal_vt = match m.normal_tex {
            Some(th) => self
                .vt
                .resolve_or_upload(th.id, assets, TextureUsage::NormalMap)?,
            None => u32::MAX,
        };
        let orm_vt = match m.orm_tex {
            Some(th) => self
                .vt
                .resolve_or_upload(th.id, assets, TextureUsage::LinearData)?,
            None => u32::MAX,
        };
        let detail_a_vt = match m.detail_tex_a {
            Some(th) => self
                .vt
                .resolve_or_upload(th.id, assets, TextureUsage::Color)?,
            None => u32::MAX,
        };
        let detail_b_vt = match m.detail_tex_b {
            Some(th) => self
                .vt
                .resolve_or_upload(th.id, assets, TextureUsage::Color)?,
            None => u32::MAX,
        };
        let detail_c_vt = match m.detail_tex_c {
            Some(th) => self
                .vt
                .resolve_or_upload(th.id, assets, TextureUsage::Color)?,
            None => u32::MAX,
        };
        let mat_slot = if let Some(s) = existing_slot {
            s
        } else if (self.material_slots_used as usize) < Self::MAX_MATERIALS {
            let s = self.material_slots_used;
            self.material_slots_used += 1;
            self.asset_to_mat_slot.insert(id, s);
            s
        } else {
            return Ok(0);
        };
        let encoded = encode_material_gpu(
            &m,
            albedo_vt,
            uv_lut_vt,
            normal_vt,
            orm_vt,
            detail_a_vt,
            detail_b_vt,
            detail_c_vt,
        );
        self.pending_mat_uploads.push((mat_slot, encoded));
        Ok(mat_slot)
    }

    /// Upload a `NaniteAssemblyAsset` ONCE into the persistent `GpuOnly` `AssemblyTransforms` SSBO!
    /// All instances of the same assembly share the exact same `(offset, count)` slice on GPU
    /// (zero CPU flattening, zero duplicated part transforms or DAGs!).
    pub fn ensure_assembly_uploaded(
        &mut self,
        asm_id: AssetId,
        assets: &AssetRegistry,
    ) -> Result<Option<(u32, u32, u32, u64)>> {
        if let Some(&cached) = self.asset_to_assembly_slice.get(&asm_id) {
            return Ok(Some(cached));
        }
        let Some(asm) = assets.get(AssetHandle::<NaniteAssemblyAsset>::new(asm_id)) else {
            return Ok(None);
        };
        if asm.placements.is_empty() {
            return Ok(None);
        }

        // Resolve every unique part mesh & material ONCE!
        struct ResolvedPart {
            mesh_idx: u32,
            mat_idx: u32,
            bounds_sphere: [f32; 4],
            bvh_depth: u32,
            tri_count: u64,
        }
        let mut resolved_parts: Vec<Option<ResolvedPart>> = Vec::with_capacity(asm.parts.len());
        for part in &asm.parts {
            let Some((mesh_idx, _, _, i_count, use_dag, bvh_depth)) =
                self.ensure_mesh_uploaded(part.mesh.id, Default::default(), assets)?
            else {
                resolved_parts.push(None);
                continue;
            };
            if !use_dag {
                resolved_parts.push(None);
                continue;
            }
            let mat_idx = self.ensure_material_slot(MaterialKey::new(part.material.id), assets)?;
            let bounds_sphere = assets
                .get(part.mesh)
                .map(|m| {
                    [
                        m.bounds_center[0],
                        m.bounds_center[1],
                        m.bounds_center[2],
                        m.bounds_radius,
                    ]
                })
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            resolved_parts.push(Some(ResolvedPart {
                mesh_idx,
                mat_idx,
                bounds_sphere,
                bvh_depth,
                tri_count: (i_count as u64) / 3,
            }));
        }

        let offset = self.assembly_parts_used;
        let mut count = 0u32;
        let mut max_depth = 1u32;
        let mut eff_tris = 0u64;
        for pl in &asm.placements {
            let Some(Some(rp)) = resolved_parts.get(pl.part_index as usize) else {
                continue;
            };
            if (offset + count) as usize >= Self::MAX_ASSEMBLY_PARTS {
                break;
            }
            let rows = mat4_to_rows3(pl.local_transform);
            let gpu_part = GpuAssemblyPart {
                local_row0: rows[0],
                local_row1: rows[1],
                local_row2: rows[2],
                part_mesh_idx: rp.mesh_idx,
                part_material_idx: rp.mat_idx,
                parent_bone_idx: pl.bone_index,
                tint_packed: pack_unorm8x4(pl.tint),
                part_bounds_sphere: rp.bounds_sphere,
            };
            self.pending_assembly_uploads
                .push((offset + count, gpu_part));
            count += 1;
            max_depth = max_depth.max(rp.bvh_depth);
            eff_tris += rp.tri_count;
        }
        if count == 0 {
            return Ok(None);
        }
        self.assembly_parts_used = offset + count;
        let entry = (offset, count, max_depth, eff_tris);
        self.asset_to_assembly_slice.insert(asm_id, entry);
        Ok(Some(entry))
    }

    /// Drain newly-registered materials, mesh-table entries, assembly transforms, and per-slot skinning
    /// matrices into `StagingRingBuffer` for zero-stall Dedicated Transfer Queue DMA updates!
    pub fn drain_gpu_scene_transfers(
        &mut self,
        frame_slot: usize,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
    ) -> Result<Vec<StagingCopyCmd>> {
        let slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        let mut copies = Vec::new();
        if !self.pending_mat_uploads.is_empty() {
            // Coalesce duplicate slot writes in the same frame to prevent Transfer WAW hazards!
            let mut latest: BTreeMap<u32, GpuMaterial> = BTreeMap::new();
            for (slot_idx, gpu_mat) in self.pending_mat_uploads.drain(..) {
                latest.insert(slot_idx, gpu_mat);
            }
            let mat_size = std::mem::size_of::<GpuMaterial>() as u64;
            let mut remaining = Vec::new();
            for (slot_idx, gpu_mat) in latest {
                if let Some(alloc) = staging.allocate_and_write(bytemuck::bytes_of(&gpu_mat), 16)? {
                    copies.push(StagingCopyCmd {
                        src_buffer: alloc.buffer,
                        src_offset: alloc.offset,
                        dst_buffer: self.material_table_buf.handle,
                        dst_offset: (slot_idx as u64) * mat_size,
                        size: mat_size,
                    });
                } else {
                    remaining.push((slot_idx, gpu_mat));
                }
            }
            self.pending_mat_uploads = remaining;
        }
        if !self.pending_mesh_uploads.is_empty() {
            let mut latest: BTreeMap<u32, GpuMeshTableEntry> = BTreeMap::new();
            for (mesh_idx, entry) in self.pending_mesh_uploads.drain(..) {
                latest.insert(mesh_idx, entry);
            }
            let entry_size = std::mem::size_of::<GpuMeshTableEntry>() as u64;
            let mut remaining = Vec::new();
            for (mesh_idx, entry) in latest {
                if let Some(alloc) = staging.allocate_and_write(bytemuck::bytes_of(&entry), 16)? {
                    copies.push(StagingCopyCmd {
                        src_buffer: alloc.buffer,
                        src_offset: alloc.offset,
                        dst_buffer: self.mesh_table_buf.handle,
                        dst_offset: (mesh_idx as u64) * entry_size,
                        size: entry_size,
                    });
                } else {
                    remaining.push((mesh_idx, entry));
                }
            }
            self.pending_mesh_uploads = remaining;
        }
        if !self.pending_assembly_uploads.is_empty() {
            let mut latest: BTreeMap<u32, GpuAssemblyPart> = BTreeMap::new();
            for (part_slot, part) in self.pending_assembly_uploads.drain(..) {
                latest.insert(part_slot, part);
            }
            let part_size = std::mem::size_of::<GpuAssemblyPart>() as u64;
            let mut remaining = Vec::new();
            for (part_slot, part) in latest {
                if let Some(alloc) = staging.allocate_and_write(bytemuck::bytes_of(&part), 16)? {
                    copies.push(StagingCopyCmd {
                        src_buffer: alloc.buffer,
                        src_offset: alloc.offset,
                        dst_buffer: self.assembly_transforms_buf.handle,
                        dst_offset: (part_slot as u64) * part_size,
                        size: part_size,
                    });
                } else {
                    remaining.push((part_slot, part));
                }
            }
            self.pending_assembly_uploads = remaining;
        }
        if let Some(skin_bytes) = self.pending_skin_bytes.take()
            && !skin_bytes.is_empty()
            && let Some(alloc) = staging.allocate_and_write(&skin_bytes, 64)?
        {
            copies.push(StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer: self.frame_bufs[slot].skins_gpu_buf.handle,
                dst_offset: 0,
                size: alloc.size,
            });
        }
        if !copies.is_empty() {
            staging.mark_submitted(cur_tl);
        }
        Ok(copies)
    }

    /// Publish per-asset page revisions to the shadow cache for this frame.
    pub fn publish_geometry_revisions(&mut self, frame_slot: usize) -> Result<()> {
        // Only write the retired slot, after staging this frame's geometry fixups.
        self.frame_bufs[frame_slot].vsm_frame_buf.write_mapped(
            std::mem::size_of::<GpuVsmFrame>(),
            bytemuck::cast_slice(&self.geom_streaming.revisions),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_frame(
        &mut self,
        frame_slot: usize,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        taa_blend: f32,
        denoise_mode: u32,
        atmosphere: GpuAtmosphereParams,
        world_surface: GpuWorldSurfaceParams,
        budgets: crate::PageBudgets,
        shadows_enabled: bool,
    ) -> Result<()> {
        let slot = frame_slot % MAX_FRAMES_IN_FLIGHT;

        // 0. Zero-stall readback of GPU->CPU feedback, deduplicated SVT tile keys & Cluster DAG counters (`N - 2`)!
        if snapshot.frame_index >= MAX_FRAMES_IN_FLIGHT as u64 {
            if let Ok(bytes) = self.frame_bufs[slot].feedback_readback_buf.read_mapped()
                && bytes.len() >= std::mem::size_of::<GpuFeedbackPacket>()
            {
                self.last_gpu_feedback = *bytemuck::from_bytes::<GpuFeedbackPacket>(
                    &bytes[..std::mem::size_of::<GpuFeedbackPacket>()],
                );
            }
            let args_bytes = std::mem::size_of_val(&self.last_cluster_args);
            if let Ok(cbytes) = self.frame_bufs[slot]
                .cluster_args_readback_buf
                .read_mapped()
                && cbytes.len() >= args_bytes
            {
                self.last_cluster_args
                    .copy_from_slice(bytemuck::cast_slice(&cbytes[..args_bytes]));
            }
            let fb = &self.frame_bufs[slot];
            self.svt_feedback_probe_failures = crate::paging::read_feedback(
                fb.svt_feedback_readback_buf.read_mapped()?,
                &mut self.last_svt_requests,
            );
            self.geom_feedback_probe_failures = crate::paging::read_feedback(
                fb.geom_feedback_readback_buf.read_mapped()?,
                &mut self.last_geom_feedback_requests,
            );
            self.last_geom_page_used_bits = [0u32; GeometryStreamingSystem::USED_BITS_WORDS];
            let used_bytes = GeometryStreamingSystem::USED_BITS_WORDS * 4;
            if let Ok(ubytes) = self.frame_bufs[slot]
                .geom_page_used_bits_readback_buf
                .read_mapped()
                && ubytes.len() >= used_bytes
            {
                self.last_geom_page_used_bits
                    .copy_from_slice(bytemuck::cast_slice(&ubytes[..used_bytes]));
            }
        }

        self.refresh_material_pool(assets)?;
        // Only resolve combinations that have never been used.
        for view in snapshot.scene.instance_batches() {
            for surface in view.surfaces {
                if surface.material.base.is_valid() {
                    self.ensure_material_slot(surface.material, assets)?;
                }
            }
        }

        // 2. Chunk-quantized LWC Persistent Scene Origin (`1024m` snap -> static instances stay bit-identical!)
        let cam_wp = snapshot.camera.world_pos;
        if !self.scene_origin_initialized
            || (cam_wp - self.scene_origin).abs().max_element() > 1024.0
        {
            self.scene_origin = (cam_wp / 1024.0).floor() * 1024.0;
            self.scene_origin_initialized = true;
            self.force_full_instance_sync = true;
        }
        let scene_origin = self.scene_origin;
        let scene_origin_delta = (cam_wp - scene_origin).as_vec3();

        // 2A. Upload referenced meshes & group traditional (non-DAG) items deterministically via `BTreeMap`
        // (eliminating per-frame O(N log N) sorting of all 28k+ snapshot items!).
        struct PreparedMeta<'a> {
            item: crate::RenderItem<'a>,
            mesh_idx: u32,
            mat_idx: u32,
            flags: u32,
            use_dag: bool,
            asm_offset: u32,
            asm_count: u32,
        }
        let mut prepared: Vec<PreparedMeta> = Vec::with_capacity(snapshot.scene.instance_count());
        type BatchKey = (AssetId, bool, bool);
        type BatchData = (vk::Buffer, vk::IndexType, u32, Vec<usize>);
        let mut trad_groups = BTreeMap::<BatchKey, BatchData>::new();
        let mut skeletal_foliage_cnt = 0u32;
        let mut voxel_foliage_cnt = 0u32;
        let mut dag_inst_cnt = 0u32;
        let mut asm_inst_cnt = 0u32;
        let mut max_bvh_depth = 1u32;
        let mut tri_sum = 0u64;

        for item in snapshot.scene.instances() {
            let mut flags = 0u32;
            if item.geometry().tags.contains(EntityTags::VOXEL_FOLIAGE) {
                flags |= INST_FLAG_FOLIAGE;
                if !item.dynamic() {
                    flags |= INST_FLAG_VSM_STATIC_SKIN;
                }
                voxel_foliage_cnt += 1;
            } else if item.geometry().tags.contains(EntityTags::WIND_ANIMATED) {
                flags |= INST_FLAG_FOLIAGE;
                if !item.dynamic() {
                    flags |= INST_FLAG_VSM_STATIC_SKIN;
                }
                skeletal_foliage_cnt += 1;
            }
            if item.geometry().tags.contains(EntityTags::WATER_EFFECT) {
                flags |= INST_FLAG_WATER;
            }
            let is_proxy = item.geometry().tags.contains(EntityTags::HLOD_PROXY);
            if is_proxy {
                flags |= INST_FLAG_HLOD_PROXY;
            }
            let cast_shadow = item.geometry().tags.contains(EntityTags::CAST_SHADOW);
            if cast_shadow {
                flags |= INST_FLAG_CAST_SHADOW_NEAR;
            }
            let far_shadow_caster =
                cast_shadow && (is_proxy || item.bounds().radius >= FAR_SHADOW_MIN_RADIUS_M);
            if far_shadow_caster {
                flags |= INST_FLAG_CAST_SHADOW_FAR;
            }

            if item.geometry().assembly.is_valid() {
                let Some((asm_offset, asm_count, asm_depth, asm_tris)) =
                    self.ensure_assembly_uploaded(item.geometry().assembly, assets)?
                else {
                    continue;
                };
                dag_inst_cnt += 1;
                asm_inst_cnt += 1;
                max_bvh_depth = max_bvh_depth.max(asm_depth);
                tri_sum += asm_tris;
                prepared.push(PreparedMeta {
                    item,
                    mesh_idx: 0,
                    mat_idx: 0,
                    flags,
                    use_dag: true,
                    asm_offset,
                    asm_count,
                });
                continue;
            }

            let Some((mesh_idx, i_buf, i_type, i_count, use_dag, mesh_bvh_depth)) =
                self.ensure_mesh_uploaded(item.geometry().mesh.id, item.geometry().policy, assets)?
            else {
                continue;
            };
            let mat_idx = self
                .asset_to_mat_slot
                .get(&item.surface().material)
                .copied()
                .unwrap_or(0);

            if use_dag {
                dag_inst_cnt += 1;
                max_bvh_depth = max_bvh_depth.max(mesh_bvh_depth);
            } else {
                let p_idx = prepared.len();
                trad_groups
                    .entry((item.geometry().mesh.id, cast_shadow, far_shadow_caster))
                    .or_insert_with(|| (i_buf, i_type, i_count, Vec::new()))
                    .3
                    .push(p_idx);
            }
            tri_sum += (i_count as u64) / 3;
            prepared.push(PreparedMeta {
                item,
                mesh_idx,
                mat_idx,
                flags,
                use_dag,
                asm_offset: 0,
                asm_count: 0,
            });
        }

        // Assign deterministic traditional draw batches & `visible_*` offsets
        self.draw_batches.clear();
        let mut trad_batch_map: Vec<(u32, u32)> = vec![(0, 0); prepared.len()];
        let mut trad_slot_cursor = 0u32;
        for ((_, cast_shadow, far_shadow_caster), (ib, it, ic, members)) in trad_groups {
            if self.draw_batches.len() >= Self::MAX_BATCHES {
                break;
            }
            let b_idx = self.draw_batches.len() as u32;
            let b_base = trad_slot_cursor;
            let count = members.len() as u32;
            for p_idx in members {
                trad_batch_map[p_idx] = (b_idx, b_base);
            }
            self.draw_batches.push(DrawBatch {
                batch_idx: b_idx,
                index_buffer: ib,
                index_type: it,
                index_count: ic,
                base_instance: b_base,
                instance_count: count,
                cast_shadow,
                far_shadow_caster,
            });
            trad_slot_cursor += count;
        }

        // 2B. Persistent `EntityId -> GPUScene slot` allocator with `INST_FLAG_TOMBSTONE` free-list!
        // Static entities keep identical slots across chunk streaming -> zero cascade dirty re-uploads!
        self.frame_stamp = self.frame_stamp.wrapping_add(1).max(1);
        let stamp = self.frame_stamp;
        let uploaded_skin_count = snapshot
            .scene
            .skin_matrices
            .len()
            .min(Self::MAX_SKIN_MATRICES);
        let mut dynamic_prev_models: Vec<GpuPrevModel> = Vec::with_capacity(256);
        let mut dirty_patches: Vec<GpuInstancePatch> = Vec::with_capacity(256);

        for (p_idx, meta) in prepared.iter().enumerate() {
            let item = meta.item;
            let slot_idx = if let Some(&existing) = self.entity_to_slot.get(&item.entity()) {
                existing
            } else if let Some(reused) = self.free_instance_slots.pop() {
                self.entity_to_slot.insert(item.entity(), reused);
                self.slot_to_entity[reused as usize] = Some(item.entity());
                reused
            } else if self.slot_to_entity.len() < Self::MAX_INSTANCES {
                let s = self.slot_to_entity.len() as u32;
                self.entity_to_slot.insert(item.entity(), s);
                self.slot_to_entity.push(Some(item.entity()));
                self.slot_seen_stamp.push(0);
                self.prev_instances_cpu.push(GpuDrawInstance {
                    flags_and_skin: INST_FLAG_TOMBSTONE,
                    ..Default::default()
                });
                s
            } else {
                break;
            };
            let s_usize = slot_idx as usize;
            if self.slot_seen_stamp[s_usize] == stamp {
                continue;
            }
            self.slot_seen_stamp[s_usize] = stamp;
            self.high_water_slot = self.high_water_slot.max(slot_idx + 1);

            let (safe_skin_off, safe_prev_skin_off, safe_skin_cnt) = if item.skin().offset
                != u32::MAX
                && (item.skin().offset as usize).saturating_add(item.skin().count as usize)
                    <= uploaded_skin_count
            {
                let p_off = if item.skin().previous != u32::MAX
                    && (item.skin().previous as usize).saturating_add(item.skin().count as usize)
                        <= uploaded_skin_count
                {
                    item.skin().previous
                } else {
                    item.skin().offset
                };
                (item.skin().offset, p_off, item.skin().count)
            } else {
                (u32::MAX, u32::MAX, 0)
            };

            let prev_model_idx =
                if item.dynamic() && dynamic_prev_models.len() < Self::MAX_DYNAMIC_PREV_MODELS {
                    let pm_idx = dynamic_prev_models.len() as u32;
                    let pr = mat4_to_rows3(item.previous_model_at(cam_wp));
                    dynamic_prev_models.push(GpuPrevModel {
                        row0: pr[0],
                        row1: pr[1],
                        row2: pr[2],
                    });
                    pm_idx
                } else {
                    u32::MAX
                };

            let m_scene = item.model_at(scene_origin);
            let rows = mat4_to_rows3(m_scene);
            let bc_scene = item.bounds_center_at(scene_origin);
            let mut flags_and_skin = (meta.flags & 0xFFFF) | ((safe_skin_cnt.min(255)) << 16);
            if item.geometry().tags.contains(EntityTags::CLUSTER_LOD) {
                flags_and_skin |= INST_FLAG_CLUSTER_LOD;
            }
            let (cur_batch_idx, cur_batch_base) = if meta.use_dag {
                (0u32, 0u32)
            } else {
                trad_batch_map[p_idx]
            };
            let batch_and_base = (cur_batch_idx & 0xFFF) | ((cur_batch_base & 0xF_FFFF) << 12);

            let inst = GpuDrawInstance {
                model_row0: rows[0],
                model_row1: rows[1],
                model_row2: rows[2],
                bounds_sphere: [bc_scene.x, bc_scene.y, bc_scene.z, item.bounds().radius],
                tint_packed: pack_unorm8x4(item.surface().tint),
                mesh_idx: meta.mesh_idx,
                material_idx: meta.mat_idx,
                prev_model_idx,
                skin_offset: safe_skin_off,
                prev_skin_offset: safe_prev_skin_off,
                flags_and_skin,
                batch_and_base,
                assembly_transform_offset: meta.asm_offset,
                assembly_transform_count: meta.asm_count,
                // Key follows the entity across GPU slot reuse, LOD and page changes.
                motion_key: item.entity().index ^ item.entity().generation.wrapping_mul(0x9e3779b9),
                motion_invalid: u32::from(
                    !item.motion_valid()
                        || (item.dynamic() && prev_model_idx == u32::MAX)
                        || safe_skin_cnt.min(255) != item.skin().count
                        || safe_prev_skin_off != item.skin().previous,
                ),
            };

            if self.force_full_instance_sync || self.prev_instances_cpu[s_usize] != inst {
                self.prev_instances_cpu[s_usize] = inst;
                dirty_patches.push(GpuInstancePatch {
                    dst_slot: slot_idx,
                    _p0: 0,
                    _p1: 0,
                    _p2: 0,
                    inst,
                });
            }
        }

        // Tombstone any entity that despawned or streamed out this frame & return its slot to the free-list!
        let tomb_inst = GpuDrawInstance {
            flags_and_skin: INST_FLAG_TOMBSTONE,
            ..Default::default()
        };
        for s_usize in 0..(self.high_water_slot as usize) {
            if let Some(eid) = self.slot_to_entity[s_usize]
                && self.slot_seen_stamp[s_usize] != stamp
            {
                self.entity_to_slot.remove(&eid);
                self.slot_to_entity[s_usize] = None;
                self.free_instance_slots.push(s_usize as u32);
                self.prev_instances_cpu[s_usize] = tomb_inst;
                dirty_patches.push(GpuInstancePatch {
                    dst_slot: s_usize as u32,
                    _p0: 0,
                    _p1: 0,
                    _p2: 0,
                    inst: tomb_inst,
                });
            }
        }
        while self.high_water_slot > 0
            && self.slot_to_entity[(self.high_water_slot - 1) as usize].is_none()
        {
            self.high_water_slot -= 1;
        }
        self.force_full_instance_sync = false;

        self.active_instance_count = self.high_water_slot;
        self.active_dag_instance_count = dag_inst_cnt;
        self.active_assembly_instance_count = asm_inst_cnt;
        self.active_skeletal_foliage_count = skeletal_foliage_cnt;
        self.active_voxel_foliage_count = voxel_foliage_cnt;
        self.max_scene_bvh_depth = max_bvh_depth.max(1);
        self.dirty_patch_count = dirty_patches.len() as u32;

        // Pre-seed indirect draw buffers (`instance_count = 0`; GPU compute culling atomically increments!)
        let init_indirect: Vec<DrawIndexedIndirectCmd> = self
            .draw_batches
            .iter()
            .map(|b| DrawIndexedIndirectCmd {
                index_count: b.index_count,
                instance_count: 0,
                first_index: 0,
                vertex_offset: 0,
                first_instance: 0,
            })
            .collect();

        self.total_triangles_drawn = tri_sum;

        // 3. Upload Camera (with GPU frustum planes), Lights, Materials, Instances, Indirect Cmds, Skins & GpuVisFrameDesc
        let cam = &snapshot.camera;
        let view = cam.view_matrix();
        let proj = cam.proj_matrix_reverse_z();
        let vp = proj * view;
        let inv_vp = vp.inverse();
        let shadow_vp = cam.shadow_view_proj();
        let shadow_vp_far = cam.shadow_view_proj_far();
        let frustum_planes = cam.frustum_planes();
        let light_count = snapshot.scene.lights.len().min(Self::MAX_LIGHTS) as u32;
        self.active_light_count = light_count;

        let direction = (cam.target - cam.world_pos).as_vec3().normalize_or_zero();
        let camera_cut = snapshot.frame_index <= 1
            || direction.dot(self.last_view_direction) < 0.7
            || snapshot.frame_index != self.last_frame_index.wrapping_add(1)
            || (cam_wp - self.last_cam_world_pos).length() > 25.0;
        self.last_view_direction = direction;
        self.last_cam_world_pos = cam_wp;
        self.last_frame_index = snapshot.frame_index;
        let camera_flags = if camera_cut {
            CAMERA_FLAG_RESET_HISTORY
        } else {
            0
        };

        let mesh_table_bda = self.mesh_table_buf.device_address;
        let instances_gpu_bda = self.instances_gpu_buf.device_address;
        let skins_gpu_bda = self.frame_bufs[slot].skins_gpu_buf.device_address;
        let stats = self.geom_streaming.stats;
        let demand = stats.active_used_pages + stats.feedback_requests;
        self.geometry_error_scale = self
            .geometry_quality
            .update(demand as f32 / GeometryStreamingSystem::MAX_STREAMING_PAGES as f32);
        let pressure = self.last_gpu_feedback.shadow_pressure();
        let shadow_scale = self.shadow_quality.update(pressure) * self.geometry_error_scale;
        let gpu_cam = GpuCamera {
            view: view.to_cols_array_2d(),
            proj: proj.to_cols_array_2d(),
            view_proj: vp.to_cols_array_2d(),
            inv_view_proj: inv_vp.to_cols_array_2d(),
            prev_view_proj: snapshot.prev_view_proj.to_cols_array_2d(),
            shadow_view_proj: shadow_vp.to_cols_array_2d(),
            shadow_view_proj_far: shadow_vp_far.to_cols_array_2d(),
            frustum_planes,
            camera_world_pos: [
                cam.world_pos.x as f32,
                cam.world_pos.y as f32,
                cam.world_pos.z as f32,
                cam.time_s,
            ],
            sun_dir_and_hour: [
                cam.sun_toward_sky.x,
                cam.sun_toward_sky.y,
                cam.sun_toward_sky.z,
                cam.hour_of_day,
            ],
            moon_dir_and_wind: [
                cam.moon_toward_sky.x,
                cam.moon_toward_sky.y,
                cam.moon_toward_sky.z,
                cam.wind_strength,
            ],
            sky_and_exposure: [0.5, 0.72, 1.0, cam.exposure_ev],
            screen_and_counts: [
                self.targets.width,
                self.targets.height,
                light_count,
                snapshot.frame_index as u32,
            ],
            jitter_and_flags: [
                cam.jitter_ndc[0],
                cam.jitter_ndc[1],
                taa_blend,
                denoise_mode as f32,
            ],
            scene_origin_delta: [
                scene_origin_delta.x,
                scene_origin_delta.y,
                scene_origin_delta.z,
                self.max_scene_bvh_depth as f32,
            ],
            shadow_cascade_params: [100.0, 720.0, 0.16 * shadow_scale, 1.80 * shadow_scale],
            mesh_table_bda,
            prev_models_bda: self.frame_bufs[slot].prev_models_buf.device_address,
            svt_page_table_bda: self.vt.page_table_bda(),
            primary_shadow_light_idx: snapshot.scene.primary_shadow_light_idx,
            camera_flags,
            geom_root_pool_bda: self.geom_streaming.root_pool_bda(),
            geom_stream_pool_bda: self.geom_streaming.stream_pool_bda(),
            feedback_mask: crate::paging::FEEDBACK_MASK,
            shadow_streaming: u32::from(shadows_enabled && budgets.shadow_geometry_installs > 0),
            geom_feedback_bda: self.frame_bufs[slot].geom_feedback_buf.device_address,
            geom_page_used_bits_bda: self.frame_bufs[slot].geom_page_used_bits_buf.device_address,
            assembly_transforms_bda: self.assembly_transforms_buf.device_address,
        };

        let mut gpu_vsm = cam.build_vsm_frame(snapshot.frame_index);
        for level in &mut gpu_vsm.levels {
            level[3] ^= shadow_scale.to_bits() as i32;
        }
        gpu_vsm.limits[3] = budgets.shadow_updates.min(gpu_vsm.limits[2]);
        let vis64_bda = self.targets.vis64_buf.device_address;
        let shading_mask_bda = self.targets.shading_mask_buf.device_address;
        let vt_table_bda = self.vt.table_bda();
        let mat_table_bda = self.material_table_buf.device_address;
        let mut ws = world_surface;
        ws.weather_and_globals[2] = self.vt.stats.residency_mip_bias;
        // Displacement uses the render clock, which can pause or scrub independently of simulation.
        ws.weather_and_globals[3] = if camera_cut {
            0.0
        } else {
            cam.time_s - self.last_render_time_s
        };
        self.last_render_time_s = cam.time_s;
        let fb = &mut self.frame_bufs[slot];
        fb.world_surface_buf
            .write_mapped(0, bytemuck::bytes_of(&ws))?;
        fb.atmosphere_buf
            .write_mapped(0, bytemuck::bytes_of(&atmosphere))?;
        let world_surface_bda = fb.world_surface_buf.device_address;
        let gpu_vis_frame = GpuVisFrameDesc {
            camera_bda: fb.camera_buf.device_address,
            vis64_bda,
            instances_bda: instances_gpu_bda,
            materials_bda: mat_table_bda,
            skin_mats_bda: skins_gpu_bda,
            vt_table_bda,
            feedback_bda: fb.feedback_buf.device_address,
            vis_tri_p1_bda: fb.cluster_vis_pass1_buf.device_address,
            vis_tri_p2_bda: fb.cluster_vis_pass2_buf.device_address,
            vis_brick_p1_bda: fb.brick_vis_pass1_buf.device_address,
            vis_brick_p2_bda: fb.brick_vis_pass2_buf.device_address,
            soft_brick_p1_bda: fb.brick_soft_pass1_buf.device_address,
            soft_brick_p2_bda: fb.brick_soft_pass2_buf.device_address,
            trad_vis_p1_bda: fb.visible_main_buf.device_address,
            trad_vis_p2_bda: fb.visible_pass2_buf.device_address,
            mat_pixel_list_bda: fb.mat_pixel_list_buf.device_address,
            mat_bin_meta_bda: fb.mat_bin_meta_buf.device_address,
            mat_args_bda: fb.mat_args_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            shading_mask_bda,
            world_surface_bda,
            svt_feedback_bda: fb.svt_feedback_buf.device_address,
            soft_tri_p1_bda: fb.cluster_soft_tri_pass1_buf.device_address,
            soft_tri_p2_bda: fb.cluster_soft_tri_pass2_buf.device_address,
        };
        fb.vis_frame_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_vis_frame))?;
        fb.camera_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_cam))?;
        fb.vsm_frame_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_vsm))?;
        if !dirty_patches.is_empty() {
            fb.dirty_patches_buf
                .write_mapped(0, bytemuck::cast_slice(&dirty_patches))?;
        }
        if !dynamic_prev_models.is_empty() {
            fb.prev_models_buf
                .write_mapped(0, bytemuck::cast_slice(&dynamic_prev_models))?;
        }
        if !init_indirect.is_empty() {
            let ind_bytes = bytemuck::cast_slice(&init_indirect);
            fb.indirect_main_buf.write_mapped(0, ind_bytes)?;
            fb.indirect_pass2_buf.write_mapped(0, ind_bytes)?;
            fb.indirect_near_buf.write_mapped(0, ind_bytes)?;
            fb.indirect_far_buf.write_mapped(0, ind_bytes)?;
        }
        if light_count > 0 {
            fb.lights_buf.write_mapped(
                0,
                bytemuck::cast_slice(&snapshot.scene.lights[..light_count as usize]),
            )?;
        }
        if !snapshot.scene.skin_matrices.is_empty() {
            let n = snapshot
                .scene
                .skin_matrices
                .len()
                .min(Self::MAX_SKIN_MATRICES);
            self.pending_skin_bytes =
                Some(bytemuck::cast_slice(&snapshot.scene.skin_matrices[..n]).to_vec());
        }

        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn create_graphics_pipeline(
    device: &VulkanDevice,
    layout: vk::PipelineLayout,
    vs_spv: &[u8],
    fs_spv: Option<&[u8]>,
    color_formats: &[vk::Format],
    depth_format: vk::Format,
    cull: vk::CullModeFlags,
    reverse_z: bool,
) -> Result<vk::Pipeline> {
    let entry = CString::new("main")?;
    let vs_mod = device.create_shader_module(vs_spv)?;
    let fs_mod = fs_spv.map(|b| device.create_shader_module(b)).transpose()?;

    let mut stages = vec![
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vs_mod)
            .name(&entry),
    ];
    if let Some(fm) = fs_mod {
        stages.push(
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(fm)
                .name(&entry),
        );
    }

    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport_state = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(cull)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let msaa = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(depth_format != vk::Format::UNDEFINED)
        .depth_write_enable(depth_format != vk::Format::UNDEFINED)
        .depth_compare_op(if reverse_z {
            vk::CompareOp::GREATER_OR_EQUAL
        } else {
            vk::CompareOp::LESS_OR_EQUAL
        });

    let blend_attachments: Vec<vk::PipelineColorBlendAttachmentState> = color_formats
        .iter()
        .map(|_| {
            vk::PipelineColorBlendAttachmentState::default()
                .color_write_mask(vk::ColorComponentFlags::RGBA)
                .blend_enable(false)
        })
        .collect();
    let color_blend =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
    let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic_state = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);

    let mut rendering_info = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(color_formats)
        .depth_attachment_format(depth_format);

    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&input_assembly)
        .viewport_state(&viewport_state)
        .rasterization_state(&raster)
        .multisample_state(&msaa)
        .depth_stencil_state(&depth_stencil)
        .color_blend_state(&color_blend)
        .dynamic_state(&dynamic_state)
        .layout(layout)
        .push_next(&mut rendering_info);

    let pipe = unsafe {
        device
            .device
            .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
    }
    .map_err(|(_, e)| anyhow::anyhow!("create_graphics_pipelines failed: {e}"))?[0];

    unsafe {
        device.device.destroy_shader_module(vs_mod, None);
        if let Some(fm) = fs_mod {
            device.device.destroy_shader_module(fm, None);
        }
    }
    Ok(pipe)
}

#[allow(clippy::too_many_arguments)]
fn create_mesh_graphics_pipeline(
    device: &VulkanDevice,
    layout: vk::PipelineLayout,
    ms_spv: &[u8],
    fs_spv: Option<&[u8]>,
    color_formats: &[vk::Format],
    depth_format: vk::Format,
    cull: vk::CullModeFlags,
    reverse_z: bool,
) -> Result<vk::Pipeline> {
    let entry = CString::new("main")?;
    let ms_mod = device.create_shader_module(ms_spv)?;
    let fs_mod = fs_spv.map(|b| device.create_shader_module(b)).transpose()?;

    let mut stages = vec![
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::MESH_EXT)
            .module(ms_mod)
            .name(&entry),
    ];
    if let Some(fm) = fs_mod {
        stages.push(
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(fm)
                .name(&entry),
        );
    }

    let viewport_state = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(cull)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let msaa = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(depth_format != vk::Format::UNDEFINED)
        .depth_write_enable(depth_format != vk::Format::UNDEFINED)
        .depth_compare_op(if reverse_z {
            vk::CompareOp::GREATER_OR_EQUAL
        } else {
            vk::CompareOp::LESS_OR_EQUAL
        });

    let blend_attachments: Vec<vk::PipelineColorBlendAttachmentState> = color_formats
        .iter()
        .map(|_| {
            vk::PipelineColorBlendAttachmentState::default()
                .color_write_mask(vk::ColorComponentFlags::RGBA)
                .blend_enable(false)
        })
        .collect();
    let color_blend =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
    let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic_state = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);

    let mut rendering_info = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(color_formats)
        .depth_attachment_format(depth_format);

    // Per Vulkan spec VUID-VkGraphicsPipelineCreateInfo-pStages-02095:
    // Mesh shader pipelines omit vertex_input_state and input_assembly_state!
    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .viewport_state(&viewport_state)
        .rasterization_state(&raster)
        .multisample_state(&msaa)
        .depth_stencil_state(&depth_stencil)
        .color_blend_state(&color_blend)
        .dynamic_state(&dynamic_state)
        .layout(layout)
        .push_next(&mut rendering_info);

    let pipe = unsafe {
        device
            .device
            .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
    }
    .map_err(|(_, e)| anyhow::anyhow!("create_mesh_graphics_pipeline failed: {e}"))?[0];

    unsafe {
        device.device.destroy_shader_module(ms_mod, None);
        if let Some(fm) = fs_mod {
            device.device.destroy_shader_module(fm, None);
        }
    }
    Ok(pipe)
}

fn create_compute_pipeline(
    device: &VulkanDevice,
    layout: vk::PipelineLayout,
    cs_spv: &[u8],
) -> Result<vk::Pipeline> {
    let entry = CString::new("main")?;
    let cs_mod = device.create_shader_module(cs_spv)?;
    let stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::COMPUTE)
        .module(cs_mod)
        .name(&entry);
    let info = vk::ComputePipelineCreateInfo::default()
        .stage(stage)
        .layout(layout);
    let pipe = unsafe {
        device
            .device
            .create_compute_pipelines(vk::PipelineCache::null(), &[info], None)
    }
    .map_err(|(_, e)| anyhow::anyhow!("create_compute_pipelines failed: {e}"))?[0];
    unsafe { device.device.destroy_shader_module(cs_mod, None) };
    Ok(pipe)
}
