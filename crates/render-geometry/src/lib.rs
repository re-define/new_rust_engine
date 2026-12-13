//! Visibility systems. The two phases share culling and raster policies.
//! Hardware and software write Vis64. Each Hi-Z level consumes that result.
mod culling;
mod push;
mod raster;
mod schedule;

use RdgBufferUsage::*;
use anyhow::Result;
use ash::vk;
use engine_render_core::{
    GpuCommand, GpuSceneCache, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderBlackboard,
    RenderContext, RenderSystem, cluster_args, gpu_scene::DynamicFrameBuffers,
};
use engine_rhi_vulkan::{GpuBuffer, MAX_FRAMES_IN_FLIGHT};
use push::*;
pub use schedule::{VisibilityStage, add_visibility_systems};

/// A visibility phase determines all draw lists, offsets and the bit encoded into Vis64.
#[derive(Clone, Copy, PartialEq)]
pub enum Phase {
    Main,
    Recovery,
}

struct RasterLists<'a> {
    visible: &'a GpuBuffer,
    indirect: &'a GpuBuffer,
    triangles: &'a GpuBuffer,
    bricks: &'a GpuBuffer,
    soft_triangles: &'a GpuBuffer,
    soft_bricks: &'a GpuBuffer,
    hw_words: [u32; 2],
    sw_words: [u32; 2],
    names: [&'static str; 3],
}

impl Phase {
    fn lists(self, fb: &DynamicFrameBuffers) -> RasterLists<'_> {
        use cluster_args::*;
        match self {
            Self::Main => RasterLists {
                visible: &fb.visible_main_buf,
                indirect: &fb.indirect_main_buf,
                triangles: &fb.cluster_vis_pass1_buf,
                bricks: &fb.brick_vis_pass1_buf,
                soft_triangles: &fb.cluster_soft_tri_pass1_buf,
                soft_bricks: &fb.brick_soft_pass1_buf,
                hw_words: [HW_TRI_PASS1, HW_BRICK_PASS1],
                sw_words: [SW_TRI_PASS1, SW_BRICK_PASS1],
                names: [
                    "VisibilityGeometryPass1",
                    "ClusterSoftRastPass1",
                    "BrickSoftRastPass1",
                ],
            },
            Self::Recovery => RasterLists {
                visible: &fb.visible_pass2_buf,
                indirect: &fb.indirect_pass2_buf,
                triangles: &fb.cluster_vis_pass2_buf,
                bricks: &fb.brick_vis_pass2_buf,
                soft_triangles: &fb.cluster_soft_tri_pass2_buf,
                soft_bricks: &fb.brick_soft_pass2_buf,
                hw_words: [HW_TRI_PASS2, HW_BRICK_PASS2],
                sw_words: [SW_TRI_PASS2, SW_BRICK_PASS2],
                names: [
                    "VisibilityGeometryPass2_Recovered",
                    "ClusterSoftRastPass2_Recovered",
                    "BrickSoftRastPass2_Recovered",
                ],
            },
        }
    }
}

impl Phase {
    fn bit(self) -> u32 {
        u32::from(self == Self::Recovery)
    }
    fn choose<T>(self, main: T, recovery: T) -> T {
        match self {
            Self::Main => main,
            Self::Recovery => recovery,
        }
    }
}

