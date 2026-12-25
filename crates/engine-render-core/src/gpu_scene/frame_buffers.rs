//! Frame-slot resources. Names include the slot to distinguish in-flight copies.
use super::GpuSceneCache;
use crate::{
    cluster_args,
    geometry_streaming::GeometryStreamingSystem,
    snapshot::{
        AtmosphereFrame, CameraPacket, GpuFeedbackPacket, GpuInstancePatch, GpuLight,
        GpuLightHistory, GpuPrevModel, GpuVisFrameDesc, GpuVsmFrame,
    },
};
use anyhow::Result;
use engine_assets::GpuWorldSurfaceParams;
use engine_rhi::BufferUsage as Usage;
use engine_rhi_vulkan::{GpuBuffer, MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use engine_rhi_vulkan::{MemoryClass, MemoryLocation};
use std::sync::Arc;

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
    /// Producer of the feedback in this slot. Never infer it from the current frame.
    pub(crate) feedback_frame_id: Option<u64>,
    pub(crate) feedback_vt_serial: u64,
    pub camera_buf: GpuBuffer,
    /// Host-visible sparse dirty instance patch upload buffer (`GpuInstancePatch[]`) scattered into `instances_gpu_buf`!
    pub dirty_patches_buf: GpuBuffer,
    /// Dynamic-only previous-frame affine transforms (`GpuPrevModel[]`, allocated ONLY for moving entities!)
    pub prev_models_buf: GpuBuffer,
    /// Per-frame-slot `GpuOnly` Skinning Matrix Bank (`Mat4[MAX_SKIN_MATRICES]`, DMA'd via Dedicated Transfer Queue!)
    pub skins_gpu_buf: GpuBuffer,
    pub lights_buf: GpuBuffer,
    pub world_lights: GpuBuffer,
    pub world_light_grid: Arc<GpuBuffer>,
    /// GPU-driven indirect draw commands populated atomically by Two-Pass `cull_frustum.slang`.
    /// Templates are written on CPU only when `draw_batches` changes; `VisibilityClear` resets
    /// the four `GpuOnly` indirect buffers on GPU via `vkCmdCopyBuffer` so GPU atomics stay in VRAM.
    pub draw_groups_buf: GpuBuffer,
    pub indirect_template_buf: GpuBuffer,
    pub indirect_main_buf: GpuBuffer,
    pub indirect_pass2_buf: GpuBuffer,
    pub indirect_near_buf: GpuBuffer,
    pub indirect_far_buf: GpuBuffer,
    /// Compacted visible instance index tables written by `cull_frustum.slang` and read by vertex shaders.
    /// Purely `GpuOnly` buffers are shared across frame slots because `RhiThread` orders
    /// frame `N` Graphics/AsyncCompute after `last_submitted_tl`.
    pub visible_main_buf: Arc<GpuBuffer>,
    pub visible_pass2_buf: Arc<GpuBuffer>,
    /// Pass-1 Hi-Z deferred occluded candidates re-tested in Pass-2 against current-frame Hi-Z!
    pub deferred_occ_buf: Arc<GpuBuffer>,
    /// 5-Level Virtual Shadow Map clipmap descriptor for this frame.
    pub vsm_frame_buf: GpuBuffer,
    /// Packed local light indices per cluster, followed by a global light header.
    pub light_grid_buf: Arc<GpuBuffer>,
    /// GPU-local counters. Allocation and copy lengths follow GpuFeedbackPacket.
    pub feedback_buf: GpuBuffer,
    /// Host-visible mirror, read after the producing frame slot retires.
    pub feedback_readback_buf: GpuBuffer,
    /// GPU Cluster DAG + 8-Way Indirect BVH Traversal & `VK_EXT_mesh_shader` + SW Micro-Triangle work queues
    /// (shared across frame slots: purely GPU-only, serialized across frames via `graphics_timeline`).
    pub dag_indices_buf: GpuBuffer,
    pub bvh_nodes_a_buf: Arc<GpuBuffer>,
    pub bvh_nodes_b_buf: Arc<GpuBuffer>,
    /// Pass-1 Hi-Z deferred occluded internal BVH8 nodes recovered in Pass 2!
    pub bvh_deferred_buf: Arc<GpuBuffer>,
    pub cluster_candidates_buf: Arc<GpuBuffer>,
    pub cluster_deferred_buf: Arc<GpuBuffer>,
    pub cluster_vis_pass1_buf: Arc<GpuBuffer>,
    pub cluster_vis_pass2_buf: Arc<GpuBuffer>,
    /// Software rasterizer. Same packed triangle format as the hardware pass.
    pub cluster_soft_tri_pass1_buf: Arc<GpuBuffer>,
    pub cluster_soft_tri_pass2_buf: Arc<GpuBuffer>,
    pub brick_vis_unsorted_buf: Arc<GpuBuffer>,
    pub brick_vis_pass1_buf: Arc<GpuBuffer>,
    pub brick_vis_pass2_buf: Arc<GpuBuffer>,
    /// Compute Software Brick Rasterizer Front-to-Back depth-bucketed work queues (`<= 6.5 px` bricks)
    pub brick_soft_unsorted_buf: Arc<GpuBuffer>,
    pub brick_soft_pass1_buf: Arc<GpuBuffer>,
    pub brick_soft_pass2_buf: Arc<GpuBuffer>,
    /// UE6-modeled Nanite Tessellation recursive PatchSplit & VisiblePatch GPU work queues.
    pub tess_split_queue_p1_buf: Arc<GpuBuffer>,
    pub tess_split_queue_p2_buf: Arc<GpuBuffer>,
    pub tess_occluded_patches_buf: Arc<GpuBuffer>,
    pub tess_visible_patches_p1_buf: Arc<GpuBuffer>,
    pub tess_visible_patches_p2_buf: Arc<GpuBuffer>,
    /// 4 blocks × 64 logarithmic depth buckets (`uint[256] = 1024B`) for Front-to-Back Voxel Sort!
    pub brick_depth_buckets_buf: GpuBuffer,
    /// Per-bin counters, offsets and indirect dispatch dimensions.
    pub mat_bin_meta_buf: GpuBuffer,
    pub mat_args_buf: GpuBuffer,
    /// Address table shared by visibility, shading, and screen traces.
    pub vis_frame_buf: GpuBuffer,
    /// Double-buffered 128-byte scene-agnostic `GpuWorldSurfaceParams` uniform buffer (zero Frame N-1 race!).
    pub world_surface_buf: GpuBuffer,
    /// Double-buffered data-driven `AtmosphereFrame` uniform buffer.
    pub atmosphere_buf: GpuBuffer,
    /// Double-buffered 112-byte data-driven `GpuStylizedParams` uniform buffer.
    pub stylized_buf: GpuBuffer,
    /// Double-buffered 400-byte active RVT volume descriptor table (`cam.rvt_table_bda`).
    pub rvt_table_buf: GpuBuffer,
    /// Double-buffered dynamic/static RVT stamp overlay array (`GpuRvtStamp[RVT_MAX_STAMPS]`).
    pub rvt_stamps_buf: GpuBuffer,
    /// Feedback table of tile keys and sample counts.
    pub svt_feedback_buf: GpuBuffer,
    pub svt_feedback_readback_buf: GpuBuffer,
    /// GPU request hash table, read after this frame slot retires.
    pub geom_feedback_buf: GpuBuffer,
    pub geom_feedback_readback_buf: GpuBuffer,
    pub geom_page_used_bits_buf: GpuBuffer,
    pub geom_page_used_bits_readback_buf: GpuBuffer,
    /// Indirect dispatches and traversal counters, indexed by `cluster_args`.
    pub cluster_args_buf: GpuBuffer,
    /// Host-visible DMA readback mirror copied once per frame & read on retired slot `N - 2`.
    pub cluster_args_readback_buf: GpuBuffer,
}

