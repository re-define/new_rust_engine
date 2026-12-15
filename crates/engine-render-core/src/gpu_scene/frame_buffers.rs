//! Frame-slot resources. Names include the slot to distinguish in-flight copies.
use super::GpuSceneCache;
use crate::{
    cluster_args,
    geometry_streaming::GeometryStreamingSystem,
    snapshot::{
        GpuAtmosphereParams, GpuCamera, GpuFeedbackPacket, GpuInstancePatch, GpuLight,
        GpuPrevModel, GpuVisFrameDesc, GpuVsmFrame,
    },
};
use anyhow::Result;
use ash::vk::BufferUsageFlags as Usage;
use engine_assets::GpuWorldSurfaceParams;
use engine_rhi_vulkan::{GpuBuffer, VulkanDevice};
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
    pub camera_buf: GpuBuffer,
    /// Host-visible sparse dirty instance patch upload buffer (`GpuInstancePatch[]`) scattered into `instances_gpu_buf`!
    pub dirty_patches_buf: GpuBuffer,
    /// Dynamic-only previous-frame affine transforms (`GpuPrevModel[]`, allocated ONLY for moving entities!)
    pub prev_models_buf: GpuBuffer,
    /// Per-frame-slot `GpuOnly` Skinning Matrix Bank (`Mat4[MAX_SKIN_MATRICES]`, DMA'd via Dedicated Transfer Queue!)
    pub skins_gpu_buf: GpuBuffer,
    pub lights_buf: GpuBuffer,
    /// GPU-driven indirect draw commands populated atomically by Two-Pass `cull_frustum.slang`.
    pub draw_groups_buf: GpuBuffer,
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
    pub dag_indices_buf: GpuBuffer,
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
    /// Indirect dispatches and traversal counters, indexed by `cluster_args`.
    pub cluster_args_buf: GpuBuffer,
    /// Host-visible DMA readback mirror copied once per frame & read on retired slot `N - 2`.
    pub cluster_args_readback_buf: GpuBuffer,
}

