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
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
};
use std::sync::Arc;

/// Initial capacity for dynamic 2× growing `dirty_patches_buf` (`4,096 × 128 B = 512 KiB`).
const INITIAL_DIRTY_PATCHES: usize = 4_096;
/// Initial capacity for dynamic 2× growing `skins_gpu_buf` (`8,192 × 64 B = 512 KiB`).
const INITIAL_SKIN_MATRICES: usize = 8_192;

/// Standard 20-byte Vulkan `VkDrawIndexedIndirectCommand` populated atomically by `shaders/geometry/cull_frustum.slang`.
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
/// Purely intra-frame visibility scratch queues (BVH ping-pong, cluster candidates/deferred,
/// unsorted brick scratch, and tessellation patch queues) are allocated on demand through
/// `TransientBufferPool` so they alias directly with downstream Lighting/GI/Post buffers.
pub struct DynamicFrameBuffers {
    /// Producer of the feedback in this slot. Never infer it from the current frame.
    pub(crate) feedback_frame_id: Option<u64>,
    pub(crate) feedback_vt_serial: u64,
    pub camera_buf: GpuBuffer,
    /// Host-visible sparse dirty instance patch upload buffer (`GpuInstancePatch[]`, starts at 512 KiB, grows 2×).
    pub dirty_patches_buf: GpuBuffer,
    /// Dynamic-only previous-frame affine transforms (`GpuPrevModel[]`, allocated ONLY for moving entities!)
    pub prev_models_buf: GpuBuffer,
    /// Per-frame-slot `GpuOnly` Skinning Matrix Bank (`Mat4[]`, starts at 512 KiB, grows 2× on demand).
    pub skins_gpu_buf: GpuBuffer,
    pub lights_buf: GpuBuffer,
    pub world_lights: GpuBuffer,
    pub world_light_grid: Arc<GpuBuffer>,
    /// GPU-driven indirect draw commands populated atomically by Two-Pass `shaders/geometry/cull_frustum.slang`.
    pub draw_groups_buf: GpuBuffer,
    pub indirect_template_buf: GpuBuffer,
    pub indirect_main_buf: GpuBuffer,
    pub indirect_pass2_buf: GpuBuffer,
    pub indirect_near_buf: GpuBuffer,
    pub indirect_far_buf: GpuBuffer,
    /// Compacted visible instance index tables written by `shaders/geometry/cull_frustum.slang` and read by vertex shaders.
    pub visible_main_buf: Arc<GpuBuffer>,
    pub visible_pass2_buf: Arc<GpuBuffer>,
    /// 5-Level Virtual Shadow Map clipmap descriptor for this frame.
    pub vsm_frame_buf: GpuBuffer,
    /// Packed local light indices per cluster, followed by a global light header.
    pub light_grid_buf: Arc<GpuBuffer>,
    /// GPU-local counters. Allocation and copy lengths follow GpuFeedbackPacket.
    pub feedback_buf: GpuBuffer,
    /// Host-visible mirror, read after the producing frame slot retires.
    pub feedback_readback_buf: GpuBuffer,
    /// Ordered NDAG instance indices uploaded on topology change.
    pub dag_indices_buf: GpuBuffer,
    /// Visible triangle cluster lists referenced by `GpuVisFrameDesc` across shading & debug passes.
    pub cluster_vis_pass1_buf: Arc<GpuBuffer>,
    pub cluster_vis_pass2_buf: Arc<GpuBuffer>,
    pub cluster_soft_tri_pass1_buf: Arc<GpuBuffer>,
    pub cluster_soft_tri_pass2_buf: Arc<GpuBuffer>,
    /// Lazily allocated visible voxel-brick lists (64 B sentinel until a voxel asset is registered!).
    pub brick_vis_pass1_buf: Arc<GpuBuffer>,
    pub brick_vis_pass2_buf: Arc<GpuBuffer>,
    pub brick_soft_pass1_buf: Arc<GpuBuffer>,
    pub brick_soft_pass2_buf: Arc<GpuBuffer>,
    pub(crate) brick_outputs_allocated: bool,
    /// 4 blocks × 64 logarithmic depth buckets (`uint[256] = 1024B`) for Front-to-Back Voxel Sort!
    pub brick_depth_buckets_buf: GpuBuffer,
    /// Per-bin counters, offsets and indirect dispatch dimensions.
    pub mat_bin_meta_buf: GpuBuffer,
    pub mat_args_buf: GpuBuffer,
    /// Address table shared by visibility, shading, and screen traces.
    pub vis_frame_buf: GpuBuffer,
    /// Per-slot `GpuWorldSurfaceParams`, including the live palette and surface weather.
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
    /// Grow `dirty_patches_buf` by 2× (capped at `MAX_INSTANCES`) when a frame produces more
    /// dirty patches than current capacity, retiring the replaced buffer safely behind `retire_tl`.
    pub(crate) fn ensure_dirty_patches_capacity(
        &mut self,
        device: &Arc<VulkanDevice>,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
        slot: usize,
        needed_bytes: u64,
    ) -> Result<()> {
        if needed_bytes <= self.dirty_patches_buf.size {
            return Ok(());
        }
        let max_bytes =
            (GpuSceneCache::MAX_INSTANCES * std::mem::size_of::<GpuInstancePatch>()) as u64;
        let next_bytes = (self.dirty_patches_buf.size.saturating_mul(2))
            .max(needed_bytes)
            .min(max_bytes);
        let fresh = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Frame,
            &format!("DirtyPatches_{slot}"),
            next_bytes,
            Usage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        let old = std::mem::replace(&mut self.dirty_patches_buf, fresh);
        deletions.push(retire_tl, old);
        Ok(())
    }

