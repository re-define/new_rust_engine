use super::RenderFrame;
use crate::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard,
};

pub(super) fn record(frame: &RenderFrame<'_>, bb: &RenderBlackboard, rdg: &mut GpuSystemGraph) {
    let fb = &frame.gpu_scene.frame_bufs[frame.slot()];
    let t = &frame.gpu_scene.targets;
    let ldr_id = bb.ldr_output;
    let readback_rgba = frame.readback_rgba;
    let has_swapchain = frame.has_swapchain;
    rdg.mark_external_output_with_usage(bb.taa_history_next, RdgUsage::ShaderSampledRead);
    for (name, src, dst) in [
        (
            "CopyGpuFeedbackToHost",
            &fb.feedback_buf,
            &fb.feedback_readback_buf,
        ),
        (
            "CopyClusterArgsToHost",
            &fb.cluster_args_buf,
            &fb.cluster_args_readback_buf,
        ),
        (
            "CopySvtFeedbackToHost",
            &fb.svt_feedback_buf,
            &fb.svt_feedback_readback_buf,
        ),
        (
            "CopyGeomFeedbackToHost",
            &fb.geom_feedback_buf,
            &fb.geom_feedback_readback_buf,
        ),
        (
            "CopyGeomPageUsedBitsToHost",
            &fb.geom_page_used_bits_buf,
            &fb.geom_page_used_bits_readback_buf,
        ),
    ] {
        let from = rdg.track_buffer(src.handle);
        let to = rdg.track_buffer(dst.handle);
        rdg.add_system(
            name,
            RdgQueue::Graphics,
            vec![],
            vec![
                (from, RdgBufferUsage::TransferSrc),
                (to, RdgBufferUsage::TransferDst),
            ],
            GpuCommand::CopyBuffer {
                src: src.handle,
                dst: dst.handle,
                size: dst.size.min(src.size),
            },
            false,
        );
        rdg.mark_external_buffer_output(to);
    }
    rdg.mark_external_output(ldr_id);
    if readback_rgba {
        let ldr_rb_buf = rdg.track_buffer(t.readback_rgba8.handle);
        rdg.add_system(
            "ReadbackLdrToHost",
            RdgQueue::Graphics,
            vec![RdgImageAccess::all(ldr_id, RdgUsage::TransferSrc)],
            vec![(ldr_rb_buf, RdgBufferUsage::TransferDst)],
            GpuCommand::CopyImageToBuffer {
                src_image: ldr_id,
                dst_buffer: t.readback_rgba8.handle,
            },
            false,
        );
        rdg.mark_external_buffer_output(ldr_rb_buf);
    } else if has_swapchain {
        rdg.mark_external_output_with_usage(ldr_id, RdgUsage::TransferSrc);
    }
}
