//! Look-Dev DebugView overlay compute pass (normals, clusters, LOD, voxels, motion vectors).

use crate::pipelines;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgImageId, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext,
};
use engine_telemetry::DebugViewId;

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

impl DebugViewPush {
    fn reads_raster_lists(&self) -> bool {
        self.mode <= DebugViewId::VIS_BUFFER.as_u32()
    }

    fn bind_input(
        &mut self,
        rdg: &GpuSystemGraph,
        normal: RdgImageId,
        motion: RdgImageId,
    ) -> RdgImageAccess {
        // The motion branch returns before the normal fetch in debug_view.slang.
        let input = if self.mode == DebugViewId::MOTION_VECTORS.as_u32() {
            self.motion_slot = rdg.image_info(motion).sampled_slot;
            motion
        } else {
            self.gbuf_normal_slot = rdg.image_info(normal).sampled_slot;
            normal
        };
        RdgImageAccess::all(input, RdgUsage::ShaderSampledRead)
    }
}

pub(super) fn record_if_active(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    pipes: &pipelines::PostPipelines,
    extent: [u32; 2],
) {
    let debug_mode = env.config.debug_view;
    if debug_mode == DebugViewId::LIT || debug_mode.as_u32() > DebugViewId::MOTION_VECTORS.as_u32()
    {
        return;
    }
    let fb = env.frame_buffers();
    let [width, height] = extent;
    let mut dv_pc = DebugViewPush {
        camera_bda: fb.camera_buf.device_address,
        vis_frame_bda: fb.vis_frame_buf.device_address,
        ldr_slot: rdg.image_info(bb.ldr_output).storage_slot,
        width,
        height,
        mode: debug_mode.as_u32(),
        ..DebugViewPush::zeroed()
    };
    let input = dv_pc.bind_input(rdg, bb.gbuf_normal, bb.motion_vectors);
    let visibility: &[_] = if dv_pc.reads_raster_lists() {
        &engine_render_core::track_visibility_lists(env, rdg, bb)
    } else {
        // Normal, roughness and motion only test the per-pixel visibility word.
        &[rdg.track_buffer(env.gpu_scene.viewport.targets.vis64_buf.handle)]
    };
    let mut dv_buffers = Vec::with_capacity(visibility.len() + 2);
    dv_buffers.extend(
        visibility
            .iter()
            .map(|&id| (id, RdgBufferUsage::ComputeStorageRead)),
    );
    dv_buffers.push(crate::camera_read(env, rdg));
    dv_buffers.push((
        rdg.track_buffer(fb.vis_frame_buf.handle),
        RdgBufferUsage::ComputeStorageRead,
    ));
    rdg.add_system(
        "DebugViewPass",
        RdgQueue::Graphics,
        vec![
            input,
            RdgImageAccess::all(bb.ldr_output, RdgUsage::ComputeStorageReadWrite),
        ],
        dv_buffers,
        GpuCommand::compute(
            pipes.debug_view,
            &dv_pc,
            [width.div_ceil(8), height.div_ceil(8), 1],
        ),
        false,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_texture_and_visibility_reads_follow_the_selected_shader_branch() {
        let mut rdg = GpuSystemGraph::new();
        let [normal, motion] = [17, 29].map(|slot| crate::tests::image(&mut rdg, slot));
        for (mode, lists, texture, slots) in [
            (DebugViewId::CLUSTERS, true, normal, (17, 0)),
            (DebugViewId::CLOD, true, normal, (17, 0)),
            (DebugViewId::VOXELS, true, normal, (17, 0)),
            (DebugViewId::VIS_BUFFER, true, normal, (17, 0)),
            (DebugViewId::NORMALS, false, normal, (17, 0)),
            (DebugViewId::ROUGHNESS, false, normal, (17, 0)),
            (DebugViewId::MOTION_VECTORS, false, motion, (0, 29)),
        ] {
            let mut push = DebugViewPush {
                mode: mode.as_u32(),
                ..DebugViewPush::zeroed()
            };
            let read = push.bind_input(&rdg, normal, motion);
            assert_eq!(
                read,
                RdgImageAccess::all(texture, RdgUsage::ShaderSampledRead)
            );
            assert_eq!((push.gbuf_normal_slot, push.motion_slot), slots);
            assert_eq!(push.reads_raster_lists(), lists);
        }
    }
}
