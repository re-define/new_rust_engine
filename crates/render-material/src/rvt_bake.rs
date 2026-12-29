//! Runtime Virtual Texture GPU Tile Baker (`RvtBakeStage`).
//!
//! Zero-overhead when no RVT tiles are pending bake (`is_enabled == false`).
//! Each volume has a separate bake budget. For each scheduled tile:
//! 1. `RvtRasterTile{i}` (`GraphicsSecondary`): top-down orthographic rasterization of all
//!    overlapping `MAT_FLAG_RVT_WRITER` meshes into the shared `136×136` scratch MRT.
//! 2. `RvtFinalizeTile{i}` (`Compute`): composites world-space `GpuRvtStamp` overlays
//!    (footprints, decals, tracks, sculpts) and writes directly into the persistent physical atlases.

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
struct RvtFinalizePush {
    stamps_bda: u64,
    tile_bounds: [f32; 4],
    scratch_color_slot: u32,
    scratch_normal_slot: u32,
    scratch_height_slot: u32,
    dst_color_u: u32,
    dst_normal_u: u32,
    dst_height_u: u32,
    phys_origin_x: u32,
    phys_origin_y: u32,
    stamp_count: u32,
    volume_bit: u32,
}
assert_push_abi!(RvtFinalizePush => shaders::RVT_FINALIZE_COMP_PUSH_BYTES);

// Keep existing profiler keys for the base budget. Explicitly group extra
// tiles from other volumes and dirty-page bursts instead of attributing them to tile 7.
const TILE_LABELS: [(&str, &str); 8] = [
    ("RvtRasterTile0", "RvtFinalizeTile0"),
    ("RvtRasterTile1", "RvtFinalizeTile1"),
    ("RvtRasterTile2", "RvtFinalizeTile2"),
    ("RvtRasterTile3", "RvtFinalizeTile3"),
    ("RvtRasterTile4", "RvtFinalizeTile4"),
    ("RvtRasterTile5", "RvtFinalizeTile5"),
    ("RvtRasterTile6", "RvtFinalizeTile6"),
    ("RvtRasterTile7", "RvtFinalizeTile7"),
];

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

        for (i, bake) in bakes.iter().enumerate() {
            let min_xz = bake.job.bordered_min_xz;
            let max_xz = bake.job.bordered_max_xz;
            let span = [
                (max_xz[0] - min_xz[0]).max(1e-3) as f32,
                (max_xz[1] - min_xz[1]).max(1e-3) as f32,
            ];
            let (rast_name, fin_name) = TILE_LABELS
                .get(i)
                .copied()
                .unwrap_or(("RvtRasterTileExtra", "RvtFinalizeTileExtra"));

            let raster = record_raster(env, &pipes, scratch, bake, span)?;
            rdg.add_system(
                rast_name,
                RdgQueue::Graphics,
                scratch_write.to_vec(),
                raster_reads.clone(),
                raster,
                false,
            );

            // 2. Finalize bordered `136×136` tile with dynamic stamps into persistent physical atlases.
            let mut fin_imgs = Vec::with_capacity(6);
            fin_imgs.extend_from_slice(&scratch_read);
            scene
                .world
                .rvt
                .track_volume_write_images(bake.volume_idx, rdg, &mut fin_imgs);
            let fin_bufs = if bake.stamp_count > 0 {
                vec![(stamps_buf, RdgBufferUsage::ComputeStorageRead)]
            } else {
                Vec::new()
            };
            rdg.add_system(
                fin_name,
                RdgQueue::Graphics,
                fin_imgs,
                fin_bufs,
                finalize_command(&pipes, scratch, bake, span),
                false,
            );
        }
        Ok(())
    }
}

fn finalize_command(
    pipes: &RvtPipelines,
    scratch: &RvtScratchTargets,
    bake: &RvtScheduledBake,
    [span_x, span_z]: [f32; 2],
) -> GpuCommand {
    let min_xz = bake.job.bordered_min_xz;
    let fin_pc = RvtFinalizePush {
        stamps_bda: bake.stamps_bda,
        tile_bounds: [min_xz[0] as f32, min_xz[1] as f32, span_x, span_z],
        scratch_color_slot: scratch.color_sampled_slot,
        scratch_normal_slot: scratch.normal_sampled_slot,
        scratch_height_slot: scratch.height_sampled_slot,
        dst_color_u: bake.color_storage_slot,
        dst_normal_u: bake.normal_storage_slot,
        dst_height_u: bake.height_storage_slot,
        phys_origin_x: u32::from(bake.job.phys_tx) * RVT_TILE_PX,
        phys_origin_y: u32::from(bake.job.phys_ty) * RVT_TILE_PX,
        stamp_count: bake.stamp_count,
        volume_bit: 1u32 << bake.volume_idx,
    };
    GpuCommand::compute(
        pipes.rvt_finalize,
        &fin_pc,
        [RVT_TILE_PX.div_ceil(8), RVT_TILE_PX.div_ceil(8), 1],
    )
}

fn record_raster(
    env: &RenderContext,
    pipes: &RvtPipelines,
    scratch: &RvtScratchTargets,
    bake: &RvtScheduledBake,
    [span_x, span_z]: [f32; 2],
) -> Result<GpuCommand> {
    let min_xz = bake.job.bordered_min_xz;
    let max_xz = bake.job.bordered_max_xz;
    let extent = Extent2D {
        width: RVT_TILE_PX,
        height: RVT_TILE_PX,
    };
    let vis_frame_bda = env.frame_buffers().vis_frame_buf.device_address;
    let tile_bounds = [
        min_xz[0] as f32,
        min_xz[1] as f32,
        1.0 / span_x,
        1.0 / span_z,
    ];
    // 1. Top-down orthographic hardware rasterization into shared `136×136` scratch MRT.
    let rec = env.begin_color_secondary(0, &RVT_COLOR_FORMATS, Format::D32Sfloat, extent)?;
    rec.bind_graphics_pipeline(pipes.rvt_raster);
    for w in env.gpu_scene.world.rvt.writers() {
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
    let secondary_cmd = rec.finish()?;

    Ok(GpuCommand::GraphicsSecondary {
        rendering: scratch_attachments(scratch, extent),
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
