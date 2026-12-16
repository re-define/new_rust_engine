//! Persistent GPU scene state and mesh uploads. Slot buffers, render targets and pipelines have separate owners.

use crate::cluster_args;
use crate::geometry_streaming::GeometryStreamingSystem;
use crate::snapshot::{
    CAMERA_FLAG_RESET_HISTORY, FAR_SHADOW_MIN_RADIUS_M, GpuAssemblyPart, GpuCamera,
    GpuDrawInstance, GpuFeedbackPacket, GpuInstancePatch, GpuMaterial, GpuMeshTableEntry,
    GpuPrevModel, GpuVertex, GpuVisFrameDesc, GpuVsmFrame, INST_FLAG_CAST_SHADOW_FAR,
    INST_FLAG_CAST_SHADOW_NEAR, INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_INDEX_U16, RenderSnapshot,
    encode_material_gpu, mat4_to_rows3, pack_oct_normal_snorm16x2, pack_skin_vertex, pack_unorm8x4,
};
use crate::virtual_texture::VirtualTextureSystem;
use anyhow::Result;
use ash::vk;
use engine_assets::MaterialKey;
use engine_assets::{
    AssetRegistry, MaterialAsset, MeshAsset, NaniteAssemblyAsset, TextureUsage,
    is_dag_eligible_mesh, is_voxel_dag_mesh, load_or_bake_paged_dag_metadata,
};
use engine_core::{AssetHandle, AssetId};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, MAX_FRAMES_IN_FLIGHT, StagingCopyCmd,
    StagingRingBuffer, VulkanDevice,
};
use engine_rhi_vulkan::{MemoryClass, MemoryLocation};
use engine_world::{ClusterGeometryComponent, GeometryMode};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

