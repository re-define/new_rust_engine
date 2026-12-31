//! Runtime Virtual Texture GPU Tile Baker (`RvtBakeStage`).
//!
//! Zero-overhead when no RVT tiles are pending bake (`is_enabled == false`).
//! Batches up to 32 tiles (`8×4` grid on the `1088×544` shared scratch MRT) into:
//! 1. `RvtRasterTiles` (`GraphicsSecondary`): 1 DynamicRendering pass clearing the active grid
//!    once and setting per-tile viewport/scissor rects for all overlapping `MAT_FLAG_RVT_WRITER`
//!    meshes (replacing up to 32 separate render passes & MRT layout transitions).
//! 2. `RvtFinalizeTiles` (`Compute`): 1 `[17, 17, batch_len]` dispatch compositing world-space
//!    `GpuRvtStamp` overlays (only on CPU-culled overlapping tiles) into persistent physical atlases.

use crate::pipelines::{RVT_COLOR_FORMATS, RvtPipelines, shaders};
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_assets::SVT_TILE_STRIDE as RVT_TILE_PX;
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem, RvtScheduledBake, RvtScratchTargets,
    RvtWriterDraw, assert_push_abi,
};
use engine_rhi::{
    BufferHandle, ClearValue, DynamicAttachmentDesc, DynamicRenderingPassDesc, Extent2D, Format,
    ImageLayout, IndexType, LoadOp, Offset2D, Rect2D, RenderEncoder, StoreOp,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct RvtRasterPush {
    vis_frame_bda: u64,
    tile_bounds: [f32; 4],
    height_bounds: [f32; 2],
    instance_idx: u32,
    pad0: u32,
}
assert_push_abi!(RvtRasterPush =>
    shaders::RVT_BAKE_VERT_PUSH_BYTES,
    shaders::RVT_BAKE_FRAG_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct RvtFinalizeBatchPush {
    stamps_bda: u64,
    jobs_bda: u64,
    scratch_color_slot: u32,
    scratch_normal_slot: u32,
    scratch_height_slot: u32,
    job_offset: u32,
}
assert_push_abi!(RvtFinalizeBatchPush => shaders::RVT_FINALIZE_COMP_PUSH_BYTES);

pub(crate) struct RvtBakeStage;

// Rasterization starts again at the top-left of the scratch image for each
// batch. The finalize shader indexes a single job table for the entire frame.
struct BakeBatch<'a> {
    tiles: &'a [RvtScheduledBake],
    job_offset: u32,
    extent: Extent2D,
}

fn bake_batches(bakes: &[RvtScheduledBake]) -> impl ExactSizeIterator<Item = BakeBatch<'_>> {
    debug_assert!(bakes.len() <= RvtScratchTargets::MAX_PENDING_JOBS);
    bakes
        .chunks(RvtScratchTargets::MAX_BATCH_TILES)
        .enumerate()
        .map(|(i, tiles)| {
            let count = tiles.len() as u32;
            BakeBatch {
                tiles,
                job_offset: (i * RvtScratchTargets::MAX_BATCH_TILES) as u32,
                extent: Extent2D {
                    width: count.min(RvtScratchTargets::GRID_COLS) * RVT_TILE_PX,
                    height: count.div_ceil(RvtScratchTargets::GRID_COLS) * RVT_TILE_PX,
                },
            }
        })
}

struct TileDraw {
    viewport: Option<Rect2D>,
    indices: Option<(BufferHandle, IndexType)>,
    push: RvtRasterPush,
    index_count: u32,
}

struct RvtBakeContext<'a> {
    env: &'a RenderContext<'a>,
    pipes: &'a RvtPipelines,
    scratch: &'a RvtScratchTargets,
    scratch_write: [RdgImageAccess; 4],
    scratch_read: [RdgImageAccess; 3],
    jobs_buf: RdgBufferId,
    stamps_buf: RdgBufferId,
}

