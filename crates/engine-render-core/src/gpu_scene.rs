//! GPU Scene Cache, Vulkan 1.3 Dynamic Rendering Pipeline Cache, and Frame Render Targets.

use crate::blackboard::RenderImageResource;
use crate::shaders;
use crate::snapshot::{
    GpuCamera, GpuDrawInstance, GpuFeedbackPacket, GpuLight, GpuMaterial, GpuVertex,
    GpuVisFrameDesc, GpuVsmFrame, RenderSnapshot, encode_material_gpu,
};
use crate::virtual_texture::{
    VT_FLAG_NORMAL_MAP, VT_FLAG_SRGB, VT_FLAG_SURFACE_PALETTE, VirtualTextureSystem,
};
use anyhow::Result;
use ash::vk;
use engine_assets::{AssetRegistry, GpuClusterAsset, MaterialAsset, MeshAsset, bake_mesh_dag_bvh};
use engine_core::{AssetHandle, AssetId, EntityTags};
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, GpuImage, MAX_FRAMES_IN_FLIGHT, VulkanDevice,
};
use gpu_allocator::MemoryLocation;
use std::collections::HashMap;
use std::ffi::CString;
use std::sync::Arc;

/// GPU-resident Unified Tri+Voxel Cluster DAG + 8-Way Spatial BVH + `TSGGX` Bricks + Bone Influences!
pub struct GpuClusterMeshBuffers {
    pub bvh_buf: GpuBuffer,
    pub groups_buf: GpuBuffer,
    pub meshlets_buf: GpuBuffer,
    pub m_verts_buf: GpuBuffer,
    pub m_tris_buf: GpuBuffer,
    pub bricks_buf: Option<GpuBuffer>,
    pub cells_buf: Option<GpuBuffer>,
    pub bone_inf_buf: Option<GpuBuffer>,
    /// 96-byte GPU POD `GpuClusterAsset` header addressed via `GpuDrawInstance.cluster_asset_bda`!
    pub asset_desc_buf: GpuBuffer,
    pub has_voxel_bricks: bool,
}

pub struct GpuMeshBuffers {
    pub vertex_buf: GpuBuffer,
    pub index_buf: GpuBuffer,
    pub index_count: u32,
    pub cluster: Option<GpuClusterMeshBuffers>,
}

pub struct RenderPipelines {
    device: Arc<VulkanDevice>,
    pub cull_frustum: vk::Pipeline,
    pub hiz_build: vk::Pipeline,
    /// Decoupled UE 5.7 Geometry-Only VisBuffer64 + Depth Pipelines (ZERO GBuffer attachments!)
    pub geometry_vis: vk::Pipeline,
    pub geometry_outline_hull: vk::Pipeline,
    pub shadow_depth: vk::Pipeline,
    /// Nanite-Grade Cluster DAG + 8-Way Spatial BVH + `VK_EXT_mesh_shader` + Hybrid HW/SW `4×4×4` Voxel Bricks!
    pub cluster_instances: vk::Pipeline,
    pub cluster_bvh: vk::Pipeline,
    pub cluster_occlusion: vk::Pipeline,
    pub cluster_mesh: vk::Pipeline,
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
    pub material_resolve: vk::Pipeline,
    pub vsm_mark: vk::Pipeline,
    pub vsm_allocate: vk::Pipeline,
    pub vsm_populate: vk::Pipeline,
    pub shadow_mask: vk::Pipeline,
    pub lighting_direct: vk::Pipeline,
    pub denoise_atrous: vk::Pipeline,
    pub sky_effects: vk::Pipeline,
    pub post_taa_aces: vk::Pipeline,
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
        let geometry_outline_hull = create_graphics_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::GEOMETRY_VIS_VERT,
            Some(shaders::GEOMETRY_VIS_FRAG),
            &[],
            vk::Format::D32_SFLOAT,
            vk::CullModeFlags::FRONT,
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
        let cull_frustum =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::CULL_FRUSTUM_COMP)?;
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
        let material_resolve = create_compute_pipeline(
            &device,
            bindless.pipeline_layout,
            shaders::MATERIAL_RESOLVE_COMP,
        )?;
        let vsm_mark =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::VSM_MARK_COMP)?;
        let vsm_allocate =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::VSM_ALLOCATE_COMP)?;
        let vsm_populate =
            create_compute_pipeline(&device, bindless.pipeline_layout, shaders::VSM_POPULATE_COMP)?;
        let shadow_mask = create_compute_pipeline(&device, bindless.pipeline_layout, shaders::SHADOW_MASK_COMP)?;
        let lighting_direct = create_compute_pipeline(&device, bindless.pipeline_layout, shaders::LIGHTING_DIRECT_COMP)?;
        let denoise_atrous = create_compute_pipeline(&device, bindless.pipeline_layout, shaders::DENOISE_ATROUS_COMP)?;
        let sky_effects = create_compute_pipeline(&device, bindless.pipeline_layout, shaders::SKY_EFFECTS_COMP)?;
        let post_taa_aces = create_compute_pipeline(&device, bindless.pipeline_layout, shaders::POST_TAA_ACES_COMP)?;

        Ok(Self {
            device,
            cull_frustum,
            hiz_build,
            geometry_vis,
            geometry_outline_hull,
            shadow_depth,
            cluster_instances,
            cluster_bvh,
            cluster_occlusion,
            cluster_mesh,
            brick_mesh,
            brick_depth_prefix,
            brick_depth_scatter,
            brick_soft_rast,
            cluster_shadow_mesh,
            brick_shadow_mesh,
            material_bin_count,
            material_bin_reserve,
            material_bin_scatter,
            material_resolve,
            vsm_mark,
            vsm_allocate,
            vsm_populate,
            shadow_mask,
            lighting_direct,
            denoise_atrous,
            sky_effects,
            post_taa_aces,
        })
    }
}

