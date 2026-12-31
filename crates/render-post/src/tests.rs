use super::*;
use engine_render_core::RenderImageResource;
use engine_rhi::{
    Extent3D, Format, ImageAspect, ImageHandle, ImageLayout, ImageViewHandle, PipelineHandle,
};

pub(super) fn image(rdg: &mut GpuSystemGraph, slot: u32) -> RdgImageId {
    rdg.register_image(
        RenderImageResource {
            image: ImageHandle::from_raw(u64::from(slot)),
            view: ImageViewHandle::from_raw(u64::from(slot)),
            format: Format::R16G16B16A16Sfloat,
            aspect: ImageAspect::COLOR,
            extent: Extent3D {
                width: 33,
                height: 17,
                depth: 1,
            },
            mip_levels: 1,
            array_layers: 1,
            sampled_slot: slot,
            storage_slot: slot + 100,
        },
        ImageLayout::Undefined,
    )
}

#[test]
fn reset_and_non_temporal_frames_release_both_history_producers() -> Result<()> {
    for (mode, reset, uses_history) in [
        (reconstruct::TEMPORAL, false, true),
        (reconstruct::TEMPORAL, true, false),
        (reconstruct::SPATIAL, false, false),
        (0, false, false),
    ] {
        let mut rdg = GpuSystemGraph::new();
        let [previous, motion, output] = [7, 13, 19].map(|slot| image(&mut rdg, slot));
        for (name, id) in [("Previous", previous), ("Motion", motion)] {
            rdg.add_image_system(
                name,
                vec![(id, RdgUsage::ComputeStorageWrite)],
                GpuCommand::compute(PipelineHandle::null(), &(), [1; 3]),
                false,
            );
        }
        let mut push = PostPush {
            enable_taa: mode,
            ..PostPush::zeroed()
        };
        let mut images = vec![RdgImageAccess::all(output, RdgUsage::ComputeStorageWrite)];
        push.bind_history(&rdg, &mut images, previous, motion, reset);
        assert_eq!(
            (push.history_slot, push.guide_slot),
            if uses_history { (7, 13) } else { (0, 0) }
        );
        rdg.add_system(
            "Resolve",
            RdgQueue::Graphics,
            images,
            vec![],
            GpuCommand::compute(PipelineHandle::null(), &push, [5, 3, 1]),
            false,
        );
        rdg.mark_external_output(output);
        let (_, report) = rdg.compile(0, vec![])?;
        assert_eq!(report.culled_dead_passes, if uses_history { 0 } else { 2 });
    }
    Ok(())
}