impl DynamicFrameBuffers {
    pub(super) fn new(device: &Arc<VulkanDevice>, slot: usize) -> Result<Self> {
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
        let indirect_usage = Usage::STORAGE_BUFFER | Usage::INDIRECT_BUFFER;
        let vis_bytes = (GpuSceneCache::MAX_INSTANCES * std::mem::size_of::<u32>()) as u64;
        let draw_bytes =
            vis_bytes + (super::batches::WIDE_SLOTS * std::mem::size_of::<u32>()) as u64;
        let ind_bytes =
            (GpuSceneCache::MAX_BATCHES * std::mem::size_of::<DrawIndexedIndirectCmd>()) as u64;
        Ok(Self {
            feedback_frame_id: None,
            camera_buf: buffer(
                MemoryClass::Frame,
                "CamBuf",
                std::mem::size_of::<GpuCamera>() as u64,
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
            lights_buf: buffer(
                MemoryClass::Frame,
                "LightBuf",
                (GpuSceneCache::MAX_LIGHTS * std::mem::size_of::<GpuLight>()) as u64,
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
            indirect_main_buf: buffer(
                MemoryClass::Visibility,
                "IndirectMain",
                ind_bytes,
                indirect_usage,
                MemoryLocation::CpuToGpu,
            )?,
            indirect_pass2_buf: buffer(
                MemoryClass::Visibility,
                "IndirectPass2",
                ind_bytes,
                indirect_usage,
                MemoryLocation::CpuToGpu,
            )?,
            indirect_near_buf: buffer(
                MemoryClass::Shadow,
                "IndirectNear",
                ind_bytes,
                indirect_usage,
                MemoryLocation::CpuToGpu,
            )?,
            indirect_far_buf: buffer(
                MemoryClass::Shadow,
                "IndirectFar",
                ind_bytes,
                indirect_usage,
                MemoryLocation::CpuToGpu,
            )?,
            visible_main_buf: buffer(
                MemoryClass::Visibility,
                "VisibleMain",
                draw_bytes,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            visible_pass2_buf: buffer(
                MemoryClass::Visibility,
                "VisiblePass2",
                draw_bytes,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            visible_near_buf: buffer(
                MemoryClass::Shadow,
                "VisibleNear",
                draw_bytes * crate::layout::VSM_PAGE_WIDTHS.len() as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            visible_far_buf: buffer(
                MemoryClass::Shadow,
                "VisibleFar",
                draw_bytes,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            deferred_occ_buf: buffer(
                MemoryClass::Visibility,
                "DeferredOcc",
                vis_bytes,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            vsm_frame_buf: buffer(
                MemoryClass::Shadow,
                "VsmFrame",
                (std::mem::size_of::<GpuVsmFrame>()
                    + GeometryStreamingSystem::MAX_REGISTERED_ASSETS * 4) as u64,
                usage,
                MemoryLocation::CpuToGpu,
            )?,
            vsm_wanted_buf: buffer(
                MemoryClass::Shadow,
                "VsmWanted",
                // 64 virtual pages per level followed by fallback receiver tiles.
                crate::layout::VSM_PAGE_WIDTHS.len() as u64 * 8
                    + u64::from(crate::layout::FAR_RECEIVER_SIDE).pow(2) / 8,
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?,
            vsm_dynamic_mask_buf: buffer(
                MemoryClass::Shadow,
                "VsmCasterState",
                40 + 320 * 8,
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?,
            light_grid_buf: buffer(
                MemoryClass::Frame,
                "ClusteredLightGrid",
                u64::from(
                    crate::layout::LIGHT_GRID.into_iter().product::<u32>()
                        * crate::layout::LIGHT_CELL_WORDS
                        + crate::layout::GLOBAL_LIGHT_WORDS,
                ) * 4,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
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
            bvh_nodes_a_buf: buffer(
                MemoryClass::Visibility,
                "BvhNodesA",
                (GpuSceneCache::MAX_BVH_QUEUE * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            bvh_nodes_b_buf: buffer(
                MemoryClass::Visibility,
                "BvhNodesB",
                (GpuSceneCache::MAX_BVH_QUEUE * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            bvh_deferred_buf: buffer(
                MemoryClass::Visibility,
                "BvhDeferred",
                (GpuSceneCache::MAX_BVH_QUEUE * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            cluster_candidates_buf: buffer(
                MemoryClass::Visibility,
                "ClusterCandidates",
                (GpuSceneCache::MAX_CLUSTERS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            cluster_deferred_buf: buffer(
                MemoryClass::Visibility,
                "ClusterDeferred",
                (GpuSceneCache::MAX_CLUSTERS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            cluster_vis_pass1_buf: buffer(
                MemoryClass::Visibility,
                "ClusterVisP1",
                (GpuSceneCache::MAX_VISIBLE_TRIS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            cluster_vis_pass2_buf: buffer(
                MemoryClass::Visibility,
                "ClusterVisP2",
                (GpuSceneCache::MAX_VISIBLE_TRIS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            cluster_soft_tri_pass1_buf: buffer(
                MemoryClass::Visibility,
                "ClusterSoftTriP1",
                (GpuSceneCache::MAX_VISIBLE_TRIS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            cluster_soft_tri_pass2_buf: buffer(
                MemoryClass::Visibility,
                "ClusterSoftTriP2",
                (GpuSceneCache::MAX_VISIBLE_TRIS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            brick_vis_unsorted_buf: buffer(
                MemoryClass::Visibility,
                "BrickVisUnsorted",
                (GpuSceneCache::MAX_BRICK_JOBS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            brick_vis_pass1_buf: buffer(
                MemoryClass::Visibility,
                "BrickVisP1",
                (GpuSceneCache::MAX_BRICK_JOBS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            brick_vis_pass2_buf: buffer(
                MemoryClass::Visibility,
                "BrickVisP2",
                (GpuSceneCache::MAX_BRICK_JOBS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            brick_soft_unsorted_buf: buffer(
                MemoryClass::Visibility,
                "BrickSoftUnsorted",
                (GpuSceneCache::MAX_SOFT_BRICKS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            brick_soft_pass1_buf: buffer(
                MemoryClass::Visibility,
                "BrickSoftP1",
                (GpuSceneCache::MAX_SOFT_BRICKS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            brick_soft_pass2_buf: buffer(
                MemoryClass::Visibility,
                "BrickSoftP2",
                (GpuSceneCache::MAX_SOFT_BRICKS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            brick_depth_buckets_buf: buffer(
                MemoryClass::Visibility,
                "BrickDepthBuckets",
                1024, // 4 blocks × 64 logarithmic depth buckets × 4 bytes
                Usage::STORAGE_BUFFER | Usage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?,
            shadow_near_clusters_buf: buffer(
                MemoryClass::Shadow,
                "ShadowNearClusters",
                (GpuSceneCache::MAX_SHADOW_CLUSTERS * GpuSceneCache::SHADOW_CLUSTER_BYTES) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            shadow_far_clusters_buf: buffer(
                MemoryClass::Shadow,
                "ShadowFarClusters",
                (GpuSceneCache::MAX_SHADOW_CLUSTERS * GpuSceneCache::SHADOW_CLUSTER_BYTES) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            shadow_near_bricks_buf: buffer(
                MemoryClass::Shadow,
                "ShadowNearBricks",
                (GpuSceneCache::MAX_SHADOW_BRICK_JOBS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            shadow_far_bricks_buf: buffer(
                MemoryClass::Shadow,
                "ShadowFarBricks",
                (GpuSceneCache::MAX_SHADOW_BRICK_JOBS * 16) as u64,
                Usage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?,
            mat_pixel_list_buf: buffer(
                MemoryClass::Frame,
                "MatPixelList",
                (GpuSceneCache::MAX_SHADED_PIXELS * 4) as u64,
                Usage::STORAGE_BUFFER,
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
                    std::mem::size_of::<GpuAtmosphereParams>() as u64,
                    usage,
                    MemoryLocation::CpuToGpu,
                )?;
                b.write_mapped(0, bytemuck::bytes_of(&GpuAtmosphereParams::default()))?;
                b
            },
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