impl Drop for RenderPipelines {
    fn drop(&mut self) {
        let pipes = [
            self.cull_frustum,
            self.hiz_build,
            self.geometry_vis,
            self.geometry_outline_hull,
            self.shadow_depth,
            self.cluster_instances,
            self.cluster_bvh,
            self.cluster_occlusion,
            self.cluster_mesh,
            self.brick_mesh,
            self.brick_depth_prefix,
            self.brick_depth_scatter,
            self.brick_soft_rast,
            self.cluster_shadow_mesh,
            self.brick_shadow_mesh,
            self.material_bin_count,
            self.material_bin_reserve,
            self.material_bin_scatter,
            self.material_resolve,
            self.vsm_mark,
            self.vsm_allocate,
            self.vsm_populate,
            self.shadow_mask,
            self.lighting_direct,
            self.denoise_atrous,
            self.sky_effects,
            self.post_taa_aces,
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
        let mut w = (width.max(1) + 1) / 2;
        let mut h = (height.max(1) + 1) / 2;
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
            w = ((w + 1) / 2).max(1);
            h = ((h + 1) / 2).max(1);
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
pub struct FrameRenderTargets {
    pub width: u32,
    pub height: u32,
    pub visibility: GpuImage,
    pub gbuf_albedo: GpuImage,
    pub gbuf_normal: GpuImage,
    pub gbuf_pos: GpuImage,
    pub depth: GpuImage,
    pub motion: GpuImage,
    pub shadow_map: GpuImage,
    pub shadow_map_far: GpuImage,
    /// 2048×1024 R32F Virtual Shadow Map Physical Page Pool (`16×8 = 128` cached `128×128` tiles).
    pub vsm_pool: GpuImage,
    pub shadow_mask: GpuImage,
    pub raw_direct: GpuImage,
    pub raw_indirect: GpuImage,
    pub resolved_lighting: GpuImage,
    pub hdr_color: GpuImage,
    pub taa_history: [GpuImage; 2],
    pub ldr_output: GpuImage,
    pub readback_rgba8: GpuBuffer,
    /// Canonical UE 5.7 64-bit Visibility Buffer (`uint64_t[W*H]`: high 32b = Reverse-Z depth, low 32b = vis_id).
    /// Written atomically via `InterlockedMax` by BOTH Hardware Mesh/Vertex AND Compute Software Rasterizers!
    pub vis64_buf: GpuBuffer,
    /// Flat BDA Hi-Z pyramid buffer (`mips[0..N]` + camera footer) for Two-Pass Hi-Z Occlusion Culling.
    pub hiz_pyramid_buf: GpuBuffer,
    pub hiz_layout: HiZLayout,
    // Fixed bindless descriptor slots for every target
    pub slots: TargetBindlessSlots,
}

#[derive(Clone, Copy, Debug)]
pub struct TargetBindlessSlots {
    pub gbuf_albedo_s: u32,
    pub gbuf_albedo_u: u32,
    pub gbuf_normal_s: u32,
    pub gbuf_normal_u: u32,
    pub gbuf_pos_s: u32,
    pub gbuf_pos_u: u32,
    pub depth_s: u32,
    pub motion_s: u32,
    pub motion_u: u32,
    pub shadow_map_s: u32,
    pub shadow_map_far_s: u32,
    pub vsm_pool_s: u32,
    pub vsm_pool_u: u32,
    pub shadow_mask_s: u32,
    pub shadow_mask_u: u32,
    pub raw_direct_s: u32,
    pub raw_direct_u: u32,
    pub raw_indirect_s: u32,
    pub raw_indirect_u: u32,
    pub resolved_s: u32,
    pub resolved_u: u32,
    pub hdr_s: u32,
    pub hdr_u: u32,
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
        let w = width.max(16);
        let h = height.max(16);
        let color_s_u = vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::STORAGE;
        let compute_s_u = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE;

        let visibility = GpuImage::new_2d(
            Arc::clone(&device),
            "Visibility_RG32UI",
            w,
            h,
            vk::Format::R32G32_UINT,
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let gbuf_albedo = GpuImage::new_2d(
            Arc::clone(&device),
            "GBuf_Albedo",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            color_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let gbuf_normal = GpuImage::new_2d(
            Arc::clone(&device),
            "GBuf_Normal",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            color_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let gbuf_pos = GpuImage::new_2d(
            Arc::clone(&device),
            "GBuf_WorldPos",
            w,
            h,
            vk::Format::R32G32B32A32_SFLOAT,
            color_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let depth = GpuImage::new_2d(
            Arc::clone(&device),
            "Depth_ReverseZ",
            w,
            h,
            vk::Format::D32_SFLOAT,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::DEPTH,
            1,
        )?;
        let motion = GpuImage::new_2d(
            Arc::clone(&device),
            "MotionVectors",
            w,
            h,
            vk::Format::R16G16_SFLOAT,
            color_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let shadow_map = GpuImage::new_2d(
            Arc::clone(&device),
            "ShadowMap_Near_2048",
            2048,
            2048,
            vk::Format::D32_SFLOAT,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::DEPTH,
            1,
        )?;
        let shadow_map_far = GpuImage::new_2d(
            Arc::clone(&device),
            "ShadowMap_Far_2048",
            2048,
            2048,
            vk::Format::D32_SFLOAT,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::DEPTH,
            1,
        )?;
        let vsm_pool = GpuImage::new_2d(
            Arc::clone(&device),
            "VsmPhysicalPool_2048x2048",
            2048,
            2048,
            vk::Format::R32_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let hiz_layout = HiZLayout::for_extent(w, h);
        let vis64_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VisBuffer64",
            (w as u64) * (h as u64) * 8,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let hiz_pyramid_buf = GpuBuffer::new(
            Arc::clone(&device),
            "HiZPyramidBuf",
            (hiz_layout.total_floats as u64) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let shadow_mask = GpuImage::new_2d(
            Arc::clone(&device),
            "ShadowMaskSlot",
            w,
            h,
            vk::Format::R16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let raw_direct = GpuImage::new_2d(
            Arc::clone(&device),
            "RawDirect",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let raw_indirect = GpuImage::new_2d(
            Arc::clone(&device),
            "RawIndirect",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let resolved_lighting = GpuImage::new_2d(
            Arc::clone(&device),
            "ResolvedLighting",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        let hdr_color = GpuImage::new_2d(
            Arc::clone(&device),
            "HdrColor",
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            compute_s_u,
            vk::ImageAspectFlags::COLOR,
            1,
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
        let ldr_output = GpuImage::new_2d(
            Arc::clone(&device),
            "LdrOutput_RGBA8",
            w,
            h,
            vk::Format::R8G8B8A8_UNORM,
            compute_s_u | vk::ImageUsageFlags::TRANSFER_SRC,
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
            gbuf_pos_s: bindless.register_sampled_image(gbuf_pos.view, ro),
            gbuf_pos_u: bindless.register_storage_image(gbuf_pos.view),
            depth_s: bindless
                .register_sampled_image(depth.view, vk::ImageLayout::DEPTH_READ_ONLY_OPTIMAL),
            motion_s: bindless.register_sampled_image(motion.view, ro),
            motion_u: bindless.register_storage_image(motion.view),
            shadow_map_s: bindless
                .register_sampled_image(shadow_map.view, vk::ImageLayout::DEPTH_READ_ONLY_OPTIMAL),
            shadow_map_far_s: bindless.register_sampled_image(
                shadow_map_far.view,
                vk::ImageLayout::DEPTH_READ_ONLY_OPTIMAL,
            ),
            vsm_pool_s: bindless.register_sampled_image(vsm_pool.view, ro),
            vsm_pool_u: bindless.register_storage_image(vsm_pool.view),
            shadow_mask_s: bindless.register_sampled_image(shadow_mask.view, ro),
            shadow_mask_u: bindless.register_storage_image(shadow_mask.view),
            raw_direct_s: bindless.register_sampled_image(raw_direct.view, ro),
            raw_direct_u: bindless.register_storage_image(raw_direct.view),
            raw_indirect_s: bindless.register_sampled_image(raw_indirect.view, ro),
            raw_indirect_u: bindless.register_storage_image(raw_indirect.view),
            resolved_s: bindless.register_sampled_image(resolved_lighting.view, ro),
            resolved_u: bindless.register_storage_image(resolved_lighting.view),
            hdr_s: bindless.register_sampled_image(hdr_color.view, ro),
            hdr_u: bindless.register_storage_image(hdr_color.view),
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

        // Transition initial TAA histories & VSM physical pool cleanly, and zero-init Hi-Z pyramid footer!
        device.immediate_submit(|cmd| {
            let barriers = [taa0.handle, taa1.handle, vsm_pool.handle].map(|img| {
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
            visibility,
            gbuf_albedo,
            gbuf_normal,
            gbuf_pos,
            depth,
            motion,
            shadow_map,
            shadow_map_far,
            vsm_pool,
            shadow_mask,
            raw_direct,
            raw_indirect,
            resolved_lighting,
            hdr_color,
            taa_history: [taa0, taa1],
            ldr_output,
            readback_rgba8,
            vis64_buf,
            hiz_pyramid_buf,
            hiz_layout,
            slots,
        })
    }

    pub fn as_rdg_resource(img: &GpuImage, sampled_slot: u32, storage_slot: u32) -> RenderImageResource {
        RenderImageResource {
            image: img.handle,
            view: img.view,
            format: img.format,
            aspect: img.aspect,
            extent: img.extent,
            sampled_slot,
            storage_slot,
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
    pub instances_buf: GpuBuffer,
    pub lights_buf: GpuBuffer,
    pub materials_buf: GpuBuffer,
    pub skins_buf: GpuBuffer,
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
    /// 128-byte (`uint[32]`) GPU->CPU feedback & telemetry buffer (GpuOnly VRAM for full-speed L2 atomics!)
    pub feedback_buf: GpuBuffer,
    /// Host-visible 128-byte DMA readback mirror copied once per frame & read on retired slot `N - 2`.
    pub feedback_readback_buf: GpuBuffer,
    /// GPU Cluster DAG + 8-Way Indirect BVH Traversal & `VK_EXT_mesh_shader` work queues
    pub bvh_nodes_a_buf: GpuBuffer,
    pub bvh_nodes_b_buf: GpuBuffer,
    pub cluster_candidates_buf: GpuBuffer,
    pub cluster_deferred_buf: GpuBuffer,
    pub cluster_vis_pass1_buf: GpuBuffer,
    pub cluster_vis_pass2_buf: GpuBuffer,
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
    /// Far Shadow Cascade `4×4×4` Voxel Brick work queue (`brick_shadow_mesh.slang`)
    pub shadow_far_bricks_buf: GpuBuffer,
    /// Official UE Per-Pixel Material Shading Binning (`uint[MAX_SHADED_PIXELS]` + `GpuShadingBinMeta[6]` + `VkDispatchIndirectCommand[6]`)
    pub mat_pixel_list_buf: GpuBuffer,
    pub mat_bin_meta_buf: GpuBuffer,
    pub mat_args_buf: GpuBuffer,
    /// 160-byte per-frame Visibility + Per-Pixel Shading Bin + VirtualTexture BDA descriptor table (`GpuVisFrameDesc`)
    pub vis_frame_buf: GpuBuffer,
    /// 512-byte (`uint[128]`) unified GPU indirect dispatch/mesh-task args + telemetry (GpuOnly VRAM!)
    pub cluster_args_buf: GpuBuffer,
    /// Host-visible 512-byte DMA readback mirror copied once per frame & read on retired slot `N - 2`.
    pub cluster_args_readback_buf: GpuBuffer,
}

#[derive(Clone, Copy, Debug)]
pub struct DrawBatch {
    pub batch_idx: u32,
    pub index_buffer: vk::Buffer,
    pub index_count: u32,
    pub base_instance: u32,
    pub instance_count: u32,
    pub outline_hull: bool,
    /// True when the instance's main body already rendered via Nanite `cluster_mesh` and ONLY the outline hull needs drawing!
    pub outline_only: bool,
    pub cast_shadow: bool,
    pub far_shadow_caster: bool,
}

/// Central Render Thread GPU Cache holding uploaded meshes, decoupled `VirtualTextureSystem`,
/// pipelines, render targets, and per-frame prepared `DrawBatch`es.
pub struct GpuSceneCache {
    pub device: Arc<VulkanDevice>,
    pub bindless: Arc<BindlessHeap>,
    pub pipelines: RenderPipelines,
    pub targets: FrameRenderTargets,
    pub meshes: HashMap<AssetId, GpuMeshBuffers>,
    /// Decoupled Virtual Texture & Physical Cache Subsystem (opaque `VirtualTextureId` -> `GpuVtDescriptor[]`)!
    pub vt: VirtualTextureSystem,
    pub frame_bufs: [DynamicFrameBuffers; MAX_FRAMES_IN_FLIGHT],
    /// Persistent cross-frame VSM physical page cache tags (`int4[128]`), virtual->physical mapping (`uint[320]`),
    /// dirty page worklist (`uint2[128]`), and dispatch indirect args (`uint[4]`).
    pub vsm_tags_buf: GpuBuffer,
    pub vsm_mapping_buf: GpuBuffer,
    pub vsm_dirty_buf: GpuBuffer,
    pub vsm_args_buf: GpuBuffer,
    /// Latest zero-stall GPU->CPU feedback packet retired from frame `N - 2`.
    pub last_gpu_feedback: GpuFeedbackPacket,
    /// Latest zero-stall GPU->CPU Cluster DAG + BVH8 + Depth-Bucket Brick + Per-Pixel Bin counters retired from frame `N - 2`.
    pub last_cluster_args: [u32; 128],
    pub dag_assets_baked: u32,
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
    pub const MAX_BATCHES: usize = 4_096;
    pub const MAX_LIGHTS: usize = 512;
    pub const MAX_MATERIALS: usize = 1_024;
    pub const MAX_SKIN_MATRICES: usize = 262_144;
    pub const MAX_BVH_QUEUE: usize = 262_144;
    pub const MAX_CLUSTERS: usize = 262_144;
    pub const MAX_BRICK_JOBS: usize = 131_072;
    pub const MAX_SOFT_BRICKS: usize = 524_288;
    pub const MAX_SHADOW_CLUSTERS: usize = 262_144;
    pub const MAX_SHADED_PIXELS: usize = 4_194_304; // Supports up to 2560×1600 / 4K compacted per-pixel bins!

    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: Arc<BindlessHeap>,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let pipelines = RenderPipelines::new(Arc::clone(&device), &bindless)?;
        let targets = FrameRenderTargets::new(Arc::clone(&device), &bindless, width, height)?;
        let vt = VirtualTextureSystem::new(Arc::clone(&device), Arc::clone(&bindless))?;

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
                instances_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("InstBuf_{slot}"),
                    (Self::MAX_INSTANCES * std::mem::size_of::<GpuDrawInstance>()) as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?,
                lights_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("LightBuf_{slot}"),
                    (Self::MAX_LIGHTS * std::mem::size_of::<GpuLight>()) as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?,
                materials_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("MatBuf_{slot}"),
                    (Self::MAX_MATERIALS * std::mem::size_of::<GpuMaterial>()) as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?,
                skins_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("SkinBuf_{slot}"),
                    (Self::MAX_SKIN_MATRICES * std::mem::size_of::<[[f32; 4]; 4]>()) as u64,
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
                    std::mem::size_of::<GpuVsmFrame>() as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?,
                vsm_wanted_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("VsmWanted_{slot}"),
                    40,
                    vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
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
                    (Self::MAX_BVH_QUEUE * 8) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                bvh_nodes_b_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("BvhNodesB_{slot}"),
                    (Self::MAX_BVH_QUEUE * 8) as u64,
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
                    (Self::MAX_CLUSTERS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                cluster_vis_pass2_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusterVisP2_{slot}"),
                    (Self::MAX_CLUSTERS * 16) as u64,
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
                    (Self::MAX_SHADOW_CLUSTERS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                shadow_far_clusters_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ShadowFarClusters_{slot}"),
                    (Self::MAX_SHADOW_CLUSTERS * 16) as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                    MemoryLocation::GpuOnly,
                )?,
                shadow_far_bricks_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ShadowFarBricks_{slot}"),
                    (Self::MAX_BRICK_JOBS * 16) as u64,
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
                cluster_args_buf: GpuBuffer::new(
                    Arc::clone(&device),
                    &format!("ClusterArgs_{slot}"),
                    512,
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
                        512,
                        vk::BufferUsageFlags::TRANSFER_DST,
                        MemoryLocation::GpuToCpu,
                    )?;
                    b.write_mapped(0, &[0u8; 512])?;
                    b
                },
            })
        };

        let frame_bufs = [make_frame_bufs(0)?, make_frame_bufs(1)?];

        let vsm_tags_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VsmPersistentTags256",
            256 * 16,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let vsm_mapping_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VsmMapping320",
            320 * 4,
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
        device.immediate_submit(|cmd| unsafe {
            device
                .device
                .cmd_fill_buffer(cmd, vsm_tags_buf.handle, 0, vk::WHOLE_SIZE, 0);
            device
                .device
                .cmd_fill_buffer(cmd, vsm_mapping_buf.handle, 0, vk::WHOLE_SIZE, 0);
        })?;

        Ok(Self {
            device,
            bindless,
            pipelines,
            targets,
            meshes: HashMap::new(),
            vt,
            frame_bufs,
            vsm_tags_buf,
            vsm_mapping_buf,
            vsm_dirty_buf,
            vsm_args_buf,
            last_gpu_feedback: GpuFeedbackPacket::default(),
            last_cluster_args: [0u32; 128],
            dag_assets_baked: 0,
            active_dag_instance_count: 0,
            draw_batches: Vec::new(),
            active_instance_count: 0,
            active_skeletal_foliage_count: 0,
            active_voxel_foliage_count: 0,
            active_light_count: 0,
            total_triangles_drawn: 0,
        })
    }

    pub fn ensure_mesh_uploaded(
        &mut self,
        id: AssetId,
        assets: &AssetRegistry,
    ) -> Result<Option<(u64, u64, vk::Buffer, u32, u64)>> {
        if let Some(m) = self.meshes.get(&id) {
            let ca_bda = m
                .cluster
                .as_ref()
                .map(|c| c.asset_desc_buf.device_address)
                .unwrap_or(0);
            return Ok(Some((
                m.vertex_buf.device_address,
                m.index_buf.device_address,
                m.index_buf.handle,
                m.index_count,
                ca_bda,
            )));
        }
        let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
            return Ok(None);
        };
        if mesh.positions.is_empty() || mesh.indices.is_empty() {
            return Ok(None);
        }

        let mut verts = Vec::with_capacity(mesh.positions.len());
        let has_skin = mesh.joints.len() == mesh.positions.len()
            && mesh.weights.len() == mesh.positions.len();
        for i in 0..mesh.positions.len() {
            let n = mesh.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
            let uv = mesh.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
            let (j, w) = if has_skin {
                let jj = mesh.joints[i];
                ([jj[0] as u32, jj[1] as u32, jj[2] as u32, jj[3] as u32], mesh.weights[i])
            } else {
                ([0; 4], [0.0; 4])
            };
            verts.push(GpuVertex {
                pos: mesh.positions[i],
                _p0: 0.0,
                normal: n,
                _p1: 0.0,
                uv,
                _p2: [0.0; 2],
                joints: j,
                weights: w,
            });
        }

        let v_bytes = bytemuck::cast_slice(&verts);
        let i_bytes = bytemuck::cast_slice(&mesh.indices);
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

        // Upload vertex + index buffers on the Dedicated Async Transfer Queue (zero graphics-queue stall!)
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
            }
        })?;

        let v_bda = vertex_buf.device_address;
        let i_bda = index_buf.device_address;
        let i_handle = index_buf.handle;
        let count = mesh.indices.len() as u32;

        // Automatically bake Multi-Level Boundary-Locked QEM Cluster DAG + 8-Way Spatial BVH
        // (+ UE 5.7 Sparse `4×4×4` Voxel Bricks for skeletal foliage!) whenever `VK_EXT_mesh_shader` is active!
        let ln = mesh.name.to_ascii_lowercase();
        let dag_eligible = self.device.supports_mesh_shader
            && mesh.indices.len() >= 144
            && !ln.starts_with("terr_")
            && !ln.contains("terrain")
            && !ln.contains("water")
            && !ln.contains("voxel_")
            && !ln.contains("proxy_")
            && !ln.contains("river")
            && !ln.contains("fjord")
            && !ln.contains("lake");
        let is_foliage = !ln.contains("stump")
            && (ln.contains("spruce")
                || ln.contains("pine")
                || ln.contains("fir")
                || ln.contains("conifer")
                || ln.contains("canopy")
                || ln.contains("fern")
                || ln.contains("banyan")
                || ln.contains("foliage")
                || ln.contains("bush")
                || ln.contains("leaf"));

        let cluster = if dag_eligible {
            if let Some(baked) = bake_mesh_dag_bvh(&mesh, is_foliage, Some((id.0 as u32) & 127)) {
                let mut stages: Vec<GpuBuffer> = Vec::with_capacity(8);
                let mut pending_copies: Vec<(vk::Buffer, vk::Buffer, u64)> = Vec::with_capacity(8);
                let mut prep_gpu_buf = |label: &str, bytes: &[u8]| -> Result<GpuBuffer> {
                    let sz = bytes.len().max(16) as u64;
                    let mut stg = GpuBuffer::new(
                        Arc::clone(&self.device),
                        "StageDag",
                        sz,
                        vk::BufferUsageFlags::TRANSFER_SRC,
                        MemoryLocation::CpuToGpu,
                    )?;
                    if !bytes.is_empty() {
                        stg.write_mapped(0, bytes)?;
                    }
                    let dst = GpuBuffer::new(
                        Arc::clone(&self.device),
                        label,
                        sz,
                        vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
                        MemoryLocation::GpuOnly,
                    )?;
                    pending_copies.push((stg.handle, dst.handle, sz));
                    stages.push(stg);
                    Ok(dst)
                };

                let bvh_buf = prep_gpu_buf(
                    &format!("DagBvh_{}", mesh.name),
                    bytemuck::cast_slice(&baked.bvh_nodes),
                )?;
                let groups_buf = prep_gpu_buf(
                    &format!("DagGrp_{}", mesh.name),
                    bytemuck::cast_slice(&baked.groups),
                )?;
                let meshlets_buf = prep_gpu_buf(
                    &format!("DagMsh_{}", mesh.name),
                    bytemuck::cast_slice(&baked.meshlets),
                )?;
                let m_verts_buf = prep_gpu_buf(
                    &format!("DagMV_{}", mesh.name),
                    bytemuck::cast_slice(&baked.meshlet_vertices),
                )?;
                let m_tris_buf = prep_gpu_buf(
                    &format!("DagMT_{}", mesh.name),
                    bytemuck::cast_slice(&baked.meshlet_triangles),
                )?;
                let (bricks_buf, cells_buf) =
                    if !baked.voxel_bricks.is_empty() && !baked.voxel_cells.is_empty() {
                        (
                            Some(prep_gpu_buf(
                                &format!("DagBrk_{}", mesh.name),
                                bytemuck::cast_slice(&baked.voxel_bricks),
                            )?),
                            Some(prep_gpu_buf(
                                &format!("DagCel_{}", mesh.name),
                                bytemuck::cast_slice(&baked.voxel_cells),
                            )?),
                        )
                    } else {
                        (None, None)
                    };

                let bone_inf_buf = if !baked.cluster_bone_influences.is_empty() {
                    Some(prep_gpu_buf(
                        &format!("DagBoneInf_{}", mesh.name),
                        bytemuck::cast_slice(&baked.cluster_bone_influences),
                    )?)
                } else {
                    None
                };

                let desc = GpuClusterAsset {
                    vertices_bda: v_bda,
                    bvh_bda: bvh_buf.device_address,
                    groups_bda: groups_buf.device_address,
                    meshlets_bda: meshlets_buf.device_address,
                    meshlet_verts_bda: m_verts_buf.device_address,
                    meshlet_tris_bda: m_tris_buf.device_address,
                    bricks_bda: bricks_buf.as_ref().map(|b| b.device_address).unwrap_or(0),
                    cells_bda: cells_buf.as_ref().map(|b| b.device_address).unwrap_or(0),
                    bone_influences_bda: bone_inf_buf.as_ref().map(|b| b.device_address).unwrap_or(0),
                    bvh_node_count: baked.bvh_nodes.len() as u32,
                    group_count: baked.groups.len() as u32,
                    meshlet_count: baked.meshlets.len() as u32,
                    bvh_depth: baked.bvh_depth,
                    voxel_cluster_count: baked.voxel_cluster_count,
                    _pad0: 0,
                };
                let asset_desc_buf = prep_gpu_buf(
                    &format!("DagDesc_{}", mesh.name),
                    bytemuck::bytes_of(&desc),
                )?;
                // Submit ALL DAG buffer copies in ONE Dedicated Async Transfer Queue DMA batch!
                self.device.immediate_transfer_submit(|cmd| unsafe {
                    for &(src, dst, sz) in &pending_copies {
                        self.device.device.cmd_copy_buffer(
                            cmd,
                            src,
                            dst,
                            &[vk::BufferCopy {
                                src_offset: 0,
                                dst_offset: 0,
                                size: sz,
                            }],
                        );
                    }
                })?;
                drop(stages);
                self.dag_assets_baked += 1;
                Some(GpuClusterMeshBuffers {
                    bvh_buf,
                    groups_buf,
                    meshlets_buf,
                    m_verts_buf,
                    m_tris_buf,
                    bricks_buf,
                    cells_buf,
                    bone_inf_buf,
                    asset_desc_buf,
                    has_voxel_bricks: baked.has_voxel_bricks,
                })
            } else {
                None
            }
        } else {
            None
        };

        let ca_bda = cluster
            .as_ref()
            .map(|c| c.asset_desc_buf.device_address)
            .unwrap_or(0);
        self.meshes.insert(
            id,
            GpuMeshBuffers {
                vertex_buf,
                index_buf,
                index_count: count,
                cluster,
            },
        );
        Ok(Some((v_bda, i_bda, i_handle, count, ca_bda)))
    }

    /// Upload current frame's `RenderSnapshot` (camera, materials, lights, instances, skin matrices,
    /// and the 144-byte `GpuVisFrameDesc` BDA table) into the double-buffered BDA tables,
    /// resolving textures exclusively through the decoupled `VirtualTextureSystem`.
    pub fn prepare_frame(
        &mut self,
        frame_slot: usize,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        taa_blend: f32,
        denoise_mode: u32,
    ) -> Result<()> {
        let slot = frame_slot % MAX_FRAMES_IN_FLIGHT;

        // 0. Zero-stall readback of GPU->CPU feedback & Cluster DAG / Material Bin counters from retired frame `N - 2`!
        //    (Active atomic buffers live in pure `GpuOnly` GDDR7 VRAM and are cleared via `vkCmdFillBuffer`!)
        if snapshot.frame_index >= MAX_FRAMES_IN_FLIGHT as u64 {
            if let Ok(bytes) = self.frame_bufs[slot].feedback_readback_buf.read_mapped()
                && bytes.len() >= std::mem::size_of::<GpuFeedbackPacket>()
            {
                self.last_gpu_feedback = *bytemuck::from_bytes::<GpuFeedbackPacket>(
                    &bytes[..std::mem::size_of::<GpuFeedbackPacket>()],
                );
            }
            if let Ok(cbytes) = self.frame_bufs[slot].cluster_args_readback_buf.read_mapped()
                && cbytes.len() >= 512
            {
                self.last_cluster_args = *bytemuck::from_bytes::<[u32; 128]>(&cbytes[..512]);
            }
        }

        // 1. Collect & upload materials — storing ONLY opaque `VirtualTextureId` handles resolved via `self.vt`!
        let mut mat_map: HashMap<AssetId, u32> = HashMap::new();
        let mut gpu_mats = Vec::new();
        // Default fallback material at index 0
        gpu_mats.push(encode_material_gpu(
            &MaterialAsset::default(),
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
        ));

        for item in &snapshot.items {
            if item.material.is_valid() && !mat_map.contains_key(&item.material.id) {
                if let Some(m) = assets.get(item.material) {
                    let albedo_vt = match m.albedo_tex {
                        Some(th) => self.vt.resolve_or_upload(th.id, assets, VT_FLAG_SRGB)?,
                        None => u32::MAX,
                    };
                    let palette_vt = match m.surface_palette_tex {
                        Some(th) => self.vt.resolve_or_upload(th.id, assets, VT_FLAG_SURFACE_PALETTE)?,
                        None => u32::MAX,
                    };
                    let normal_vt = match m.normal_tex {
                        Some(th) => self.vt.resolve_or_upload(th.id, assets, VT_FLAG_NORMAL_MAP)?,
                        None => u32::MAX,
                    };
                    let orm_vt = match m.orm_tex {
                        Some(th) => self.vt.resolve_or_upload(th.id, assets, 0)?,
                        None => u32::MAX,
                    };
                    let detail_a_vt = match m.detail_tex_a {
                        Some(th) => self.vt.resolve_or_upload(th.id, assets, VT_FLAG_SRGB)?,
                        None => u32::MAX,
                    };
                    let detail_b_vt = match m.detail_tex_b {
                        Some(th) => self.vt.resolve_or_upload(th.id, assets, VT_FLAG_SRGB)?,
                        None => u32::MAX,
                    };
                    let detail_c_vt = match m.detail_tex_c {
                        Some(th) => self.vt.resolve_or_upload(th.id, assets, VT_FLAG_SRGB)?,
                        None => u32::MAX,
                    };
                    let idx = gpu_mats.len() as u32;
                    if (idx as usize) < Self::MAX_MATERIALS {
                        gpu_mats.push(encode_material_gpu(
                            &m,
                            albedo_vt,
                            palette_vt,
                            normal_vt,
                            orm_vt,
                            detail_a_vt,
                            detail_b_vt,
                            detail_c_vt,
                        ));
                        mat_map.insert(item.material.id, idx);
                    }
                }
            }
        }

        // 2. Ensure all referenced meshes are uploaded & route DAG meshes to `VK_EXT_mesh_shader`,
        //    coalescing remaining traditional/terrain/outline-hull meshes into GPU indirect batches!
        let mut gpu_instances = Vec::with_capacity(snapshot.items.len());
        self.draw_batches.clear();
        let mut skeletal_foliage_cnt = 0u32;
        let mut voxel_foliage_cnt = 0u32;
        let mut dag_inst_cnt = 0u32;
        let mut tri_sum = 0u64;
        // (mesh_id, index_buf, index_count, outline_hull, outline_only, cast_shadow, far_shadow_caster)
        let mut cur_mesh: Option<(AssetId, vk::Buffer, u32, bool, bool, bool, bool)> = None;
        let mut trad_slot_cursor = 0u32;
        let mut batch_start = 0u32;

        for item in &snapshot.items {
            if gpu_instances.len() >= Self::MAX_INSTANCES {
                break;
            }
            let Some((v_bda, i_bda, i_buf, i_count, mesh_cluster_bda)) =
                self.ensure_mesh_uploaded(item.mesh.id, assets)?
            else {
                continue;
            };
            let mat_idx = mat_map.get(&item.material.id).copied().unwrap_or(0);
            let mut flags = 0u32;
            if item.tags.contains(EntityTags::VOXEL_FOLIAGE) {
                flags |= 1;
                voxel_foliage_cnt += 1;
            } else if item.tags.contains(EntityTags::WIND_ANIMATED) {
                flags |= 1;
                skeletal_foliage_cnt += 1;
            }
            if item.tags.contains(EntityTags::WATER_EFFECT) {
                flags |= 2;
            }
            let wants_outline = item.tags.contains(EntityTags::OUTLINE);
            if wants_outline {
                flags |= 4;
            }
            let is_proxy = item.tags.contains(EntityTags::HLOD_PROXY);
            if is_proxy {
                flags |= 8;
            }
            let cast_shadow = item.tags.contains(EntityTags::CAST_SHADOW);
            if cast_shadow {
                flags |= 16;
            }
            let far_shadow_caster = cast_shadow && (is_proxy || item.bounds_radius >= 3.0);
            if far_shadow_caster {
                flags |= 32;
            }

            let use_dag = mesh_cluster_bda != 0;
            let needs_trad_batch = !use_dag || wants_outline;
            let outline_only = use_dag && wants_outline;
            let batch_cast_shadow = if outline_only { false } else { cast_shadow };
            let batch_far_shadow = if outline_only { false } else { far_shadow_caster };
            if use_dag {
                dag_inst_cnt += 1;
            }

            let (cur_batch_idx, cur_batch_base) = if !needs_trad_batch {
                (0u32, 0u32)
            } else {
                let t_slot = trad_slot_cursor;
                match cur_mesh {
                    Some((prev_id, prev_ib, prev_ic, prev_out, prev_oo, prev_sh, prev_far))
                        if prev_id == item.mesh.id
                            && prev_out == wants_outline
                            && prev_oo == outline_only
                            && prev_sh == batch_cast_shadow
                            && prev_far == batch_far_shadow =>
                    {
                        let _ = (prev_ib, prev_ic);
                    }
                    Some((_, prev_ib, prev_ic, prev_out, prev_oo, prev_sh, prev_far)) => {
                        if self.draw_batches.len() + 1 >= Self::MAX_BATCHES {
                            break;
                        }
                        let b_idx = self.draw_batches.len() as u32;
                        self.draw_batches.push(DrawBatch {
                            batch_idx: b_idx,
                            index_buffer: prev_ib,
                            index_count: prev_ic,
                            base_instance: batch_start,
                            instance_count: t_slot - batch_start,
                            outline_hull: prev_out,
                            outline_only: prev_oo,
                            cast_shadow: prev_sh,
                            far_shadow_caster: prev_far,
                        });
                        batch_start = t_slot;
                        cur_mesh = Some((
                            item.mesh.id,
                            i_buf,
                            i_count,
                            wants_outline,
                            outline_only,
                            batch_cast_shadow,
                            batch_far_shadow,
                        ));
                    }
                    None => {
                        batch_start = t_slot;
                        cur_mesh = Some((
                            item.mesh.id,
                            i_buf,
                            i_count,
                            wants_outline,
                            outline_only,
                            batch_cast_shadow,
                            batch_far_shadow,
                        ));
                    }
                }
                trad_slot_cursor += 1;
                (self.draw_batches.len() as u32, batch_start)
            };
            let inst_cluster_bda = if use_dag { mesh_cluster_bda } else { 0u64 };

            tri_sum += (i_count as u64) / 3;

            let (safe_skin_off, safe_prev_skin_off, safe_skin_cnt) = if item.skin_offset != u32::MAX
                && (item.skin_offset as usize).saturating_add(item.skin_count as usize)
                    <= Self::MAX_SKIN_MATRICES
            {
                let p_off = if item.prev_skin_offset != u32::MAX
                    && (item.prev_skin_offset as usize).saturating_add(item.skin_count as usize)
                        <= Self::MAX_SKIN_MATRICES
                {
                    item.prev_skin_offset
                } else {
                    item.skin_offset
                };
                (item.skin_offset, p_off, item.skin_count)
            } else {
                (u32::MAX, u32::MAX, 0)
            };
            gpu_instances.push(GpuDrawInstance {
                model: item.model.to_cols_array_2d(),
                prev_model: item.prev_model.to_cols_array_2d(),
                tint: item.tint,
                bounds_sphere: [
                    item.bounds_center_rel[0],
                    item.bounds_center_rel[1],
                    item.bounds_center_rel[2],
                    item.bounds_radius,
                ],
                vertex_bda: v_bda,
                cluster_asset_bda: inst_cluster_bda,
                index_bda: i_bda,
                material_idx: mat_idx,
                entity_id_lo: item.entity.index,
                tags_lo: item.tags.0 as u32,
                skin_offset: safe_skin_off,
                skin_count: safe_skin_cnt,
                flags,
                batch_idx: cur_batch_idx,
                batch_base_instance: cur_batch_base,
                prev_skin_offset: safe_prev_skin_off,
                _pad1: 0,
            });
        }
        if let Some((_, prev_ib, prev_ic, prev_out, prev_oo, prev_sh, prev_far)) = cur_mesh
            && trad_slot_cursor > batch_start
            && self.draw_batches.len() < Self::MAX_BATCHES
        {
            let b_idx = self.draw_batches.len() as u32;
            self.draw_batches.push(DrawBatch {
                batch_idx: b_idx,
                index_buffer: prev_ib,
                index_count: prev_ic,
                base_instance: batch_start,
                instance_count: trad_slot_cursor - batch_start,
                outline_hull: prev_out,
                outline_only: prev_oo,
                cast_shadow: prev_sh,
                far_shadow_caster: prev_far,
            });
        }
        self.active_instance_count = gpu_instances.len() as u32;
        self.active_dag_instance_count = dag_inst_cnt;
        self.active_skeletal_foliage_count = skeletal_foliage_cnt;
        self.active_voxel_foliage_count = voxel_foliage_cnt;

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
        let light_count = snapshot.lights.len().min(Self::MAX_LIGHTS) as u32;
        self.active_light_count = light_count;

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
        };

        let gpu_vsm = cam.build_vsm_frame(snapshot.frame_index);
        let vis64_bda = self.targets.vis64_buf.device_address;
        let vt_table_bda = self.vt.table_bda();
        let fb = &mut self.frame_bufs[slot];
        let gpu_vis_frame = GpuVisFrameDesc {
            camera_bda: fb.camera_buf.device_address,
            vis64_bda,
            instances_bda: fb.instances_buf.device_address,
            materials_bda: fb.materials_buf.device_address,
            skin_mats_bda: fb.skins_buf.device_address,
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
            _pad0: 0,
        };
        fb.vis_frame_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_vis_frame))?;
        fb.camera_buf.write_mapped(0, bytemuck::bytes_of(&gpu_cam))?;
        fb.vsm_frame_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_vsm))?;
        if !gpu_instances.is_empty() {
            fb.instances_buf
                .write_mapped(0, bytemuck::cast_slice(&gpu_instances))?;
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
                bytemuck::cast_slice(&snapshot.lights[..light_count as usize]),
            )?;
        }
        fb.materials_buf
            .write_mapped(0, bytemuck::cast_slice(&gpu_mats))?;
        if !snapshot.skin_matrices.is_empty() {
            let n = snapshot.skin_matrices.len().min(Self::MAX_SKIN_MATRICES);
            // Zero-copy upload: glam::Mat4 is #[repr(C)] 16x f32 column-major Pod
            fb.skins_buf
                .write_mapped(0, bytemuck::cast_slice(&snapshot.skin_matrices[..n]))?;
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
        .depth_test_enable(true)
        .depth_write_enable(true)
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
    let dynamic_state =
        vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);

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
        .depth_test_enable(true)
        .depth_write_enable(true)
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
    let dynamic_state =
        vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);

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
