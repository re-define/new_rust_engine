//! Visibility systems. The two phases share culling and raster policies.
//! Hardware and software write Vis64. Each Hi-Z level consumes that result.
mod culling;
mod pipelines;
mod push;
mod raster;
mod schedule;
mod tessellation;

use RdgBufferUsage::*;
use anyhow::Result;
use engine_render_core::{
    BufferKey, BufferRef, ComputeBuffer, DispatchSize, GpuCommand, GpuSceneCache, GpuSystemGraph,
    RdgBufferId, RdgBufferUsage, RdgQueue, RenderBlackboard, RenderContext, RenderSystem, buf,
    cluster_args, gpu_scene::DynamicFrameBuffers,
};
use engine_rhi::{
    ClearValue, DynamicAttachmentDesc, DynamicRenderingPassDesc, Extent2D, Format, ImageLayout,
    LoadOp, Offset2D, PipelineHandle, Rect2D, StoreOp,
};
use push::*;
pub use schedule::add_visibility_systems;

/// A visibility phase determines all draw lists, offsets and the bit encoded into Vis64.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Phase {
    Main,
    Recovery,
}

struct RasterLists {
    visible: BufferRef,
    indirect: BufferRef,
    triangles: BufferRef,
    bricks: BufferRef,
    soft_triangles: BufferRef,
    soft_bricks: BufferRef,
    hw_words: [u32; 2],
    sw_words: [u32; 2],
    names: [&'static str; 3],
}

impl Phase {
    fn lists(self, fb: &DynamicFrameBuffers) -> RasterLists {
        use cluster_args::*;
        match self {
            Self::Main => RasterLists {
                visible: BufferRef::from(&fb.visible_main_buf),
                indirect: BufferRef::from(&fb.indirect_main_buf),
                triangles: BufferRef::from(&fb.cluster_vis_pass1_buf),
                bricks: BufferRef::from(&fb.brick_vis_pass1_buf),
                soft_triangles: BufferRef::from(&fb.cluster_soft_tri_pass1_buf),
                soft_bricks: BufferRef::from(&fb.brick_soft_pass1_buf),
                hw_words: [HW_TRI_PASS1, HW_BRICK_PASS1],
                sw_words: [SW_TRI_PASS1, SW_BRICK_PASS1],
                names: [
                    "VisibilityGeometryPass1",
                    "ClusterSoftRastPass1",
                    "BrickSoftRastPass1",
                ],
            },
            Self::Recovery => RasterLists {
                visible: BufferRef::from(&fb.visible_pass2_buf),
                indirect: BufferRef::from(&fb.indirect_pass2_buf),
                triangles: BufferRef::from(&fb.cluster_vis_pass2_buf),
                bricks: BufferRef::from(&fb.brick_vis_pass2_buf),
                soft_triangles: BufferRef::from(&fb.cluster_soft_tri_pass2_buf),
                soft_bricks: BufferRef::from(&fb.brick_soft_pass2_buf),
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
    env: &'a RenderContext<'a>,
    scene: &'a GpuSceneCache,
    fb: &'a DynamicFrameBuffers,
    pipes: std::sync::Arc<pipelines::GeometryPipelines>,
    gpu: &'a mut GpuSystemGraph,
    audit: bool,
}
enum Dispatch {
    Direct([u32; 3]),
    /// Offset in words in the phase's cluster argument buffer.
    Indirect(u32),
}
use Dispatch::*;
impl Geometry<'_> {
    fn compute_camera_read(&mut self) -> (RdgBufferId, RdgBufferUsage) {
        (
            self.gpu.track_buffer(self.fb.camera_buf.handle),
            ComputeStorageRead,
        )
    }

    fn transient<T: 'static>(&mut self, key: BufferKey<T>, count: u64) -> Result<ComputeBuffer> {
        self.env.transient_buffer_typed(self.gpu, key, count)
    }

    fn emit(
        &mut self,
        name: &'static str,
        pipeline: PipelineHandle,
        pc: impl bytemuck::Pod,
        dispatch: Dispatch,
        accesses: impl IntoIterator<Item = (impl Into<BufferRef>, RdgBufferUsage)>,
    ) {
        let buffers = accesses
            .into_iter()
            .map(|(b, u)| (self.gpu.track_buffer(b.into().handle), u))
            .collect();
        self.emit_raw(name, pipeline, pc, dispatch, vec![], buffers);
    }

    fn emit_ids(
        &mut self,
        name: &'static str,
        pipeline: PipelineHandle,
        pc: impl bytemuck::Pod,
        dispatch: Dispatch,
        buffers: Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        self.emit_raw(name, pipeline, pc, dispatch, vec![], buffers);
    }

    fn emit_raw(
        &mut self,
        name: &'static str,
        pipeline: PipelineHandle,
        pc: impl bytemuck::Pod,
        dispatch: Dispatch,
        images: Vec<engine_render_core::RdgImageAccess>,
        buffers: Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        let size = match dispatch {
            Direct(groups) => DispatchSize::Groups(groups),
            Indirect(word) => DispatchSize::Indirect {
                args_buffer: self.gpu.track_buffer(self.fb.cluster_args_buf.handle),
                args_offset: u64::from(word) * 4,
            },
        };
        let command = size.command(pipeline, &pc, false);
        self.gpu
            .add_system(name, RdgQueue::Graphics, images, buffers, command, false);
    }

    fn patches(&mut self) {
        let scene = self.scene;
        let pc = ScatterPush {
            patches_bda: self.fb.dirty_patches_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            patch_count: scene.world.dirty_patch_count,
            max_instances: GpuSceneCache::MAX_INSTANCES as u32,
        };
        self.emit(
            "GpuSceneDirtyScatterPass",
            self.pipes.gpu_scene_scatter,
            pc,
            Direct([pc.patch_count.div_ceil(64), 1, 1]),
            [
                (&self.fb.dirty_patches_buf, ComputeStorageRead),
                (&scene.world.instances_gpu_buf, ComputeStorageWrite),
            ],
        );
        let id = self.gpu.track_buffer(scene.world.instances_gpu_buf.handle);
        self.gpu.mark_external_buffer_output(id);
    }
    fn clear(&mut self) {
        let fb = self.fb;
        for (name, buffer) in [
            ("ClearVisBuffer64", &self.scene.viewport.targets.vis64_buf),
            ("ClearGpuFeedbackBuf", &fb.feedback_buf),
            ("ClearClusterArgsBuf", &fb.cluster_args_buf),
            ("ClearGeomFeedbackBuf", &fb.geom_feedback_buf),
            ("ClearGeomUsedBitsBuf", &fb.geom_page_used_bits_buf),
        ] {
            let id = self.gpu.track_buffer(buffer.handle);
            self.gpu.fill_buffer(name, id, 0);
        }
        if self.scene.has_voxel_bricks() {
            let id = self.gpu.track_buffer(fb.brick_depth_buckets_buf.handle);
            self.gpu.fill_buffer("ClearBrickDepthBucketsBuf", id, 0);
        }
        // Reset the primary visibility `GpuOnly` indirect draw argument buffers directly on GPU
        // from the cached template (`indirect_near/far_buf` are owned and reset by `render-shadow`).
        if !self.scene.world.draw_batches.is_empty() {
            let byte_len = (self.scene.world.draw_batches.len()
                * std::mem::size_of::<engine_render_core::gpu_scene::DrawIndexedIndirectCmd>())
                as u64;
            let tmpl = self.gpu.track_buffer(fb.indirect_template_buf.handle);
            for (name, dst) in [
                ("ResetIndirectMain", &fb.indirect_main_buf),
                ("ResetIndirectPass2", &fb.indirect_pass2_buf),
            ] {
                let dst_id = self.gpu.track_buffer(dst.handle);
                self.gpu.copy_buffer(name, tmpl, dst_id, byte_len);
            }
        }
    }

    fn prefix(&mut self, phase: Phase) -> Result<()> {
        let brick_pipes = pipelines::BrickPipelines::get(self.env)?;
        let buckets = &self.fb.brick_depth_buckets_buf;
        let pc = DepthPrefixPush {
            depth_buckets_bda: buckets.device_address,
            base_block: phase.bit() * 2,
            _pad0: 0,
        };
        self.emit(
            phase.choose("BrickDepthPrefixPass1", "BrickDepthPrefixPass2"),
            brick_pipes.brick_depth_prefix,
            pc,
            Direct([2, 1, 1]),
            [(buckets, ComputeStorageReadWrite)],
        );
        Ok(())
    }
    fn scatter(&mut self, phase: Phase, hw: bool) -> Result<()> {
        let brick_pipes = pipelines::BrickPipelines::get(self.env)?;
        let fb = self.fb;
        let lists = phase.lists(fb);
        let (name, src, dst, word, limit) = if hw {
            (
                phase.choose("BrickDepthScatterHW_Pass1", "BrickDepthScatterHW_Pass2"),
                self.transient(
                    buf::VIS_BRICK_VIS_UNSORTED,
                    GpuSceneCache::MAX_BRICK_JOBS as u64,
                )?,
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
                self.transient(
                    buf::VIS_BRICK_SOFT_UNSORTED,
                    GpuSceneCache::MAX_SOFT_BRICKS as u64,
                )?,
                lists.soft_bricks,
                lists.sw_words[1],
                GpuSceneCache::MAX_SOFT_BRICKS,
            )
        };
        let pc = DepthScatterPush {
            in_unsorted_bda: src.address,
            out_sorted_bda: dst.device_address,
            depth_buckets_bda: fb.brick_depth_buckets_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: word + 3,
            bucket_block: phase.bit() * 2 + u32::from(hw),
            max_items: limit as u32,
            _pad0: 0,
        };
        let buffers = vec![
            (src.id, ComputeStorageRead),
            (self.gpu.track_buffer(dst.handle), ComputeStorageWrite),
            (
                self.gpu.track_buffer(fb.brick_depth_buckets_buf.handle),
                ComputeAtomicOverlap,
            ),
            (
                self.gpu.track_buffer(fb.cluster_args_buf.handle),
                ComputeStorageRead,
            ),
        ];
        self.emit_ids(
            name,
            brick_pipes.brick_depth_scatter,
            pc,
            Indirect(word),
            buffers,
        );
        Ok(())
    }
}
