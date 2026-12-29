//! Niagara HDR hardware sprite and ribbon rasterization pass.

use super::state::{
    DRAW_ADDITIVE_OFFSET, DRAW_ALPHA_OFFSET, DRAW_INDIRECT_STRIDE, NiagaraFrameInfo,
    NiagaraGpuState, NiagaraRenderPush,
};
use crate::pipelines::NiagaraPipelines;
use anyhow::Result;
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext,
};
use engine_rhi::{
    ClearValue, CommandBufferHandle, DynamicAttachmentDesc, DynamicRenderingPassDesc, Extent2D,
    Format, ImageLayout, LoadOp, Offset2D, Rect2D, RenderEncoder, StoreOp,
};

pub(super) fn record(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    state: &NiagaraGpuState,
    pipes: &NiagaraPipelines,
) -> Result<()> {
    let info = *bb.require_slot::<NiagaraFrameInfo>()?;
    let t = &env.gpu_scene.viewport.targets;
    let hdr = bb.hdr_color;
    let extent = Extent2D {
        width: t.width,
        height: t.height,
    };
    let secondary_cmd = record_secondary_draws(env, state, pipes, info, extent)?;

    let rendering = DynamicRenderingPassDesc {
        render_area: Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent,
        },
        color_attachments: vec![DynamicAttachmentDesc {
            view: rdg.image_info(hdr).view,
            layout: ImageLayout::ColorAttachmentOptimal,
            load_op: LoadOp::Load,
            store_op: StoreOp::Store,
            clear_value: ClearValue::color_f32([0.0; 4]),
        }],
        depth_attachment: None,
    };

    let total_ribbons = info.ribbon_add_count + info.ribbon_alpha_count;
    let mut buffers = Vec::with_capacity(8);
    buffers.extend(
        [
            env.frame_buffers().camera_buf.handle,
            t.vis64_buf.handle,
            state.particles_buf.handle,
            state.emitter_table_buf.handle,
        ]
        .map(|handle| {
            (
                rdg.track_buffer(handle),
                RdgBufferUsage::GraphicsStorageRead,
            )
        }),
    );
    buffers.extend([
        (info.alive_alpha.id, RdgBufferUsage::GraphicsStorageRead),
        (info.alive_add.id, RdgBufferUsage::GraphicsStorageRead),
        (
            rdg.track_buffer(state.state_buf.handle),
            RdgBufferUsage::IndirectArgsRead,
        ),
    ]);
    if total_ribbons > 0 {
        buffers.push((
            rdg.track_buffer(info.ribbons_handle),
            RdgBufferUsage::GraphicsStorageRead,
        ));
    }

    rdg.add_system(
        "NiagaraRenderHDR",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(hdr, RdgUsage::ColorAttachmentWrite)],
        buffers,
        GpuCommand::GraphicsSecondary {
            rendering,
            secondary_cmds: vec![secondary_cmd],
        },
        false,
    );
    Ok(())
}

fn record_secondary_draws(
    env: &RenderContext,
    state: &NiagaraGpuState,
    pipes: &NiagaraPipelines,
    info: NiagaraFrameInfo,
    extent: Extent2D,
) -> Result<CommandBufferHandle> {
    let rec =
        env.begin_color_secondary(0, &[Format::R16G16B16A16Sfloat], Format::Undefined, extent)?;
    let total_ribbons = info.ribbon_add_count + info.ribbon_alpha_count;

    // 1. Alpha-blended sprites (soft volumetric dust/smoke clouds)
    let pc_alpha = NiagaraRenderPush {
        camera_bda: env.frame_buffers().camera_buf.device_address,
        vis64_bda: env.gpu_scene.viewport.targets.vis64_buf.device_address,
        particles_bda: state.particles_buf.device_address,
        emitter_table_bda: state.emitter_table_buf.device_address,
        alive_indices_bda: info.alive_alpha.address,
        ribbons_bda: info.ribbons_bda,
        time_s: info.time_s,
        ribbon_count: total_ribbons,
    };
    rec.bind_graphics_pipeline(pipes.niagara_sprite_alpha);
    rec.push_constants(&pc_alpha);
    rec.draw_indirect(
        state.state_buf.handle,
        DRAW_ALPHA_OFFSET,
        1,
        DRAW_INDIRECT_STRIDE,
    );

    // 2. Additive HDR sprites (sparks, shockwaves, arcane sigils, slash waves, flares)
    let pc_add = NiagaraRenderPush {
        alive_indices_bda: info.alive_add.address,
        ..pc_alpha
    };
    rec.bind_graphics_pipeline(pipes.niagara_sprite_additive);
    rec.push_constants(&pc_add);
    rec.draw_indirect(
        state.state_buf.handle,
        DRAW_ADDITIVE_OFFSET,
        1,
        DRAW_INDIRECT_STRIDE,
    );

    // 3. Premultiplied-alpha smoke ribbons (`VFX_RIBBON_SMOKE`)
    if info.ribbon_alpha_count > 0 {
        rec.bind_graphics_pipeline(pipes.niagara_ribbon_alpha);
        rec.push_constants(&pc_add);
        rec.draw(6, info.ribbon_alpha_count, 0, info.ribbon_add_count);
    }

    // 4. Additive HDR ribbons (Catmull-Rom blade slash arcs & jagged lightning bolts)
    if info.ribbon_add_count > 0 {
        rec.bind_graphics_pipeline(pipes.niagara_ribbon_additive);
        rec.push_constants(&pc_add);
        rec.draw(6, info.ribbon_add_count, 0, 0);
    }

    rec.finish()
}