    /// Grow `skins_gpu_buf` by 2× (capped at `MAX_SKIN_MATRICES`) on demand, retiring the old
    /// buffer behind `retire_tl`.
    pub(crate) fn ensure_skins_capacity(
        &mut self,
        device: &Arc<VulkanDevice>,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
        slot: usize,
        needed_bytes: u64,
    ) -> Result<()> {
        if needed_bytes <= self.skins_gpu_buf.size {
            return Ok(());
        }
        let max_bytes =
            (GpuSceneCache::MAX_SKIN_MATRICES * std::mem::size_of::<[[f32; 4]; 4]>()) as u64;
        let next_bytes = (self.skins_gpu_buf.size.saturating_mul(2))
            .max(needed_bytes)
            .min(max_bytes);
        let fresh = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Frame,
            &format!("SkinsBank_GpuOnly_{slot}"),
            next_bytes,
            Usage::STORAGE_BUFFER | Usage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let old = std::mem::replace(&mut self.skins_gpu_buf, fresh);
        deletions.push(retire_tl, old);
        Ok(())
    }

    /// Lazily promote the shared voxel-brick visibility output queues from the 64 B dummy sentinel
    /// to full capacity once the scene actually registers a voxel-brick NDAG asset.
    pub(crate) fn allocate_brick_outputs(
        device: &Arc<VulkanDevice>,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
        slots: &mut [Self; MAX_FRAMES_IN_FLIGHT],
    ) -> Result<()> {
        let alloc = |name: &str, size: u64| -> Result<Arc<GpuBuffer>> {
            Ok(Arc::new(GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Visibility,
                name,
                size,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?))
        };
        let hw_p1 = alloc(
            "BrickVisP1_Shared",
            (GpuSceneCache::MAX_BRICK_JOBS * 16) as u64,
        )?;
        let hw_p2 = alloc(
            "BrickVisP2_Shared",
            (GpuSceneCache::MAX_BRICK_JOBS * 16) as u64,
        )?;
        let sw_p1 = alloc(
            "BrickSoftP1_Shared",
            (GpuSceneCache::MAX_SOFT_BRICKS * 16) as u64,
        )?;
        let sw_p2 = alloc(
            "BrickSoftP2_Shared",
            (GpuSceneCache::MAX_SOFT_BRICKS * 16) as u64,
        )?;
        for fb in slots.iter_mut() {
            let old = (
                std::mem::replace(&mut fb.brick_vis_pass1_buf, Arc::clone(&hw_p1)),
                std::mem::replace(&mut fb.brick_vis_pass2_buf, Arc::clone(&hw_p2)),
                std::mem::replace(&mut fb.brick_soft_pass1_buf, Arc::clone(&sw_p1)),
                std::mem::replace(&mut fb.brick_soft_pass2_buf, Arc::clone(&sw_p2)),
            );
            deletions.push(retire_tl, old);
            fb.brick_outputs_allocated = true;
        }
        Ok(())
    }

    /// Allocate `MAX_FRAMES_IN_FLIGHT` slots sharing one set of purely `GpuOnly`
    /// persistent visibility output & light-grid buffers.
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
                (INITIAL_DIRTY_PATCHES * std::mem::size_of::<GpuInstancePatch>()) as u64,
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
                (INITIAL_SKIN_MATRICES * std::mem::size_of::<[[f32; 4]; 4]>()) as u64,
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
            cluster_vis_pass1_buf: Arc::clone(&shared.cluster_vis_pass1_buf),
            cluster_vis_pass2_buf: Arc::clone(&shared.cluster_vis_pass2_buf),
            cluster_soft_tri_pass1_buf: Arc::clone(&shared.cluster_soft_tri_pass1_buf),
            cluster_soft_tri_pass2_buf: Arc::clone(&shared.cluster_soft_tri_pass2_buf),
            brick_vis_pass1_buf: Arc::clone(&shared.brick_dummy_buf),
            brick_vis_pass2_buf: Arc::clone(&shared.brick_dummy_buf),
            brick_soft_pass1_buf: Arc::clone(&shared.brick_dummy_buf),
            brick_soft_pass2_buf: Arc::clone(&shared.brick_dummy_buf),
            brick_outputs_allocated: false,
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

/// Purely GPU-only persistent per-frame output buffers shared across frame slots.
/// Safe because `RhiThread` serializes each frame's root Graphics/AsyncCompute
/// batches behind `last_submitted_tl` on `graphics_timeline`.
pub(super) struct SharedGpuScratch {
    world_light_grid: Arc<GpuBuffer>,
    light_grid_buf: Arc<GpuBuffer>,
    visible_main_buf: Arc<GpuBuffer>,
    visible_pass2_buf: Arc<GpuBuffer>,
    cluster_vis_pass1_buf: Arc<GpuBuffer>,
    cluster_vis_pass2_buf: Arc<GpuBuffer>,
    cluster_soft_tri_pass1_buf: Arc<GpuBuffer>,
    cluster_soft_tri_pass2_buf: Arc<GpuBuffer>,
    brick_dummy_buf: Arc<GpuBuffer>,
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
            brick_dummy_buf: alloc(
                MemoryClass::Visibility,
                "BrickQueueDummy_Shared",
                64,
                Usage::STORAGE_BUFFER,
            )?,
        })
    }
}
