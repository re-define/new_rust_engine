use super::*;
use engine_rhi::{CommandBufferHandle, ImageHandle, ImageViewHandle, PipelineHandle, StageFlags};

fn compute_packet() -> RhiFramePacket {
    RhiFramePacket {
        resources: None,
        frame_index: 1,
        transfer_copies: vec![],
        image_copies: vec![],
        present_blit_src: None,
        batches: vec![RhiSubmitBatch {
            queue: RhiQueueKind::AsyncCompute,
            passes: vec![],
            wait_batches: vec![],
            needs_signal: false,
            used_split_events: 0,
        }],
    }
}

#[test]
fn compute_tail_is_joined_once() {
    let mut packet = compute_packet();
    packet.prepare_submission().unwrap();
    packet.prepare_submission().unwrap();
    assert_eq!(packet.batches.len(), 2);
    assert!(packet.batches[0].needs_signal);
    assert_eq!(
        packet.batches[1].wait_batches,
        [(0, StageFlags::ALL_COMMANDS)]
    );
}

#[test]
fn external_evaluation_requires_a_graphics_primary_and_fallback() {
    struct Kernel;
    impl ExternalKernel for Kernel {
        unsafe fn record(&self, _: CommandBufferHandle) -> anyhow::Result<()> {
            unreachable!("submission validation must not invoke a provider")
        }
    }
    let mut packet = compute_packet();
    let pass = |write, groups| CompiledPassSubmit::External {
        name: "Provider",
        barriers: BarrierPlan::default(),
        images: vec![(
            ImageHandle::from_raw(1),
            ImageViewHandle::from_raw(2),
            write,
        )],
        dispatch: ExternalDispatch {
            kernel: Box::new(Kernel),
            fallback_pipeline: PipelineHandle::from_raw(3),
            fallback_push: engine_rhi::PushConstants::EMPTY,
            groups,
        },
    };
    packet.batches[0].passes.push(pass(true, [1; 3]));
    assert!(packet.prepare_submission().is_err());
    packet.batches[0].queue = RhiQueueKind::Graphics;
    packet.batches[0].passes[0] = pass(false, [1; 3]);
    assert!(packet.prepare_submission().is_err());
    packet.batches[0].passes[0] = pass(true, [1, 0, 1]);
    assert!(packet.prepare_submission().is_err());
    packet.batches[0].passes[0] = pass(true, [1; 3]);
    packet.prepare_submission().unwrap();
}

#[test]
fn rejects_invalid_dependencies_and_events() {
    let mut packet = compute_packet();
    let batch = &mut packet.batches[0];
    batch.wait_batches.push((0, StageFlags::ALL_COMMANDS));
    assert!(packet.prepare_submission().is_err());
    let batch = &mut packet.batches[0];
    batch.wait_batches.clear();
    batch.used_split_events = 1;
    batch.passes.push(CompiledPassSubmit::WaitSplitEvent {
        name: "invalid",
        event_idx: 0,
        barriers: BarrierPlan::default(),
    });
    assert!(packet.prepare_submission().is_err());
}