impl DynamicFrameBuffers {
    /// Resolve runs after both main-view culls and brick sorting. The shadow
    /// walk still owns its node lists and candidate ranges, while the deferred
    /// main cut and unsorted SW bricks are dead. Track their actual handles in
    /// both systems so the graph enforces the last read before the new write.
    pub fn shadow_triangle_queues(&self) -> [&GpuBuffer; 2] {
        [&self.cluster_deferred_buf, &self.brick_soft_unsorted_buf]
    }

    /// Allocate `MAX_FRAMES_IN_FLIGHT` slots sharing one set of purely `GpuOnly`
    /// visibility & light-grid scratch buffers (avoiding ~386 MiB of duplicate VRAM).
    pub(super) fn new_pair(device: &Arc<VulkanDevice>) -> Result<[Self; MAX_FRAMES_IN_FLIGHT]> {
        let shared = SharedGpuScratch::new(device)?;
        Ok([
            Self::new(device, 0, &shared)?,
            Self::new(device, 1, &shared)?,
        ])
    }

    pub(super) fn new(
        device: &Arc<VulkanDevice>,
        slot: usize,
        shared: &SharedGpuScratch,
    ) -> Result<Self> {
        let buffer = |class, name: &str, size, flags, memory| {
            GpuBuffer::new(
                Arc::clone(device),
                class,
                &format!("{name}_{slot}"),
                size,
                flags,
                memory,
            )
        };
        // The first time a slot is read it has no prior GPU submission.
        let readback = |name: &str, bytes: u64| -> Result<GpuBuffer> {
            let mut buf = buffer(
                MemoryClass::Readback,
                name,
                bytes,
                Usage::TRANSFER_DST,
                MemoryLocation::GpuToCpu,
            )?;
            buf.write_mapped(0, &vec![0; bytes as usize])?;
            Ok(buf)
        };
        let usage = Usage::STORAGE_BUFFER | Usage::UNIFORM_BUFFER;
        let indirect_usage = Usage::STORAGE_BUFFER | Usage::INDIRECT_BUFFER | Usage::TRANSFER_DST;
        let vis_bytes = (GpuSceneCache::MAX_INSTANCES * std::mem::size_of::<u32>()) as u64;
        let ind_bytes =
            (GpuSceneCache::MAX_BATCHES * std::mem::size_of::<DrawIndexedIndirectCmd>()) as u64;
        Ok(Self {
            feedback_frame_id: None,
            feedback_vt_serial: 0,
            camera_buf: buffer(
                MemoryClass::Frame,
                "CamBuf",
                std::mem::size_of::<CameraPacket>() as u64,
                usage,
                MemoryLocation::CpuToGpu,
            )?,
            dirty_patches_buf: buffer(
                MemoryClass::Frame,
                "DirtyPatches",
                (GpuSceneCache::MAX_INSTANCES * std::mem::size_of::<GpuInstancePatch>()) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?,
            prev_models_buf: buffer(
                MemoryClass::Frame,
                "DynamicPrevModels",
                (GpuSceneCache::MAX_DYNAMIC_PREV_MODELS * std::mem::size_of::<GpuPrevModel>())
                    as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?,
            skins_gpu_buf: buffer(
                MemoryClass::Frame,
                "SkinsBank_GpuOnly",
                (GpuSceneCache::MAX_SKIN_MATRICES * std::mem::size_of::<[[f32; 4]; 4]>()) as u64,
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?,
            world_lights: buffer(
                MemoryClass::Frame,
                "SecondaryLights",
                (GpuSceneCache::MAX_LIGHTS * size_of::<GpuLight>()) as u64,
                usage,
                MemoryLocation::CpuToGpu,
            )?,
            world_light_grid: Arc::clone(&shared.world_light_grid),
            lights_buf: buffer(
                MemoryClass::Frame,
                "LightBuf",
                (GpuSceneCache::MAX_LIGHTS * (size_of::<GpuLight>() + size_of::<GpuLightHistory>()))
                    as u64,
                usage,
                MemoryLocation::CpuToGpu,
            )?,
            draw_groups_buf: buffer(
                MemoryClass::Visibility,
                "IndexedDrawGroups",
                (super::batches::GROUP_COUNT * std::mem::size_of::<u32>()) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?,
            indirect_template_buf: buffer(
                MemoryClass::Visibility,
                "IndirectTemplate",
                ind_bytes,
                Usage::TRANSFER_SRC,
                MemoryLocation::CpuToGpu,
            )?,
            indirect_main_buf: buffer(
                MemoryClass::Visibility,
                "IndirectMain",
                ind_bytes,
                indirect_usage,
                MemoryLocation::GpuOnly,
            )?,
            indirect_pass2_buf: buffer(
                MemoryClass::Visibility,
                "IndirectPass2",
                ind_bytes,
                indirect_usage,
                MemoryLocation::GpuOnly,
            )?,
            indirect_near_buf: buffer(
                MemoryClass::Shadow,
                "IndirectNear",
                ind_bytes,
                indirect_usage,
                MemoryLocation::GpuOnly,
            )?,
            indirect_far_buf: buffer(
                MemoryClass::Shadow,
                "IndirectFar",
                ind_bytes,
                indirect_usage,
                MemoryLocation::GpuOnly,
            )?,
            visible_main_buf: Arc::clone(&shared.visible_main_buf),
            visible_pass2_buf: Arc::clone(&shared.visible_pass2_buf),
            deferred_occ_buf: Arc::clone(&shared.deferred_occ_buf),
            vsm_frame_buf: buffer(
                MemoryClass::Shadow,
                "VsmFrame",
                (std::mem::size_of::<GpuVsmFrame>()
                    + GeometryStreamingSystem::MAX_REGISTERED_ASSETS * 4) as u64,
                usage,
                MemoryLocation::CpuToGpu,
            )?,
            light_grid_buf: Arc::clone(&shared.light_grid_buf),
            feedback_buf: buffer(
                MemoryClass::Frame,
                "GpuFeedback",
                std::mem::size_of::<GpuFeedbackPacket>() as u64,
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST | Usage::TRANSFER_SRC,
                MemoryLocation::GpuOnly,
            )?,
            feedback_readback_buf: readback(
                "GpuFeedbackReadback",
                std::mem::size_of::<GpuFeedbackPacket>() as u64,
            )?,
            dag_indices_buf: buffer(
                MemoryClass::Visibility,
                "DagInstanceOrder",
                vis_bytes,
                Usage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?,
            bvh_nodes_a_buf: Arc::clone(&shared.bvh_nodes_a_buf),
            bvh_nodes_b_buf: Arc::clone(&shared.bvh_nodes_b_buf),
            bvh_deferred_buf: Arc::clone(&shared.bvh_deferred_buf),
            cluster_candidates_buf: Arc::clone(&shared.cluster_candidates_buf),
            cluster_deferred_buf: Arc::clone(&shared.cluster_deferred_buf),
            cluster_vis_pass1_buf: Arc::clone(&shared.cluster_vis_pass1_buf),
            cluster_vis_pass2_buf: Arc::clone(&shared.cluster_vis_pass2_buf),
            cluster_soft_tri_pass1_buf: Arc::clone(&shared.cluster_soft_tri_pass1_buf),
            cluster_soft_tri_pass2_buf: Arc::clone(&shared.cluster_soft_tri_pass2_buf),
            brick_vis_unsorted_buf: Arc::clone(&shared.brick_vis_unsorted_buf),
            brick_vis_pass1_buf: Arc::clone(&shared.brick_vis_pass1_buf),
            brick_vis_pass2_buf: Arc::clone(&shared.brick_vis_pass2_buf),
            brick_soft_unsorted_buf: Arc::clone(&shared.brick_soft_unsorted_buf),
            brick_soft_pass1_buf: Arc::clone(&shared.brick_soft_pass1_buf),
            brick_soft_pass2_buf: Arc::clone(&shared.brick_soft_pass2_buf),
            tess_split_queue_p1_buf: Arc::clone(&shared.tess_split_queue_p1_buf),
            tess_split_queue_p2_buf: Arc::clone(&shared.tess_split_queue_p2_buf),
            tess_occluded_patches_buf: Arc::clone(&shared.tess_occluded_patches_buf),
            tess_visible_patches_p1_buf: Arc::clone(&shared.tess_visible_patches_p1_buf),
            tess_visible_patches_p2_buf: Arc::clone(&shared.tess_visible_patches_p2_buf),
            brick_depth_buckets_buf: buffer(
                MemoryClass::Visibility,
                "BrickDepthBuckets",
                1024, // 4 blocks × 64 logarithmic depth buckets × 4 bytes
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?,
            mat_bin_meta_buf: buffer(
                MemoryClass::Frame,
                "MatBinMeta",
                (crate::layout::MATERIAL_BIN_COUNT * 16) as u64, // GpuShadingBinMeta
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?,
            mat_args_buf: buffer(
                MemoryClass::Frame,
                "MatArgs",
                (crate::layout::MATERIAL_BIN_COUNT * 16) as u64, // padded VkDispatchIndirectCommand
                Usage::STORAGE_BUFFER | Usage::INDIRECT_BUFFER | Usage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?,
            vis_frame_buf: buffer(
                MemoryClass::Visibility,
                "VisFrameDesc",
                std::mem::size_of::<GpuVisFrameDesc>() as u64,
                usage,
                MemoryLocation::CpuToGpu,
            )?,
            world_surface_buf: {
                let mut b = buffer(
                    MemoryClass::Frame,
                    "WorldSurfaceParams",
                    std::mem::size_of::<GpuWorldSurfaceParams>() as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?;
                b.write_mapped(0, bytemuck::bytes_of(&GpuWorldSurfaceParams::default()))?;
                b
            },
            atmosphere_buf: {
                let mut b = buffer(
                    MemoryClass::Frame,
                    "AtmosphereParams",
                    std::mem::size_of::<AtmosphereFrame>() as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?;
                b.write_mapped(0, bytemuck::bytes_of(&AtmosphereFrame::default()))?;
                b
            },
            stylized_buf: {
                let mut b = buffer(
                    MemoryClass::Frame,
                    "StylizedParams",
                    std::mem::size_of::<crate::GpuStylizedParams>() as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?;
                b.write_mapped(0, bytemuck::bytes_of(&crate::GpuStylizedParams::default()))?;
                b
            },
            rvt_table_buf: {
                let mut b = buffer(
                    MemoryClass::Frame,
                    "RvtVolumeTable",
                    std::mem::size_of::<crate::GpuRvtVolumeTable>() as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?;
                b.write_mapped(0, bytemuck::bytes_of(&crate::GpuRvtVolumeTable::default()))?;
                b
            },
            rvt_stamps_buf: buffer(
                MemoryClass::Frame,
                "RvtStamps",
                (crate::layout::rvt::MAX_STAMPS as usize
                    * std::mem::size_of::<crate::GpuRvtStamp>()) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?,
            svt_feedback_buf: buffer(
                MemoryClass::Frame,
                "SvtFeedback",
                crate::paging::FEEDBACK_BYTES as u64,
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST | Usage::TRANSFER_SRC,
                MemoryLocation::GpuOnly,
            )?,
            svt_feedback_readback_buf: readback(
                "SvtFeedbackReadback",
                crate::paging::FEEDBACK_BYTES as u64,
            )?,
            geom_feedback_buf: buffer(
                MemoryClass::Frame,
                "GeomFeedback",
                crate::paging::FEEDBACK_BYTES as u64,
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST | Usage::TRANSFER_SRC,
                MemoryLocation::GpuOnly,
            )?,
            geom_feedback_readback_buf: readback(
                "GeomFeedbackReadback",
                crate::paging::FEEDBACK_BYTES as u64,
            )?,
            geom_page_used_bits_buf: buffer(
                MemoryClass::Frame,
                "GeomPageUsedBits",
                (GeometryStreamingSystem::USED_BITS_WORDS * 4) as u64,
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST | Usage::TRANSFER_SRC,
                MemoryLocation::GpuOnly,
            )?,
            geom_page_used_bits_readback_buf: readback(
                "GeomPageUsedBitsReadback",
                (GeometryStreamingSystem::USED_BITS_WORDS * 4) as u64,
            )?,
            cluster_args_buf: buffer(
                MemoryClass::Visibility,
                "ClusterArgs",
                cluster_args::BYTE_COUNT as u64,
                Usage::STORAGE_BUFFER
                    | Usage::INDIRECT_BUFFER
                    | Usage::TRANSFER_DST
                    | Usage::TRANSFER_SRC,
                MemoryLocation::GpuOnly,
            )?,
            cluster_args_readback_buf: readback(
                "ClusterArgsReadback",
                cluster_args::BYTE_COUNT as u64,
            )?,
        })
    }
}

/// Purely GPU-only per-frame scratch buffers shared across frame slots.
/// Safe because `RhiThread` serializes each frame's root Graphics/AsyncCompute
/// batches behind `last_submitted_tl` on `graphics_timeline`.
pub(super) struct SharedGpuScratch {
    world_light_grid: Arc<GpuBuffer>,
    light_grid_buf: Arc<GpuBuffer>,
    visible_main_buf: Arc<GpuBuffer>,
    visible_pass2_buf: Arc<GpuBuffer>,
    deferred_occ_buf: Arc<GpuBuffer>,
    bvh_nodes_a_buf: Arc<GpuBuffer>,
    bvh_nodes_b_buf: Arc<GpuBuffer>,
    bvh_deferred_buf: Arc<GpuBuffer>,
    cluster_candidates_buf: Arc<GpuBuffer>,
    cluster_deferred_buf: Arc<GpuBuffer>,
    cluster_vis_pass1_buf: Arc<GpuBuffer>,
    cluster_vis_pass2_buf: Arc<GpuBuffer>,
    cluster_soft_tri_pass1_buf: Arc<GpuBuffer>,
    cluster_soft_tri_pass2_buf: Arc<GpuBuffer>,
    brick_vis_unsorted_buf: Arc<GpuBuffer>,
    brick_vis_pass1_buf: Arc<GpuBuffer>,
    brick_vis_pass2_buf: Arc<GpuBuffer>,
    brick_soft_unsorted_buf: Arc<GpuBuffer>,
    brick_soft_pass1_buf: Arc<GpuBuffer>,
    brick_soft_pass2_buf: Arc<GpuBuffer>,
    tess_split_queue_p1_buf: Arc<GpuBuffer>,
    tess_split_queue_p2_buf: Arc<GpuBuffer>,
    tess_occluded_patches_buf: Arc<GpuBuffer>,
    tess_visible_patches_p1_buf: Arc<GpuBuffer>,
    tess_visible_patches_p2_buf: Arc<GpuBuffer>,
}

impl SharedGpuScratch {
    fn new(device: &Arc<VulkanDevice>) -> Result<Self> {
        let alloc = |class, name: &str, size, flags| -> Result<Arc<GpuBuffer>> {
            Ok(Arc::new(GpuBuffer::new(
                Arc::clone(device),
                class,
                name,
                size,
                flags,
                MemoryLocation::GpuOnly,
            )?))
        };
        let vis_bytes = (GpuSceneCache::MAX_INSTANCES * std::mem::size_of::<u32>()) as u64;
        let draw_bytes =
            vis_bytes + (super::batches::WIDE_SLOTS * std::mem::size_of::<u32>()) as u64;
        Ok(Self {
            world_light_grid: alloc(
                MemoryClass::Frame,
                "SecondaryLightGrid_Shared",
                {
                    use crate::layout::draw_flags::*;
                    u64::from(
                        WORLD_LIGHT_XZ
                            * WORLD_LIGHT_XZ
                            * WORLD_LIGHT_Y
                            * (WORLD_LIGHT_STRIDE + WORLD_LIGHT_REVISIONS),
                    ) * 4
                },
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST,
            )?,
            light_grid_buf: alloc(
                MemoryClass::Frame,
                "ClusteredLightGrid_Shared",
                u64::from(crate::layout::LIGHT_GRID_WORDS) * 4,
                Usage::STORAGE_BUFFER,
            )?,
            visible_main_buf: alloc(
                MemoryClass::Visibility,
                "VisibleMain_Shared",
                draw_bytes,
                Usage::STORAGE_BUFFER,
            )?,
            visible_pass2_buf: alloc(
                MemoryClass::Visibility,
                "VisiblePass2_Shared",
                draw_bytes,
                Usage::STORAGE_BUFFER,
            )?,
            deferred_occ_buf: alloc(
                MemoryClass::Visibility,
                "DeferredOcc_Shared",
                vis_bytes,
                Usage::STORAGE_BUFFER,
            )?,
            bvh_nodes_a_buf: alloc(
                MemoryClass::Visibility,
                "BvhNodesA_Shared",
                GpuSceneCache::NODE_QUEUE_BYTES as u64,
                Usage::STORAGE_BUFFER,
            )?,
            bvh_nodes_b_buf: alloc(
                MemoryClass::Visibility,
                "BvhNodesB_Shared",
                GpuSceneCache::NODE_QUEUE_BYTES as u64,
                Usage::STORAGE_BUFFER,
            )?,
            bvh_deferred_buf: alloc(
                MemoryClass::Visibility,
                "BvhDeferred_Shared",
                GpuSceneCache::NODE_QUEUE_BYTES as u64,
                Usage::STORAGE_BUFFER,
            )?,
            cluster_candidates_buf: alloc(
                MemoryClass::Visibility,
                "ClusterCandidates_Shared",
                (GpuSceneCache::MAX_CLUSTERS * 16) as u64,
                Usage::STORAGE_BUFFER,
            )?,
            cluster_deferred_buf: alloc(
                MemoryClass::Visibility,
                "ClusterDeferred_Shared",
                GpuSceneCache::DEFERRED_CLUSTERS_BYTES as u64,
                Usage::STORAGE_BUFFER,
            )?,
            cluster_vis_pass1_buf: alloc(
                MemoryClass::Visibility,
                "ClusterVisP1_Shared",
                GpuSceneCache::TRIANGLE_QUEUE_BYTES as u64,
                Usage::STORAGE_BUFFER,
            )?,
            cluster_vis_pass2_buf: alloc(
                MemoryClass::Visibility,
                "ClusterVisP2_Shared",
                GpuSceneCache::TRIANGLE_QUEUE_BYTES as u64,
                Usage::STORAGE_BUFFER,
            )?,
            cluster_soft_tri_pass1_buf: alloc(
                MemoryClass::Visibility,
                "ClusterSoftTriP1_Shared",
                GpuSceneCache::TRIANGLE_QUEUE_BYTES as u64,
                Usage::STORAGE_BUFFER,
            )?,
            cluster_soft_tri_pass2_buf: alloc(
                MemoryClass::Visibility,
                "ClusterSoftTriP2_Shared",
                GpuSceneCache::TRIANGLE_QUEUE_BYTES as u64,
                Usage::STORAGE_BUFFER,
            )?,
            brick_vis_unsorted_buf: alloc(
                MemoryClass::Visibility,
                "BrickVisUnsorted_Shared",
                (GpuSceneCache::MAX_BRICK_JOBS * 16) as u64,
                Usage::STORAGE_BUFFER,
            )?,
            brick_vis_pass1_buf: alloc(
                MemoryClass::Visibility,
                "BrickVisP1_Shared",
                (GpuSceneCache::MAX_BRICK_JOBS * 16) as u64,
                Usage::STORAGE_BUFFER,
            )?,
            brick_vis_pass2_buf: alloc(
                MemoryClass::Visibility,
                "BrickVisP2_Shared",
                (GpuSceneCache::MAX_BRICK_JOBS * 16) as u64,
                Usage::STORAGE_BUFFER,
            )?,
            brick_soft_unsorted_buf: alloc(
                MemoryClass::Visibility,
                "BrickSoftUnsorted_Shared",
                GpuSceneCache::UNSORTED_SOFT_BRICKS_BYTES as u64,
                Usage::STORAGE_BUFFER,
            )?,
            brick_soft_pass1_buf: alloc(
                MemoryClass::Visibility,
                "BrickSoftP1_Shared",
                (GpuSceneCache::MAX_SOFT_BRICKS * 16) as u64,
                Usage::STORAGE_BUFFER,
            )?,
            brick_soft_pass2_buf: alloc(
                MemoryClass::Visibility,
                "BrickSoftP2_Shared",
                (GpuSceneCache::MAX_SOFT_BRICKS * 16) as u64,
                Usage::STORAGE_BUFFER,
            )?,
            tess_split_queue_p1_buf: alloc(
                MemoryClass::Visibility,
                "TessSplitQueueP1_Shared",
                u64::from(crate::layout::tess::MAX_CANDIDATE_PATCHES_P1) * 16,
                Usage::STORAGE_BUFFER,
            )?,
            tess_split_queue_p2_buf: alloc(
                MemoryClass::Visibility,
                "TessSplitQueueP2_Shared",
                u64::from(crate::layout::tess::MAX_CANDIDATE_PATCHES_P2) * 16,
                Usage::STORAGE_BUFFER,
            )?,
            tess_occluded_patches_buf: alloc(
                MemoryClass::Visibility,
                "TessOccludedPatches_Shared",
                u64::from(crate::layout::tess::MAX_OCCLUDED_PATCHES) * 16,
                Usage::STORAGE_BUFFER,
            )?,
            tess_visible_patches_p1_buf: alloc(
                MemoryClass::Visibility,
                "TessVisiblePatchesP1_Shared",
                u64::from(crate::layout::tess::MAX_VISIBLE_PATCHES_P1) * 8,
                Usage::STORAGE_BUFFER,
            )?,
            tess_visible_patches_p2_buf: alloc(
                MemoryClass::Visibility,
                "TessVisiblePatchesP2_Shared",
                u64::from(crate::layout::tess::MAX_VISIBLE_PATCHES_P2) * 8,
                Usage::STORAGE_BUFFER,
            )?,
        })
    }
}
