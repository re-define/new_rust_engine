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
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem, RvtScheduledBake, RvtScratchTargets,
    assert_push_abi,
};
use engine_rhi::{
    ClearValue, DynamicAttachmentDesc, DynamicRenderingPassDesc, Extent2D, Format, ImageLayout,
    LoadOp, Offset2D, Rect2D, RenderEncoder, StoreOp,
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
        let stamps_buf = rdg.track_buffer(fb.rvt_stamps_buf.handle);
        let jobs_buf = rdg.track_buffer(scratch.finalize_jobs_buf.handle);
        let mut raster_reads = Vec::with_capacity(10);
        raster_reads.extend(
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
        scene.material_reads(rdg, &mut raster_reads);

        let scratch_write = [
            RdgImageAccess::all(sc_col, RdgUsage::ColorAttachmentWrite),
            RdgImageAccess::all(sc_nrm, RdgUsage::ColorAttachmentWrite),
            RdgImageAccess::all(sc_hgt, RdgUsage::ColorAttachmentWrite),
            RdgImageAccess::all(sc_dep, RdgUsage::DepthAttachmentWrite),
        ];
        let scratch_read =
            [sc_col, sc_nrm, sc_hgt].map(|id| RdgImageAccess::all(id, RdgUsage::ShaderSampledRead));

        for (chunk_idx, chunk) in bakes.chunks(RvtScratchTargets::MAX_BATCH_TILES).enumerate() {
            let job_offset = (chunk_idx * RvtScratchTargets::MAX_BATCH_TILES) as u32;
            let count = chunk.len() as u32;
            let active_cols = count.min(RvtScratchTargets::GRID_COLS);
            let active_rows = count.div_ceil(RvtScratchTargets::GRID_COLS);
            let render_extent = Extent2D {
                width: active_cols * RVT_TILE_PX,
                height: active_rows * RVT_TILE_PX,
            };

            // 1. Batched top-down orthographic rasterization into the `8×4` scratch MRT grid.
            let raster = record_raster_batch(env, &pipes, scratch, chunk, render_extent)?;
            rdg.add_system(
                "RvtRasterTiles",
                RdgQueue::Graphics,
                scratch_write.to_vec(),
                raster_reads.clone(),
                raster,
                false,
            );

            // 2. Single batched compute dispatch finalizing all tiles in this chunk!
            let mut fin_imgs = Vec::with_capacity(6);
            fin_imgs.extend_from_slice(&scratch_read);
            let mut vol_mask = 0u32;
            let mut any_stamps = false;
            for bake in chunk {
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
            let mut fin_bufs = vec![(jobs_buf, RdgBufferUsage::ComputeStorageRead)];
            if any_stamps {
                fin_bufs.push((stamps_buf, RdgBufferUsage::ComputeStorageRead));
            }
            let fin_pc = RvtFinalizeBatchPush {
                stamps_bda: if any_stamps {
                    fb.rvt_stamps_buf.device_address
                } else {
                    0
                },
                jobs_bda: scratch.finalize_jobs_buf.device_address,
                scratch_color_slot: scratch.color_sampled_slot,
                scratch_normal_slot: scratch.normal_sampled_slot,
                scratch_height_slot: scratch.height_sampled_slot,
                job_offset,
            };
            rdg.add_system(
                "RvtFinalizeTiles",
                RdgQueue::Graphics,
                fin_imgs,
                fin_bufs,
                GpuCommand::compute(
                    pipes.rvt_finalize,
                    &fin_pc,
                    [RVT_TILE_PX.div_ceil(8), RVT_TILE_PX.div_ceil(8), count],
                ),
                false,
            );
        }
        Ok(())
    }
}

fn record_raster_batch(
    env: &RenderContext,
    pipes: &RvtPipelines,
    scratch: &RvtScratchTargets,
    chunk: &[RvtScheduledBake],
    render_extent: Extent2D,
) -> Result<GpuCommand> {
    let vis_frame_bda = env.frame_buffers().vis_frame_buf.device_address;
    let writers = env.gpu_scene.world.rvt.writers();
    let rec = env.begin_color_secondary(0, &RVT_COLOR_FORMATS, Format::D32Sfloat, render_extent)?;
    rec.bind_graphics_pipeline(pipes.rvt_raster);
    for (local_i, bake) in chunk.iter().enumerate() {
        let col = (local_i as u32) % RvtScratchTargets::GRID_COLS;
        let row = (local_i as u32) / RvtScratchTargets::GRID_COLS;
        let min_xz = bake.job.bordered_min_xz;
        let max_xz = bake.job.bordered_max_xz;
        let span_x = (max_xz[0] - min_xz[0]).max(1e-3) as f32;
        let span_z = (max_xz[1] - min_xz[1]).max(1e-3) as f32;
        let tile_bounds = [
            min_xz[0] as f32,
            min_xz[1] as f32,
            1.0 / span_x,
            1.0 / span_z,
        ];
        rec.set_viewport_scissor(Rect2D {
            offset: Offset2D {
                x: (col * RVT_TILE_PX) as i32,
                y: (row * RVT_TILE_PX) as i32,
            },
            extent: Extent2D {
                width: RVT_TILE_PX,
                height: RVT_TILE_PX,
            },
        });
        for w in writers {
            let r = f64::from(w.world_radius);
            if w.world_center_xz[0] + r < min_xz[0]
                || w.world_center_xz[0] - r > max_xz[0]
                || w.world_center_xz[1] + r < min_xz[1]
                || w.world_center_xz[1] - r > max_xz[1]
            {
                continue;
            }
            let pc = RvtRasterPush {
                vis_frame_bda,
                tile_bounds,
                height_bounds: bake.height_bounds_y,
                instance_idx: w.instance_slot,
                pad0: 0,
            };
            rec.push_constants(&pc);
            rec.bind_index_buffer(w.index_buffer, 0, w.index_type);
            rec.draw_indexed(w.index_count, 1, 0, 0, 0);
        }
    }
    let secondary_cmd = rec.finish()?;

    Ok(GpuCommand::GraphicsSecondary {
        rendering: scratch_attachments(scratch, render_extent),
        secondary_cmds: vec![secondary_cmd],
    })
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