impl RenderSystem for RvtBakeStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.gpu_scene.world.rvt.has_pending_bakes()
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        _bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = env.gpu_scene;
        let bakes = scene.world.rvt.pending_bakes();
        debug_assert!(!bakes.is_empty());
        let scratch = scene
            .world
            .rvt
            .scratch()
            .expect("enabled RVT bake has scratch targets");
        let [sc_col, sc_nrm, sc_hgt, sc_dep] = scene
            .world
            .rvt
            .track_scratch_images(rdg)
            .expect("enabled RVT bake tracks all scratch targets");
        let pipes = RvtPipelines::get(env)?;
        let fb = env.frame_buffers();
        let ctx = RvtBakeContext {
            env,
            pipes: &pipes,
            scratch,
            scratch_write: [
                RdgImageAccess::all(sc_col, RdgUsage::ColorAttachmentWrite),
                RdgImageAccess::all(sc_nrm, RdgUsage::ColorAttachmentWrite),
                RdgImageAccess::all(sc_hgt, RdgUsage::ColorAttachmentWrite),
                RdgImageAccess::all(sc_dep, RdgUsage::DepthAttachmentWrite),
            ],
            scratch_read: [sc_col, sc_nrm, sc_hgt]
                .map(|id| RdgImageAccess::all(id, RdgUsage::ShaderSampledRead)),
            jobs_buf: rdg.track_buffer(scratch.finalize_jobs_buf.handle),
            stamps_buf: rdg.track_buffer(fb.rvt_stamps_buf.handle),
        };
        let raster_reads = ctx.raster_reads(rdg);
        let batches = bake_batches(bakes);
        let reads = std::iter::repeat_n(raster_reads, batches.len());
        for (batch, reads) in batches.zip(reads) {
            ctx.record_raster_batch(rdg, &batch, reads)?;
            ctx.record_finalize_batch(rdg, &batch);
        }
        Ok(())
    }
}

impl RvtBakeContext<'_> {
    fn raster_reads(&self, rdg: &mut GpuSystemGraph) -> Vec<(RdgBufferId, RdgBufferUsage)> {
        let scene = self.env.gpu_scene;
        let fb = self.env.frame_buffers();
        let mut reads = Vec::with_capacity(8 + scene.pooled_program_count());
        reads.extend(
            [
                fb.vis_frame_buf.handle,
                fb.camera_buf.handle,
                fb.world_surface_buf.handle,
                scene.world.instances_gpu_buf.handle,
                scene.world.mesh_table_buf.handle,
            ]
            .map(|handle| {
                (
                    rdg.track_buffer(handle),
                    RdgBufferUsage::GraphicsStorageRead,
                )
            }),
        );
        scene.material_reads(rdg, &mut reads);
        reads
    }

    fn record_raster_batch(
        &self,
        rdg: &mut GpuSystemGraph,
        batch: &BakeBatch<'_>,
        reads: Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> Result<()> {
        let vis_frame_bda = self.env.frame_buffers().vis_frame_buf.device_address;
        let writers = self.env.gpu_scene.world.rvt.writers();
        let rec = self.env.begin_color_secondary(
            0,
            &RVT_COLOR_FORMATS,
            Format::D32Sfloat,
            batch.extent,
        )?;
        rec.bind_graphics_pipeline(self.pipes.rvt_raster);
        batch.for_each_draw(vis_frame_bda, writers, |draw| {
            if let Some(rect) = draw.viewport {
                rec.set_viewport_scissor(rect);
            }
            rec.push_constants(&draw.push);
            if let Some((buffer, index_type)) = draw.indices {
                rec.bind_index_buffer(buffer, 0, index_type);
            }
            rec.draw_indexed(draw.index_count, 1, 0, 0, 0);
        });
        let secondary_cmd = rec.finish()?;

        rdg.add_system(
            "RvtRasterTiles",
            RdgQueue::Graphics,
            self.scratch_write.to_vec(),
            reads,
            GpuCommand::GraphicsSecondary {
                rendering: scratch_attachments(self.scratch, batch.extent),
                secondary_cmds: vec![secondary_cmd],
            },
            false,
        );
        Ok(())
    }

    fn record_finalize_batch(&self, rdg: &mut GpuSystemGraph, batch: &BakeBatch<'_>) {
        let scene = self.env.gpu_scene;
        let mut fin_imgs = Vec::with_capacity(6);
        fin_imgs.extend_from_slice(&self.scratch_read);
        let mut vol_mask = 0u32;
        let mut any_stamps = false;
        for bake in batch.tiles {
            let bit = 1u32 << bake.volume_idx;
            if (vol_mask & bit) == 0 {
                vol_mask |= bit;
                scene
                    .world
                    .rvt
                    .track_volume_write_images(bake.volume_idx, rdg, &mut fin_imgs);
            }
            any_stamps |= bake.stamp_count > 0;
        }
        let mut fin_bufs = Vec::with_capacity(if any_stamps { 2 } else { 1 });
        fin_bufs.push((self.jobs_buf, RdgBufferUsage::ComputeStorageRead));
        if any_stamps {
            fin_bufs.push((self.stamps_buf, RdgBufferUsage::ComputeStorageRead));
        }
        let fin_pc = RvtFinalizeBatchPush {
            stamps_bda: if any_stamps {
                self.env.frame_buffers().rvt_stamps_buf.device_address
            } else {
                0
            },
            jobs_bda: self.scratch.finalize_jobs_buf.device_address,
            scratch_color_slot: self.scratch.color_sampled_slot,
            scratch_normal_slot: self.scratch.normal_sampled_slot,
            scratch_height_slot: self.scratch.height_sampled_slot,
            job_offset: batch.job_offset,
        };
        rdg.add_system(
            "RvtFinalizeTiles",
            RdgQueue::Graphics,
            fin_imgs,
            fin_bufs,
            GpuCommand::compute(
                self.pipes.rvt_finalize,
                &fin_pc,
                [
                    RVT_TILE_PX.div_ceil(8),
                    RVT_TILE_PX.div_ceil(8),
                    batch.tiles.len() as u32,
                ],
            ),
            false,
        );
    }
}

