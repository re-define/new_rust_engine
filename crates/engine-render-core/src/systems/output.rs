use super::RenderFrame;
use crate::{GpuSystemGraph, RdgQueue, RdgUsage, RenderBlackboard};

pub(super) fn record(frame: &RenderFrame<'_>, bb: &RenderBlackboard, rdg: &mut GpuSystemGraph) {
    let fb = &frame.gpu_scene.slots.frame_bufs[frame.slot()];
    let t = &frame.gpu_scene.viewport.targets;
    let ldr_id = bb.ldr_output;
    let readback_rgba = frame.readback_rgba;
    let has_swapchain = frame.has_swapchain;
    if let Some(taa) = bb.slot::<crate::TaaHistorySlot>() {
        rdg.mark_external_output_with_usage(taa.next, RdgUsage::ShaderSampledRead);
    }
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
        // Route GPU->Host feedback DMA readbacks onto the dedicated Transfer queue so they
        // overlap asynchronously with late Lighting / Effects / Post passes on Graphics!
        rdg.copy_buffer_on_queue(name, RdgQueue::Transfer, from, to, dst.size.min(src.size));
        rdg.mark_external_buffer_output(to);
    }
    rdg.mark_external_output(ldr_id);
    if readback_rgba {
        let ldr_rb_buf = rdg.track_buffer(t.readback_rgba8.handle);
        rdg.copy_image_to_buffer("ReadbackLdrToHost", ldr_id, ldr_rb_buf);
        rdg.mark_external_buffer_output(ldr_rb_buf);
        if let Some(capture) = &t.readback_visibility {
            let from = rdg.track_buffer(t.vis64_buf.handle);
            let to = rdg.track_buffer(capture.handle);
            rdg.copy_buffer("ReadbackVisibilityToHost", from, to, t.vis64_buf.size);
            rdg.mark_external_buffer_output(to);
        }
    } else if has_swapchain {
        rdg.mark_external_output_with_usage(ldr_id, RdgUsage::TransferSrc);
    }
}
