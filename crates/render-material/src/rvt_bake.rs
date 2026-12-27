//! UE6-modeled Runtime Virtual Texture GPU Tile Baker (`RvtBakeStage`).
//!
//! Zero-overhead when no RVT tiles are pending bake (`is_enabled == false`).
//! For each budgeted `RvtScheduledBake` (`<= 8` tiles/frame):
//! 1. `RvtRasterTile_{i}` (`GraphicsSecondary`): top-down orthographic rasterization of all
//!    overlapping `MAT_FLAG_RVT_WRITER` meshes into the shared `136×136` scratch MRT.
//! 2. `RvtFinalizeTile_{i}` (`Compute`): composites world-space `GpuRvtStamp` overlays
//!    (footprints, decals, tracks, sculpts) and writes directly into the persistent physical atlases.

use crate::pipelines::{MaterialPipelines, shaders};
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem, assert_push_abi,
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

const RAST_NAMES: [&str; 32] = [
    "RvtRasterTile0",
    "RvtRasterTile1",
    "RvtRasterTile2",
    "RvtRasterTile3",
    "RvtRasterTile4",
    "RvtRasterTile5",
    "RvtRasterTile6",
    "RvtRasterTile7",
    "RvtRasterTile8",
    "RvtRasterTile9",
    "RvtRasterTile10",
    "RvtRasterTile11",
    "RvtRasterTile12",
    "RvtRasterTile13",
    "RvtRasterTile14",
    "RvtRasterTile15",
    "RvtRasterTile16",
    "RvtRasterTile17",
    "RvtRasterTile18",
    "RvtRasterTile19",
    "RvtRasterTile20",
    "RvtRasterTile21",
    "RvtRasterTile22",
    "RvtRasterTile23",
    "RvtRasterTile24",
    "RvtRasterTile25",
    "RvtRasterTile26",
    "RvtRasterTile27",
    "RvtRasterTile28",
    "RvtRasterTile29",
    "RvtRasterTile30",
    "RvtRasterTile31",
];