impl BakeBatch<'_> {
    fn for_each_draw(
        &self,
        vis_frame_bda: u64,
        writers: &[RvtWriterDraw],
        mut emit: impl FnMut(TileDraw),
    ) {
        // The index binding persists across viewport changes in this secondary
        // command buffer. Start fresh for the next batch, even for the same mesh.
        let mut bound = None;
        for (local, bake) in self.tiles.iter().enumerate() {
            let col = local as u32 % RvtScratchTargets::GRID_COLS;
            let row = local as u32 / RvtScratchTargets::GRID_COLS;
            let mut viewport = Some(Rect2D {
                offset: Offset2D {
                    x: (col * RVT_TILE_PX) as i32,
                    y: (row * RVT_TILE_PX) as i32,
                },
                extent: Extent2D {
                    width: RVT_TILE_PX,
                    height: RVT_TILE_PX,
                },
            });
            let min = bake.job.bordered_min_xz;
            let max = bake.job.bordered_max_xz;
            let span_x = (max[0] - min[0]).max(1e-3) as f32;
            let span_z = (max[1] - min[1]).max(1e-3) as f32;
            let tile_bounds = [min[0] as f32, min[1] as f32, 1.0 / span_x, 1.0 / span_z];
            for w in writers {
                let r = f64::from(w.world_radius);
                let [x, z] = w.world_center_xz;
                if x + r < min[0] || x - r > max[0] || z + r < min[1] || z - r > max[1] {
                    continue;
                }
                let indices = (w.index_buffer, w.index_type);
                emit(TileDraw {
                    viewport: viewport.take(),
                    indices: (bound.replace(indices) != Some(indices)).then_some(indices),
                    push: RvtRasterPush {
                        vis_frame_bda,
                        tile_bounds,
                        height_bounds: bake.height_bounds_y,
                        instance_idx: w.instance_slot,
                        pad0: 0,
                    },
                    index_count: w.index_count,
                });
            }
        }
    }
}

