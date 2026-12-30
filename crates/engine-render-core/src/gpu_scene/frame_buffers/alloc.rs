//! Initial allocation of per-slot [`DynamicFrameBuffers`] and cross-slot [`SharedGpuScratch`].

use super::{DrawIndexedIndirectCmd, DynamicFrameBuffers};
use crate::{
    cluster_args,
    geometry_streaming::GeometryStreamingSystem,
    gpu_scene::{GpuSceneCache, batches},
    snapshot::{
        AtmosphereFrame, CameraPacket, GpuFeedbackPacket, GpuInstancePatch, GpuLight,
        GpuLightHistory, GpuPrevModel, GpuVisFrameDesc, GpuVsmFrame,
    },
};
use anyhow::Result;
use engine_assets::GpuWorldSurfaceParams;
use engine_rhi::BufferUsage as Usage;
use engine_rhi_vulkan::{
    GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation, VulkanDevice,
};
use std::sync::Arc;

/// Initial capacity for dynamic 2× growing `dirty_patches_buf` (`4,096 × 128 B = 512 KiB`).
const INITIAL_DIRTY_PATCHES: usize = 4_096;
/// Initial capacity for dynamic 2× growing `skins_gpu_buf` (`8,192 × 64 B = 512 KiB`).
const INITIAL_SKIN_MATRICES: usize = 8_192;

impl DynamicFrameBuffers {
    fn init_uniform<T: bytemuck::Pod>(
        device: &Arc<VulkanDevice>,
        slot: usize,
        name: &str,
        initial: &T,
    ) -> Result<GpuBuffer> {
        let mut buf = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Frame,
            &format!("{name}_{slot}"),
            std::mem::size_of::<T>() as u64,
            Usage::STORAGE_BUFFER | Usage::UNIFORM_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        buf.write_mapped(0, bytemuck::bytes_of(initial))?;
        Ok(buf)
    }

    /// Allocate `MAX_FRAMES_IN_FLIGHT` slots sharing one set of purely `GpuOnly`
    /// persistent visibility output & light-grid buffers.
    pub(in crate::gpu_scene) fn new_pair(
        device: &Arc<VulkanDevice>,
    ) -> Result<[Self; MAX_FRAMES_IN_FLIGHT]> {
        let shared = SharedGpuScratch::new(device)?;
        Ok([
            Self::new(device, 0, &shared)?,
            Self::new(device, 1, &shared)?,
        ])
    }

    fn new(device: &Arc<VulkanDevice>, slot: usize, shared: &SharedGpuScratch) -> Result<Self> {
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
        let readback_pair = |class, name: &str, bytes: u64, gpu_usage: Usage| -> Result<_> {
            let gpu = buffer(class, name, bytes, gpu_usage, MemoryLocation::GpuOnly)?;
            let mut host = buffer(
                MemoryClass::Readback,
                &format!("{name}Readback"),
                bytes,
                Usage::TRANSFER_DST,
                MemoryLocation::GpuToCpu,
            )?;
            host.write_mapped(0, &vec![0; bytes as usize])?;
            Ok((gpu, host))
        };
        let usage = Usage::STORAGE_BUFFER | Usage::UNIFORM_BUFFER;
        let indirect_usage = Usage::STORAGE_BUFFER | Usage::INDIRECT_BUFFER | Usage::TRANSFER_DST;
        let readback_gpu_usage = Usage::STORAGE_BUFFER | Usage::TRANSFER_DST | Usage::TRANSFER_SRC;
        let vis_bytes = (GpuSceneCache::MAX_INSTANCES * std::mem::size_of::<u32>()) as u64;
        let ind_bytes =
            (GpuSceneCache::MAX_BATCHES * std::mem::size_of::<DrawIndexedIndirectCmd>()) as u64;
        let (feedback_buf, feedback_readback_buf) = readback_pair(
            MemoryClass::Frame,
            "GpuFeedback",
            std::mem::size_of::<GpuFeedbackPacket>() as u64,
            readback_gpu_usage,
        )?;
        let (svt_feedback_buf, svt_feedback_readback_buf) = readback_pair(
            MemoryClass::Frame,
            "SvtFeedback",
            crate::paging::FEEDBACK_BYTES as u64,
            readback_gpu_usage,
        )?;
        let (geom_feedback_buf, geom_feedback_readback_buf) = readback_pair(
            MemoryClass::Frame,
            "GeomFeedback",
            crate::paging::FEEDBACK_BYTES as u64,
            readback_gpu_usage,
        )?;
        let (geom_page_used_bits_buf, geom_page_used_bits_readback_buf) = readback_pair(
            MemoryClass::Frame,
            "GeomPageUsedBits",
            (GeometryStreamingSystem::USED_BITS_WORDS * 4) as u64,
            readback_gpu_usage,
        )?;
        let (cluster_args_buf, cluster_args_readback_buf) = readback_pair(
            MemoryClass::Visibility,
            "ClusterArgs",
            cluster_args::BYTE_COUNT as u64,
            readback_gpu_usage | Usage::INDIRECT_BUFFER,
        )?;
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
                (batches::GROUP_COUNT * std::mem::size_of::<u32>()) as u64,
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
            feedback_buf,
            feedback_readback_buf,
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
            world_surface_buf: Self::init_uniform(
                device,
                slot,
                "WorldSurfaceParams",
                &GpuWorldSurfaceParams::default(),
            )?,
            atmosphere_buf: Self::init_uniform(
                device,
                slot,
                "AtmosphereParams",
                &AtmosphereFrame::default(),
            )?,
            stylized_buf: Self::init_uniform(
                device,
                slot,
                "StylizedParams",
                &crate::GpuStylizedParams::default(),
            )?,
            rvt_table_buf: Self::init_uniform(
                device,
                slot,
                "RvtVolumeTable",
                &crate::GpuRvtVolumeTable::default(),
            )?,
            rvt_stamps_buf: buffer(
                MemoryClass::Frame,
                "RvtStamps",
                (crate::layout::rvt::MAX_STAMPS as usize
                    * std::mem::size_of::<crate::GpuRvtStamp>()) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?,
            svt_feedback_buf,
            svt_feedback_readback_buf,
            geom_feedback_buf,
            geom_feedback_readback_buf,
            geom_page_used_bits_buf,
            geom_page_used_bits_readback_buf,
            cluster_args_buf,
            cluster_args_readback_buf,
        })
    }
}

/// Purely GPU-only persistent per-frame output buffers shared across frame slots.
/// Safe because `RhiThread` serializes each frame's root Graphics/AsyncCompute
/// batches behind `last_submitted_tl` on `graphics_timeline`.
struct SharedGpuScratch {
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
        let draw_bytes = vis_bytes + (batches::WIDE_SLOTS * std::mem::size_of::<u32>()) as u64;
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