const FIN_NAMES: [&str; 32] = [
    "RvtFinalizeTile0",
    "RvtFinalizeTile1",
    "RvtFinalizeTile2",
    "RvtFinalizeTile3",
    "RvtFinalizeTile4",
    "RvtFinalizeTile5",
    "RvtFinalizeTile6",
    "RvtFinalizeTile7",
    "RvtFinalizeTile8",
    "RvtFinalizeTile9",
    "RvtFinalizeTile10",
    "RvtFinalizeTile11",
    "RvtFinalizeTile12",
    "RvtFinalizeTile13",
    "RvtFinalizeTile14",
    "RvtFinalizeTile15",
    "RvtFinalizeTile16",
    "RvtFinalizeTile17",
    "RvtFinalizeTile18",
    "RvtFinalizeTile19",
    "RvtFinalizeTile20",
    "RvtFinalizeTile21",
    "RvtFinalizeTile22",
    "RvtFinalizeTile23",
    "RvtFinalizeTile24",
    "RvtFinalizeTile25",
    "RvtFinalizeTile26",
    "RvtFinalizeTile27",
    "RvtFinalizeTile28",
    "RvtFinalizeTile29",
    "RvtFinalizeTile30",
    "RvtFinalizeTile31",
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
        if bakes.is_empty() {
            return Ok(());
        }
        let Some([sc_col, sc_nrm, sc_hgt, sc_dep]) = scene.world.rvt.track_scratch_images(rdg) else {
            return Ok(());
        };
        let Some(scratch) = scene.world.rvt.scratch() else {
            return Ok(());
        };
        let pipes = MaterialPipelines::get(env)?;
        let fb = env.frame_buffers();
        let vis_frame_bda = fb.vis_frame_buf.device_address;
        let writers = scene.world.rvt.writers();
        let extent = Extent2D {
            width: 136,
            height: 136,
        };
        let color_formats = [
            Format::R8G8B8A8Unorm,
            Format::R8G8B8A8Unorm,
            Format::R16G16B16A16Sfloat,
        ];
        let inst_buf = rdg.track_buffer(scene.world.instances_gpu_buf.handle);
        let stamps_buf = rdg.track_buffer(fb.rvt_stamps_buf.handle);

        for (i, bake) in bakes.iter().enumerate() {
            let min_xz = bake.job.bordered_min_xz;
            let max_xz = bake.job.bordered_max_xz;
            let span_x = (max_xz[0] - min_xz[0]).max(1e-3) as f32;
            let span_z = (max_xz[1] - min_xz[1]).max(1e-3) as f32;

            // 1. Top-down orthographic hardware rasterization into shared `136×136` scratch MRT.
            let rec = env.begin_color_secondary(0, &color_formats, Format::D32Sfloat, extent)?;
            rec.bind_graphics_pipeline(pipes.rvt_raster);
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
                    tile_bounds: [
                        min_xz[0] as f32,
                        min_xz[1] as f32,
                        1.0 / span_x,
                        1.0 / span_z,
                    ],
                    height_bounds: bake.height_bounds_y,
                    instance_idx: w.instance_slot,
                    pad0: 0,
                };
                rec.push_constants(&pc);
                rec.bind_index_buffer(w.index_buffer, 0, w.index_type);
                rec.draw_indexed(w.index_count, 1, 0, 0, 0);
            }
            let secondary_cmd = rec.finish()?;

            let rendering = DynamicRenderingPassDesc {
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent,
                },
                color_attachments: vec![
                    DynamicAttachmentDesc {
                        view: scratch.color.view,
                        layout: ImageLayout::ColorAttachmentOptimal,
                        load_op: LoadOp::Clear,
                        store_op: StoreOp::Store,
                        clear_value: ClearValue::color_f32([0.25, 0.30, 0.20, 0.0]),
                    },
                    DynamicAttachmentDesc {
                        view: scratch.normal_rough.view,
                        layout: ImageLayout::ColorAttachmentOptimal,
                        load_op: LoadOp::Clear,
                        store_op: StoreOp::Store,
                        clear_value: ClearValue::color_f32([0.5, 0.5, 0.85, 0.0]),
                    },
                    DynamicAttachmentDesc {
                        view: scratch.height.view,
                        layout: ImageLayout::ColorAttachmentOptimal,
                        load_op: LoadOp::Clear,
                        store_op: StoreOp::Store,
                        clear_value: ClearValue::color_f32([0.0, 0.0, 1.0, 0.0]),
                    },
                ],
                depth_attachment: Some(DynamicAttachmentDesc {
                    view: scratch.depth.view,
                    layout: ImageLayout::DepthAttachmentOptimal,
                    load_op: LoadOp::Clear,
                    store_op: StoreOp::DontCare,
                    clear_value: ClearValue::depth_stencil(0.0, 0),
                }),
            };

            let mut rast_bufs = vec![(inst_buf, RdgBufferUsage::GraphicsStorageRead)];
            scene.material_reads(rdg, &mut rast_bufs);
            let rast_name = RAST_NAMES[i.min(RAST_NAMES.len() - 1)];
            rdg.add_system(
                rast_name,
                RdgQueue::Graphics,
                vec![
                    RdgImageAccess::all(sc_col, RdgUsage::ColorAttachmentWrite),
                    RdgImageAccess::all(sc_nrm, RdgUsage::ColorAttachmentWrite),
                    RdgImageAccess::all(sc_hgt, RdgUsage::ColorAttachmentWrite),
                    RdgImageAccess::all(sc_dep, RdgUsage::DepthAttachmentWrite),
                ],
                rast_bufs,
                GpuCommand::GraphicsSecondary {
                    rendering,
                    secondary_cmds: vec![secondary_cmd],
                },
                false,
            );

            // 2. Finalize bordered `136×136` tile with dynamic stamps into persistent physical atlases.
            let fin_pc = RvtFinalizePush {
                stamps_bda: bake.stamps_bda,
                tile_bounds: [min_xz[0] as f32, min_xz[1] as f32, span_x, span_z],
                scratch_color_slot: scratch.color_sampled_slot,
                scratch_normal_slot: scratch.normal_sampled_slot,
                scratch_height_slot: scratch.height_sampled_slot,
                dst_color_u: bake.color_storage_slot,
                dst_normal_u: bake.normal_storage_slot,
                dst_height_u: bake.height_storage_slot,
                phys_origin_x: u32::from(bake.job.phys_tx) * 136,
                phys_origin_y: u32::from(bake.job.phys_ty) * 136,
                stamp_count: bake.stamp_count,
                volume_bit: 1u32 << (bake.volume_idx & 3),
            };
            let mut fin_imgs = vec![
                RdgImageAccess::all(sc_col, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(sc_nrm, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(sc_hgt, RdgUsage::ShaderSampledRead),
            ];
            scene.world.rvt.track_volume_write_images(bake.volume_idx, rdg, &mut fin_imgs);
            let fin_bufs = if bake.stamp_count > 0 {
                vec![(stamps_buf, RdgBufferUsage::ComputeStorageRead)]
            } else {
                vec![]
            };
            let fin_name = FIN_NAMES[i.min(FIN_NAMES.len() - 1)];
            rdg.add_system(
                fin_name,
                RdgQueue::Graphics,
                fin_imgs,
                fin_bufs,
                GpuCommand::compute(pipes.rvt_finalize, &fin_pc, [136u32.div_ceil(8), 136u32.div_ceil(8), 1]),
                false,
            );
        }
        Ok(())
    }
}
