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

fn frame_packet(frame_index: u64, batches: Vec<RhiSubmitBatch>) -> RhiFramePacket {
    RhiFramePacket {
        resources: None,
        frame_index,
        transfer_copies: Vec::new(),
        image_copies: Vec::new(),
        batches,
        present_blit_src: None,
    }
}

#[test]
fn submission_rejects_empty_wait_stages_and_invalid_uploads_before_join() -> Result<()> {
    let mut packet = frame_packet(
        7,
        vec![
            empty_batch(RhiQueueKind::Transfer, vec![], true),
            empty_batch(
                RhiQueueKind::AsyncCompute,
                vec![(0, StageFlags::NONE)],
                false,
            ),
        ],
    );
    assert!(packet.prepare_submission().is_err());
    packet.batches[1].wait_batches[0].1 = StageFlags::COMPUTE_SHADER;
    packet.transfer_copies.push(StagingCopyCmd {
        src_buffer: BufferHandle::from_raw(1),
        src_offset: u64::MAX - 3,
        dst_buffer: BufferHandle::from_raw(2),
        dst_offset: 0,
        size: 4,
    });
    assert!(packet.prepare_submission().is_err());
    packet.transfer_copies[0].src_offset = 0;
    packet.transfer_copies[0].size = crate::WHOLE_SIZE;
    assert!(packet.prepare_submission().is_err());
    packet.transfer_copies[0].size = 4;
    packet.image_copies.push(StagingImageCopyCmd {
        src_buffer: BufferHandle::from_raw(1),
        dst_image: ImageHandle::from_raw(3),
        mip_levels: 1,
        old_layout: ImageLayout::Undefined,
        regions: vec![],
    });
    assert!(packet.prepare_submission().is_err());
    packet.image_copies[0].regions.push(StagingImageRegion {
        buffer_offset: 16,
        mip_level: 1,
        dst_offset: [0; 3],
        extent: Extent3D {
            width: 1,
            height: 1,
            depth: 1,
        },
    });
    assert!(packet.prepare_submission().is_err());
    assert_eq!(packet.batches.len(), 2);
    packet.image_copies[0].regions[0].mip_level = 0;
    packet.prepare_submission()?;
    assert_eq!(
        packet.batches[2].wait_batches,
        [(1, StageFlags::ALL_COMMANDS)]
    );
    Ok(())
}

#[test]
fn prepare_submission_preserves_independent_transfer_join_when_graphics_waits_only_compute() {
    let mut packet = frame_packet(
        1,
        vec![
            empty_batch(RhiQueueKind::Transfer, vec![], false),
            empty_batch(RhiQueueKind::AsyncCompute, vec![], true),
            empty_batch(
                RhiQueueKind::Graphics,
                vec![(1, StageFlags::ALL_COMMANDS)],
                false,
            ),
        ],
    );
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
    let mut packet = frame_packet(
        2,
        vec![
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
    );
    packet.prepare_submission().unwrap();
    assert_eq!(packet.batches[2].wait_batches.len(), 1);
    assert_eq!(packet.batches[2].wait_batches[0].0, 1);
}

#[test]
fn join_accounts_for_late_work_and_dependencies_of_an_earlier_fifo_batch() {
    use RhiQueueKind::*;
    let mut packet = frame_packet(
        1,
        vec![
            empty_batch(Transfer, vec![], true),
            empty_batch(AsyncCompute, vec![(0, StageFlags::ALL_COMMANDS)], false),
            empty_batch(AsyncCompute, vec![], true),
            empty_batch(Graphics, vec![(2, StageFlags::ALL_COMMANDS)], false),
            empty_batch(AsyncCompute, vec![], false),
        ],
    );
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

    // Wait-before-set and non-forward batch wait edges must also be rejected.
    let mut invalid = frame_packet(
        1,
        vec![empty_batch(
            RhiQueueKind::AsyncCompute,
            vec![(0, StageFlags::ALL_COMMANDS)],
            false,
        )],
    );
    assert!(invalid.prepare_submission().is_err());
    let b = &mut invalid.batches[0];
    b.wait_batches.clear();
    b.used_split_events = 1;
    b.passes.push(CompiledPassSubmit::WaitSplitEvent {
        name: "invalid",
        event_idx: 0,
        barriers: BarrierPlan::default(),
    });
    assert!(invalid.prepare_submission().is_err());
}

#[test]
fn compute_tail_is_joined_once_and_external_requires_graphics_and_fallback() {
    struct Kernel;
    impl ExternalKernel for Kernel {
        unsafe fn record(&self, _: CommandBufferHandle) -> anyhow::Result<()> {
            unreachable!("submission validation must not invoke a provider")
        }
    }
    let mut packet = frame_packet(
        1,
        vec![empty_batch(RhiQueueKind::AsyncCompute, vec![], false)],
    );
    packet.prepare_submission().unwrap();
    packet.prepare_submission().unwrap();
    assert_eq!(packet.batches.len(), 2);
    assert!(packet.batches[0].needs_signal);
    assert_eq!(
        packet.batches[1].wait_batches,
        [(0, StageFlags::ALL_COMMANDS)]
    );

    let mut ext = frame_packet(
        1,
        vec![empty_batch(RhiQueueKind::AsyncCompute, vec![], false)],
    );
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
            fallback_push: PushConstants::EMPTY,
            groups,
        },
    };
    ext.batches[0].passes.push(pass(true, [1; 3]));
    assert!(ext.prepare_submission().is_err());
    ext.batches[0].queue = RhiQueueKind::Graphics;
    ext.batches[0].passes[0] = pass(false, [1; 3]);
    assert!(ext.prepare_submission().is_err());
    ext.batches[0].passes[0] = pass(true, [1, 0, 1]);
    assert!(ext.prepare_submission().is_err());
    ext.batches[0].passes[0] = pass(true, [1; 3]);
    ext.prepare_submission().unwrap();
}