/// Per-mesh GPU handle record:
/// - Traditional VS/FS meshes (`dag_asset_id == None`) own `vertex_buf`, optional `skin_buf`, and `index_buf`.
/// - Paged Virtual Geometry DAG meshes (`dag_asset_id == Some(id)`) own **ZERO** full-asset vertex/skin/index
///   buffers — all cluster payloads stream on demand through `GeometryStreamingSystem` (64/128 KiB pools)!
pub struct GpuMeshBuffers {
    touched: u64,
    revision: u32,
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

struct MeshDrawInfo {
    mesh_idx: u32,
    index_buffer: vk::Buffer,
    index_type: vk::IndexType,
    index_count: u32,
    dag: Option<u32>,
    bvh_depth: u32,
    revision: u32,
}
impl GpuMeshBuffers {
    fn draw_info(&self) -> MeshDrawInfo {
        MeshDrawInfo {
            mesh_idx: self.mesh_idx,
            index_buffer: self
                .index_buf
                .as_ref()
                .map_or(vk::Buffer::null(), |b| b.handle),
            index_type: self.index_type,
            index_count: self.index_count,
            dag: self.dag_asset_id,
            bvh_depth: self.bvh_depth,
            revision: self.revision,
        }
    }
}

mod frame_buffers;
mod light_history;
mod memory;
pub use memory::{MemoryPressure, RenderMemoryStats};
mod pipelines;
mod targets;
mod traversal;
pub use frame_buffers::{DrawIndexedIndirectCmd, DynamicFrameBuffers};
pub use pipelines::RenderPipelines;
pub use targets::{FrameRenderTargets, HiZLayout, TargetAliasRegions, TargetBindlessSlots};
pub use traversal::{BvhLevel, BvhPass};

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
    pub reconstruction: crate::reconstruction::Reconstruction,
    meshes: HashMap<(AssetId, bool, bool), GpuMeshBuffers>,
    /// Persistent `GpuOnly` Mesh Table (`GpuMeshTableEntry[MAX_MESHES]`) replacing 3×8B BDAs per instance!
    pub mesh_table_buf: GpuBuffer,
    free_mesh_indices: Vec<u32>,
    deletions: Arc<DeferredDeletionQueue>,
    memory: memory::MemoryMonitor,
    asset_changes: pools::AssetChanges,
    pending_mesh_uploads: BTreeMap<u32, GpuMeshTableEntry>,
    /// Persistent `GpuOnly` `AssemblyTransforms` SSBO (`GpuAssemblyPart[MAX_ASSEMBLY_PARTS]`, 80B each)
    /// for 100% zero-flattening GPU-native Nanite Assemblies!
    pub assembly_transforms_buf: GpuBuffer,
    asset_to_assembly_slice: HashMap<AssetId, assemblies::AssemblyEntry>,
    assembly_ranges: crate::paging::TableRanges,
    pending_assembly_uploads: BTreeMap<u32, GpuAssemblyPart>,
    pub active_assembly_instance_count: u32,
    /// Persistent `GpuOnly` GPUScene Instance Buffer (`GpuDrawInstance[MAX_INSTANCES]`, 112B each) updated via dirty-scatter!
    pub instances_gpu_buf: GpuBuffer,
    /// Chunk-quantized LWC scene origin (1024m snap) keeping static instances bit-identical in `instances_gpu_buf`!
    scene_origin: glam::DVec3,
    scene_origin_initialized: bool,
    last_cam_world_pos: glam::DVec3,
    last_view_direction: glam::Vec3,
    last_frame_index: u64,
    pub reset_reconstruction: bool,
    previous_view: Option<systems::ViewKey>,
    key_history: light_history::KeyHistory,
    previous_jitter: [f32; 2],
    instances: instances::Instances,
    frame_stamp: u64,
    geometry_revision: u32,
    force_full_instance_sync: bool,
    pub dirty_patch_count: u32,
    pub max_scene_bvh_depth: u32,
    /// Decoupled Virtual Texture & Physical Cache Subsystem (opaque `VirtualTextureId` -> `GpuVtDescriptor[]`)!
    pub vt: VirtualTextureSystem,
    /// Real P2 Cluster-Page-Level On-Demand Virtual Geometry Streaming Engine (`64 KiB` Root + `128 KiB` Streaming)!
    pub geom_streaming: GeometryStreamingSystem,
    /// Persistent Dirty-Tracked `GpuOnly` Material Table (`GpuMaterial[MAX_MATERIALS]`, zero per-frame rewrite!)
    pub material_table_buf: GpuBuffer,
    pub(crate) surfaces: surfaces::SurfacePool,
    programs: programs::Programs,
    pending_mat_uploads: BTreeMap<u32, GpuMaterial>,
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
    pub static_blocks: crate::StaticBlockStats,
    pub active_skeletal_foliage_count: u32,
    pub active_light_count: u32,
    pub light_load: [u32; 2],
    pub(crate) candidate_triangles: crate::streaming::TriangleCandidates,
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
    const TRIANGLE_QUEUE_BYTES: usize =
        crate::layout::DAG_TRI_LIMIT as usize * Self::TRIANGLE_JOB_BYTES;
    pub const MAX_BRICK_JOBS: usize = crate::layout::DAG_BRICK_LIMIT as usize;
    /// Queue entries per cascade, in mesh workgroups (not individual bricks).
    pub const MAX_SHADOW_BRICK_JOBS: usize = 524_288;
    pub const MAX_SOFT_BRICKS: usize = 3_932_160; // 61,440 WGs (< 65,535 min Vulkan dispatch X) & fits 22-bit packVisBrick!
    const NODE_QUEUE_BYTES: usize = Self::MAX_BVH_QUEUE * std::mem::size_of::<[u32; 4]>();
    const DEFERRED_CLUSTERS_BYTES: usize = Self::MAX_CLUSTERS * size_of::<[u32; 4]>();
    const UNSORTED_SOFT_BRICKS_BYTES: usize = Self::MAX_SOFT_BRICKS * size_of::<[u32; 4]>();
    // Main and shadow views share the two-word triangle job encoding in common.slang.
    const TRIANGLE_JOB_BYTES: usize = {
        assert!(Self::MAX_INSTANCES <= 1 << 17);
        assert!(Self::MAX_ASSEMBLY_PARTS < 1 << 15);
        assert!(crate::layout::VSM_PAGE_WIDTHS.len() < 8);
        let page_limit = 1 << (28 - engine_assets::CLUSTER_INDEX_BITS);
        assert!(GeometryStreamingSystem::MAX_ROOT_PAGES <= page_limit);
        assert!(GeometryStreamingSystem::MAX_STREAMING_PAGES <= page_limit);
        assert!(crate::layout::DAG_TRI_LIMIT <= 1 << 21);
        size_of::<[u32; 2]>()
    };
    /// Both shadow queues borrow scratch memory after main-view recovery
    /// and the last brick scatter have retired.
    pub const MAX_SHADOW_CLUSTERS: usize = {
        assert!(Self::UNSORTED_SOFT_BRICKS_BYTES >= Self::DEFERRED_CLUSTERS_BYTES);
        Self::DEFERRED_CLUSTERS_BYTES / Self::TRIANGLE_JOB_BYTES
    };

    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: Arc<BindlessHeap>,
        deletions: Arc<DeferredDeletionQueue>,
        reconstruction: crate::reconstruction::Reconstruction,
        dag_cache_dir: Option<PathBuf>,
        io: &engine_jobs::io::IoPool,
    ) -> Result<Self> {
        let pipelines = {
            let _scope = device.trace.startup().span("Startup", "RenderPipelines");
            RenderPipelines::new(Arc::clone(&device), &bindless)?
        };
        let targets = FrameRenderTargets::new(Arc::clone(&device), &bindless, &reconstruction)?;
        let vtex_cache_dir = dag_cache_dir
            .as_ref()
            .and_then(|d| d.parent().map(|p| p.join("baked_vtex")));
        let vt = VirtualTextureSystem::new(
            Arc::clone(&device),
            Arc::clone(&bindless),
            Arc::clone(&deletions),
            vtex_cache_dir,
        )?;
        let geom_streaming = GeometryStreamingSystem::new(Arc::clone(&device), io)?;

        let mesh_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
            "PersistentMeshTable_GpuOnly",
            (Self::MAX_MESHES * std::mem::size_of::<GpuMeshTableEntry>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let assembly_transforms_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
            "PersistentAssemblyTransforms_GpuOnly_80B",
            (Self::MAX_ASSEMBLY_PARTS * std::mem::size_of::<GpuAssemblyPart>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let instances_gpu_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
            "PersistentInstances_GpuOnly_112B",
            (Self::MAX_INSTANCES * std::mem::size_of::<GpuDrawInstance>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let material_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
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

        let frame_bufs = [
            DynamicFrameBuffers::new(&device, 0)?,
            DynamicFrameBuffers::new(&device, 1)?,
        ];

        let vsm_depth_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Shadow,
            "VsmStaticDynamicDepth",
            2 * 256 * 128 * 128 * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let vsm_tags_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Shadow,
            "VsmPersistentTags256",
            256 * (16 + 8),
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let vsm_mapping_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Shadow,
            "VsmMapping320",
            (320 + 30) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let vsm_dirty_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Shadow,
            "VsmDirtyList256",
            256 * 8,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let vsm_args_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Shadow,
            "VsmDispatchArgs",
            16,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::INDIRECT_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let sky_sh_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
            "RealTimeSkyLightSH_256B",
            256,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let exposure_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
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
            MemoryClass::Texture,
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
            MemoryClass::Texture,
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
            MemoryClass::Texture,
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
            MemoryClass::Upload,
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
            reconstruction,
            meshes: HashMap::new(),
            mesh_table_buf,
            free_mesh_indices: Vec::new(),
            deletions,
            asset_changes: pools::AssetChanges::default(),
            pending_mesh_uploads: BTreeMap::new(),
            assembly_transforms_buf,
            asset_to_assembly_slice: HashMap::new(),
            assembly_ranges: crate::paging::TableRanges::new(Self::MAX_ASSEMBLY_PARTS as u32),
            pending_assembly_uploads: BTreeMap::new(),
            active_assembly_instance_count: 0,
            instances_gpu_buf,
            scene_origin: glam::DVec3::ZERO,
            scene_origin_initialized: false,
            last_cam_world_pos: glam::DVec3::ZERO,
            last_view_direction: glam::Vec3::ZERO,
            last_frame_index: 0,
            reset_reconstruction: true,
            previous_view: None,
            key_history: Default::default(),
            previous_jitter: [0.; 2],
            instances: instances::Instances::default(),
            frame_stamp: 0,
            memory: Default::default(),
            geometry_revision: 0,
            force_full_instance_sync: false,
            dirty_patch_count: 0,
            max_scene_bvh_depth: 1,
            vt,
            geom_streaming,
            material_table_buf,
            surfaces: surfaces::SurfacePool::default(),
            programs: Default::default(),
            pending_mat_uploads: BTreeMap::from([(0, default_mat)]),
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
            static_blocks: Default::default(),
            active_skeletal_foliage_count: 0,
            active_light_count: 0,
            light_load: [0; 2],
            candidate_triangles: Default::default(),
        })
    }

    /// Identifies the content bound to an instance independently of table
    /// indices, which can be recycled on the same frame as a hot reload.
    /// Mesh and texture tables contain indirect addresses not present as
    /// individual RDG resource handles. Conservatively protect their targets.
    pub(crate) fn declare_resources(
        &self,
        frame: &mut engine_rhi_vulkan::ResourceFrame,
    ) -> Result<()> {
        let site = engine_rhi_vulkan::ResourceSite::new("InstanceSync", "Mesh table", "Graphics");
        frame.buffer(self.mesh_table_buf.handle, site, false)?;
        frame.buffer(self.material_table_buf.handle, site, false)?;
        self.declare_programs(frame, site)?;
        for mesh in self.meshes.values() {
            for buf in [&mesh.vertex_buf, &mesh.skin_buf, &mesh.index_buf]
                .into_iter()
                .flatten()
            {
                frame.buffer(buf.handle, site, false)?;
            }
        }
        self.geom_streaming.declare_resources(frame)?;
        self.vt.declare_resources(frame)
    }
    fn next_geometry_revision(&mut self) -> u32 {
        self.geometry_revision = self.geometry_revision.wrapping_add(1);
        self.geometry_revision
    }

    fn ensure_mesh_uploaded(
        &mut self,
        id: AssetId,
        policy: ClusterGeometryComponent,
        assets: &AssetRegistry,
    ) -> Result<Option<MeshDrawInfo>> {
        let dag = self.device.supports_mesh_shader && policy.mode != GeometryMode::Traditional;
        let key = (id, dag, dag && policy.allow_voxel_fallback);
        if let Some(m) = self.meshes.get_mut(&key) {
            m.touched = self.frame_stamp;
            return Ok(Some(m.draw_info()));
        }
        let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
            return Ok(None);
        };
        if mesh.positions.is_empty() || mesh.indices.is_empty() {
            return Ok(None);
        }
        anyhow::ensure!(
            self.meshes.len() < Self::MAX_MESHES,
            "mesh table exhausted ({} variants)",
            Self::MAX_MESHES
        );

        let revision = self.next_geometry_revision();
        let dag_eligible = dag && is_dag_eligible_mesh(&mesh);
        let allow_voxels = policy.allow_voxel_fallback && is_voxel_dag_mesh(&mesh);
        let count = mesh.indices.len() as u32;

        // Paged meshes upload the hierarchy and pinned roots. Finer pages
        // arrive on demand without duplicating the source vertex/index buffers.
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
                let mesh_idx = self
                    .free_mesh_indices
                    .pop()
                    .unwrap_or(self.meshes.len() as u32);
                self.pending_mesh_uploads.insert(
                    mesh_idx,
                    GpuMeshTableEntry {
                        vertex_bda: 0,
                        skin_verts_bda: 0,
                        index_bda: 0,
                        cluster_asset_bda: ca_bda,
                        mesh_flags: 0,
                        index_count: count,
                    },
                );
                self.meshes.insert(
                    key,
                    GpuMeshBuffers {
                        touched: self.frame_stamp,
                        revision,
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
            MemoryClass::Upload,
            "StageV",
            v_bytes.len() as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        stage_v.write_mapped(0, v_bytes)?;
        let mut stage_i = GpuBuffer::new(
            Arc::clone(&self.device),
            MemoryClass::Upload,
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
                MemoryClass::Upload,
                "StageSkinV",
                s_bytes.len() as u64,
                vk::BufferUsageFlags::TRANSFER_SRC,
                MemoryLocation::CpuToGpu,
            )?;
            stg.write_mapped(0, s_bytes)?;
            let dst = GpuBuffer::new(
                Arc::clone(&self.device),
                MemoryClass::Geometry,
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
            MemoryClass::Geometry,
            &format!("MeshV_{}", mesh.name),
            v_bytes.len() as u64,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let index_buf = GpuBuffer::new(
            Arc::clone(&self.device),
            MemoryClass::Geometry,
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

        let mesh_idx = self
            .free_mesh_indices
            .pop()
            .unwrap_or(self.meshes.len() as u32);
        self.pending_mesh_uploads.insert(
            mesh_idx,
            GpuMeshTableEntry {
                vertex_bda: v_bda,
                skin_verts_bda: s_bda,
                index_bda: i_bda,
                cluster_asset_bda: 0,
                mesh_flags: if use_u16 { MESH_FLAG_INDEX_U16 } else { 0 },
                index_count: count,
            },
        );
        self.meshes.insert(
            key,
            GpuMeshBuffers {
                touched: self.frame_stamp,
                revision,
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

    /// Publish per-asset page revisions to the shadow cache for this frame.
    pub fn publish_geometry_revisions(&mut self, frame_slot: usize) -> Result<()> {
        // Only write the retired slot, after staging this frame's geometry fixups.
        self.frame_bufs[frame_slot].vsm_frame_buf.write_mapped(
            std::mem::size_of::<GpuVsmFrame>(),
            bytemuck::cast_slice(&self.geom_streaming.revisions),
        )
    }
}

mod assemblies;
mod batches;
mod blocks;
mod instances;
mod pools;
mod programs;
mod surfaces;
mod systems;
mod tables;
