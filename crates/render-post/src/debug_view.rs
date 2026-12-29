//! Look-Dev DebugView overlay compute pass (normals, clusters, LOD, voxels, motion vectors).

use crate::pipelines;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct DebugViewPush {
    camera_bda: u64,
    vis_frame_bda: u64,
    gbuf_normal_slot: u32,
    motion_slot: u32,
    ldr_slot: u32,
    width: u32,
    height: u32,
    mode: u32,
}
engine_render_core::assert_push_abi!(DebugViewPush =>
    pipelines::shaders::DEBUG_VIEW_COMP_PUSH_BYTES,
);

pub(crate) fn record_if_active(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    pipes: &pipelines::PostPipelines,
    cam_bda: u64,
    w: u32,
    h: u32,
) {
    let debug_mode = env.config.debug_view;
    if debug_mode == engine_telemetry::DebugViewId::LIT
        || debug_mode.as_u32() > engine_telemetry::DebugViewId::MOTION_VECTORS.as_u32()
    {
        return;
    }
    let fb = env.frame_buffers();
    let dv_pc = DebugViewPush {
        camera_bda: cam_bda,
        vis_frame_bda: fb.vis_frame_buf.device_address,
        gbuf_normal_slot: rdg.image_info(bb.gbuf_normal).sampled_slot,
        motion_slot: rdg.image_info(bb.motion_vectors).sampled_slot,
        ldr_slot: rdg.image_info(bb.ldr_output).storage_slot,
        width: w,
        height: h,
        mode: debug_mode.as_u32(),
    };
    let mut dv_buffers: Vec<_> = engine_render_core::track_visibility_lists(env, rdg, bb)
        .into_iter()
        .map(|id| (id, RdgBufferUsage::ComputeStorageRead))
        .collect();
    dv_buffers.push(crate::camera_read(env, rdg));
    dv_buffers.push((
        rdg.track_buffer(fb.vis_frame_buf.handle),
        RdgBufferUsage::ComputeStorageRead,
    ));
    rdg.add_system(
        "DebugViewPass",
        RdgQueue::Graphics,
        vec![
            RdgImageAccess::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(bb.motion_vectors, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(bb.ldr_output, RdgUsage::ComputeStorageReadWrite),
        ],
        dv_buffers,
        GpuCommand::compute(pipes.debug_view, &dv_pc, [w.div_ceil(8), h.div_ceil(8), 1]),
        false,
    );
}