struct Geometry<'a> {
    scene: &'a GpuSceneCache,
    fb: &'a DynamicFrameBuffers,
    gpu: &'a mut GpuSystemGraph,
}
enum Dispatch {
    Direct([u32; 3]),
    /// Offset in words in the phase's cluster argument buffer.
    Indirect(u32),
}
use Dispatch::*;
impl Geometry<'_> {
    fn emit<'a>(
        &mut self,
        name: &'static str,
        pipeline: vk::Pipeline,
        pc: impl bytemuck::Pod,
        dispatch: Dispatch,
        accesses: impl IntoIterator<Item = (&'a GpuBuffer, RdgBufferUsage)>,
    ) {
        let buffers = accesses
            .into_iter()
            .map(|(b, u)| (self.gpu.track_buffer(b.handle), u))
            .collect();
        let push_constants = bytemuck::bytes_of(&pc).to_vec();
        let command = match dispatch {
            Direct(groups) => GpuCommand::Compute {
                pipeline,
                push_constants,
                groups,
            },
            Indirect(word) => GpuCommand::ComputeIndirect {
                pipeline,
                push_constants,
                args_buffer: self.gpu.track_buffer(self.fb.cluster_args_buf.handle),
                args_offset: u64::from(word) * 4,
            },
        };
        self.gpu
            .add_system(name, RdgQueue::Graphics, vec![], buffers, command, false);
    }

    fn patches(&mut self) {
        let scene = self.scene;
        let pc = ScatterPush {
            patches_bda: self.fb.dirty_patches_buf.device_address,
            instances_bda: scene.instances_gpu_buf.device_address,
            patch_count: scene.dirty_patch_count,
            max_instances: GpuSceneCache::MAX_INSTANCES as u32,
        };
        self.emit(
            "GpuSceneDirtyScatterPass",
            scene.pipelines.gpu_scene_scatter,
            pc,
            Direct([pc.patch_count.div_ceil(64), 1, 1]),
            [
                (&self.fb.dirty_patches_buf, ComputeStorageRead),
                (&scene.instances_gpu_buf, ComputeStorageWrite),
            ],
        );
        let id = self.gpu.track_buffer(scene.instances_gpu_buf.handle);
        self.gpu.mark_external_buffer_output(id);
    }
    fn clear(&mut self) {
        let fb = self.fb;
        for (name, buffer) in [
            ("ClearVisBuffer64", &self.scene.targets.vis64_buf),
            ("ClearBrickDepthBucketsBuf", &fb.brick_depth_buckets_buf),
            ("ClearGpuFeedbackBuf", &fb.feedback_buf),
            ("ClearClusterArgsBuf", &fb.cluster_args_buf),
            ("ClearVsmWantedBuf", &fb.vsm_wanted_buf),
            ("ClearGeomFeedbackBuf", &fb.geom_feedback_buf),
            ("ClearGeomUsedBitsBuf", &fb.geom_page_used_bits_buf),
        ] {
            let id = self.gpu.track_buffer(buffer.handle);
            self.gpu.fill_buffer(name, id, 0);
        }
    }

    fn prefix(&mut self, phase: Phase) {
        let buckets = &self.fb.brick_depth_buckets_buf;
        let pc = DepthPrefixPush {
            depth_buckets_bda: buckets.device_address,
            base_block: phase.bit() * 2,
            _pad0: 0,
        };
        self.emit(
            phase.choose("BrickDepthPrefixPass1", "BrickDepthPrefixPass2"),
            self.scene.pipelines.brick_depth_prefix,
            pc,
            Direct([2, 1, 1]),
            [(buckets, ComputeStorageReadWrite)],
        );
    }
    fn scatter(&mut self, phase: Phase, hw: bool) {
        let fb = self.fb;
        let lists = phase.lists(fb);
        let (name, src, dst, word, limit) = if hw {
            (
                phase.choose("BrickDepthScatterHW_Pass1", "BrickDepthScatterHW_Pass2"),
                &fb.brick_vis_unsorted_buf,
                lists.bricks,
                phase.choose(
                    cluster_args::HW_BRICK_SCATTER_P1,
                    cluster_args::HW_BRICK_SCATTER_P2,
                ),
                GpuSceneCache::MAX_BRICK_JOBS,
            )
        } else {
            (
                phase.choose("BrickDepthScatterSW_Pass1", "BrickDepthScatterSW_Pass2"),
                &fb.brick_soft_unsorted_buf,
                lists.soft_bricks,
                lists.sw_words[1],
                GpuSceneCache::MAX_SOFT_BRICKS,
            )
        };
        let pc = DepthScatterPush {
            in_unsorted_bda: src.device_address,
            out_sorted_bda: dst.device_address,
            depth_buckets_bda: fb.brick_depth_buckets_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: word + 3,
            bucket_block: phase.bit() * 2 + u32::from(hw),
            max_items: limit as u32,
            _pad0: 0,
        };
        self.emit(
            name,
            self.scene.pipelines.brick_depth_scatter,
            pc,
            Indirect(word),
            [
                (src, ComputeStorageRead),
                (dst, ComputeStorageWrite),
                (&fb.brick_depth_buckets_buf, ComputeAtomicOverlap),
                (&fb.cluster_args_buf, ComputeStorageRead),
            ],
        );
    }
}