fn scratch_attachments(scratch: &RvtScratchTargets, extent: Extent2D) -> DynamicRenderingPassDesc {
    let color = |view, rgba| DynamicAttachmentDesc {
        view,
        layout: ImageLayout::ColorAttachmentOptimal,
        load_op: LoadOp::Clear,
        store_op: StoreOp::Store,
        clear_value: ClearValue::color_f32(rgba),
    };
    DynamicRenderingPassDesc {
        render_area: Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent,
        },
        color_attachments: vec![
            color(scratch.color.view, [0.25, 0.30, 0.20, 0.0]),
            color(scratch.normal_rough.view, [0.5, 0.5, 0.85, 0.0]),
            color(scratch.height.view, [0.0, 0.0, 1.0, 0.0]),
        ],
        depth_attachment: Some(DynamicAttachmentDesc {
            view: scratch.depth.view,
            layout: ImageLayout::DepthAttachmentOptimal,
            load_op: LoadOp::Clear,
            store_op: StoreOp::DontCare,
            clear_value: ClearValue::depth_stencil(0.0, 0),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_render_core::{RuntimeVirtualTexture, RvtConfig};

    fn schedule(budgets: [usize; 4]) -> Vec<RvtScheduledBake> {
        let mut bakes = Vec::new();
        for (volume_idx, max_bakes_per_frame) in budgets.into_iter().enumerate() {
            let x = volume_idx as f64 * 4096.;
            let config = RvtConfig {
                world_origin_xz: [x - 1024., -1024.],
                virtual_resolution: 1024,
                max_bakes_per_frame,
                ..Default::default()
            };
            let mut volume = RuntimeVirtualTexture::new(volume_idx as u16, config);
            volume.request_preload([x, 0.], 2048., 0, 1);
            for job in volume.begin_frame_bakes(1, 0) {
                bakes.push(RvtScheduledBake {
                    volume_idx,
                    job,
                    height_bounds_y: [volume_idx as f32, 20.],
                    color_storage_slot: 1,
                    normal_storage_slot: 2,
                    height_storage_slot: 3,
                    stamp_count: 0,
                });
            }
        }
        bakes
    }

    #[test]
    fn batches_restart_scratch_and_index_binding_without_rewinding_frame_jobs() {
        let writer = RvtWriterDraw {
            instance_slot: 7,
            index_buffer: BufferHandle::from_raw(3),
            index_type: IndexType::Uint16,
            index_count: 6,
            world_center_xz: [0.; 2],
            world_radius: 16_384.,
        };
        for budgets in [[32; 4], [8, 25, 32, 2]] {
            let bakes = schedule(budgets);
            let mut visited = 0;
            for batch in bake_batches(&bakes) {
                assert_eq!(batch.job_offset as usize, visited);
                let mut local = 0;
                batch.for_each_draw(42, &[writer], |draw| {
                    let rect = draw.viewport.unwrap();
                    assert_eq!(rect.offset.x, (local % 8 * RVT_TILE_PX) as i32);
                    assert_eq!(rect.offset.y, (local / 8 * RVT_TILE_PX) as i32);
                    assert_eq!(draw.indices.is_some(), local == 0);
                    assert_eq!(draw.push.height_bounds, bakes[visited].height_bounds_y);
                    assert_eq!(draw.push.vis_frame_bda, 42);
                    assert_eq!(draw.index_count, writer.index_count);
                    local += 1;
                    visited += 1;
                });
                assert_eq!(batch.extent.width, local.min(8) * RVT_TILE_PX);
                assert_eq!(batch.extent.height, local.div_ceil(8) * RVT_TILE_PX);
            }
            assert_eq!(visited, budgets.iter().sum::<usize>());
        }
    }

    #[test]
    fn bordered_tile_keeps_tangent_writers_in_order_and_rebinds_on_index_type_change() {
        let bakes = schedule([1; 4]);
        let batch = bake_batches(&bakes).next().unwrap();
        let left = bakes[0].job.bordered_min_xz[0];
        let writer = |instance_slot, x, buffer, index_type| RvtWriterDraw {
            instance_slot,
            index_buffer: BufferHandle::from_raw(buffer),
            index_type,
            index_count: 6,
            world_center_xz: [x, 0.],
            world_radius: 1.,
        };
        let writers = [
            writer(1, left - 1., 7, IndexType::Uint16),
            writer(2, left - 1.001, 9, IndexType::Uint32),
            writer(3, 0., 7, IndexType::Uint16),
            writer(4, 0., 7, IndexType::Uint32),
            writer(5, 0., 9, IndexType::Uint32),
        ];
        let mut draws = Vec::new();
        batch.for_each_draw(17, &writers, |d| {
            draws.push((d.push.instance_idx, d.viewport.is_some(), d.indices));
        });
        let binding = |w: RvtWriterDraw| Some((w.index_buffer, w.index_type));
        assert_eq!(
            draws,
            [
                (1, true, binding(writers[0])),
                (3, false, None),
                (4, false, binding(writers[3])),
                (5, false, binding(writers[4])),
            ]
        );
    }
}
