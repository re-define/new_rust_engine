use super::*;

#[test]
#[should_panic(expected = "exceed 128 B limit")]
fn oversized_raw_push_payload_is_rejected_in_all_profiles() {
    PushConstants::from_bytes(&[0; PushConstants::MAX_BYTES + 1]);
}

fn empty_batch(
    queue: RhiQueueKind,
    wait_batches: Vec<(usize, StageFlags)>,
    needs_signal: bool,
) -> RhiSubmitBatch {
    RhiSubmitBatch {
        queue,
        passes: Vec::new(),
        wait_batches,
        needs_signal,
        used_split_events: 0,
    }
}

#[test]
fn prepare_submission_preserves_independent_transfer_join_when_graphics_waits_only_compute() {
    let mut packet = RhiFramePacket {
        resources: None,
        frame_index: 1,
        transfer_copies: Vec::new(),
        image_copies: Vec::new(),
        batches: vec![
            empty_batch(RhiQueueKind::Transfer, vec![], false),
            empty_batch(RhiQueueKind::AsyncCompute, vec![], true),
            empty_batch(
                RhiQueueKind::Graphics,
                vec![(1, StageFlags::ALL_COMMANDS)],
                false,
            ),
        ],
        present_blit_src: None,
    };
    packet.prepare_submission().unwrap();
    assert!(packet.batches[0].needs_signal);
    assert!(
        packet.batches[2]
            .wait_batches
            .iter()
            .any(|&(src, _)| src == 0),
        "independent Transfer batch 0 must still be joined into final Graphics batch"
    );
}

#[test]
fn prepare_submission_elides_transfer_join_when_transitively_covered_by_compute() {
    let mut packet = RhiFramePacket {
        resources: None,
        frame_index: 2,
        transfer_copies: Vec::new(),
        image_copies: Vec::new(),
        batches: vec![
            empty_batch(RhiQueueKind::Transfer, vec![], true),
            empty_batch(
                RhiQueueKind::AsyncCompute,
                vec![(0, StageFlags::ALL_COMMANDS)],
                true,
            ),
            empty_batch(
                RhiQueueKind::Graphics,
                vec![(1, StageFlags::ALL_COMMANDS)],
                false,
            ),
        ],
        present_blit_src: None,
    };
    packet.prepare_submission().unwrap();
    assert_eq!(packet.batches[2].wait_batches.len(), 1);
    assert_eq!(packet.batches[2].wait_batches[0].0, 1);
}

#[test]
fn join_accounts_for_late_work_and_dependencies_of_an_earlier_fifo_batch() {
    use RhiQueueKind::*;
    let mut packet = RhiFramePacket {
        resources: None,
        frame_index: 1,
        transfer_copies: vec![],
        image_copies: vec![],
        batches: vec![
            empty_batch(Transfer, vec![], true),
            empty_batch(AsyncCompute, vec![(0, StageFlags::ALL_COMMANDS)], false),
            empty_batch(AsyncCompute, vec![], true),
            empty_batch(Graphics, vec![(2, StageFlags::ALL_COMMANDS)], false),
            empty_batch(AsyncCompute, vec![], false),
        ],
        present_blit_src: None,
    };
    packet.prepare_submission().unwrap();
    assert_eq!(
        packet.batches[5].wait_batches,
        [(4, StageFlags::ALL_COMMANDS)]
    );
    assert!(!packet.batches[1].needs_signal);
}

#[test]
fn split_events_must_reach_a_wait_in_their_own_batch() {
    let mut batch = empty_batch(RhiQueueKind::Graphics, vec![], false);
    batch.used_split_events = 1;
    batch.passes.push(CompiledPassSubmit::SetSplitEvent {
        name: "producer",
        event_idx: 0,
        barriers: BarrierPlan::default(),
    });
    assert!(batch.validate_passes(0).is_err());
    batch.passes.push(CompiledPassSubmit::WaitSplitEvent {
        name: "consumer",
        event_idx: 0,
        barriers: BarrierPlan::default(),
    });
    batch.validate_passes(0).unwrap();
}
