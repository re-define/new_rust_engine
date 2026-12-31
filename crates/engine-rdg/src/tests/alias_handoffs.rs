//! Physical heap successors may have a different ID, queue and stage.
use super::*;

#[test]
fn aliased_transfer_in_a_later_graphics_batch_uses_the_producer_join() {
    use RdgBufferUsage::{ComputeStorageRead, ComputeStorageWrite};

    for (start, overlaps) in [(128, false), (64, true)] {
        let mut g = GpuSystemGraph::new();
        g.set_debug_config(RdgDebugConfig {
            enable_async_compute: true,
            enable_transfer_queue: true,
            ..Default::default()
        });
        let region = |byte_start| RdgAliasRegion {
            heap_id: 42,
            byte_start,
            byte_end: byte_start + 128,
        };
        // Register in reverse lifetime order. The overlap is partial, or just touches.
        let reuse = g.register_aliased_buffer(BufferHandle::from_raw(1), region(start), "Reuse");
        let scratch = g.register_aliased_buffer(BufferHandle::from_raw(2), region(0), "Scratch");
        let [tag, src, dst] = [3, 4, 5].map(|id| g.track_buffer(BufferHandle::from_raw(id)));
        g.add_image_system("Start", vec![], dispatch(), true);
        g.add_image_system("Gap", vec![], dispatch(), true);
        g.add_system(
            "Offload",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(scratch, ComputeStorageWrite), (tag, ComputeStorageWrite)],
            dispatch(),
            false,
        );
        g.add_system(
            "Join",
            RdgQueue::Graphics,
            vec![],
            vec![(tag, ComputeStorageRead), (src, ComputeStorageWrite)],
            dispatch(),
            false,
        );
        // The copy forks from Join, forcing Reuse into another graphics submit.
        g.copy_buffer_on_queue("Copy", RdgQueue::Transfer, src, dst, 64);
        g.fill_buffer("Reuse", reuse, 0);
        g.mark_external_buffer_output(reuse);
        g.add_system(
            "End",
            RdgQueue::Graphics,
            vec![],
            vec![(dst, ComputeStorageRead)],
            dispatch(),
            true,
        );
        let (mut packet, report) = g.compile(1, vec![]).unwrap();
        packet.prepare_submission().unwrap();
        assert_eq!(
            (report.async_compute_passes, report.transfer_passes),
            (1, 1)
        );
        assert_eq!(report.generated_aliasing_barriers, usize::from(overlaps));
        let compute = packet
            .batches
            .iter()
            .position(|b| b.queue == RhiQueueKind::AsyncCompute)
            .unwrap();
        let (join, stage) = packet
            .batches
            .iter()
            .enumerate()
            .filter(|(_, b)| b.queue == RhiQueueKind::Graphics)
            .find_map(|(i, b)| {
                b.wait_batches
                    .iter()
                    .find(|(source, _)| *source == compute)
                    .map(|&(_, s)| (i, s))
            })
            .unwrap();
        assert!(packet.batches[join + 1..].iter().any(|b| {
            b.passes
                .iter()
                .any(|p| matches!(p, CompiledPassSubmit::FillBuffer { name: "Reuse", .. }))
        }));
        let mut expected = StageFlags::COMPUTE_SHADER;
        if overlaps {
            expected |= StageFlags::TRANSFER;
        }
        assert_eq!(stage, expected, "start={start}");
    }
}

#[test]
fn cross_queue_image_rebind_chains_the_first_layout_to_the_wait() {
    for (gap, poison) in [(true, false), (true, true), (false, false)] {
        let mut g = GpuSystemGraph::new();
        g.set_clobber_resources(poison);
        let region = RdgAliasRegion {
            heap_id: 11,
            byte_start: 0,
            byte_end: 65536,
        };
        let [a, b, c] = [1, 2, 3]
            .map(|id| g.register_aliased_image(dummy_img(id, 1), ImageLayout::Undefined, region));
        let args = g.track_buffer(BufferHandle::from_raw(8));
        g.add_image_system(
            "Initial",
            vec![(a, RdgUsage::ComputeStorageWrite)],
            dispatch(),
            true,
        );
        if gap {
            g.add_image_system("Gap", vec![], dispatch(), true);
        }
        g.add_system(
            "Rebind",
            RdgQueue::AsyncCompute,
            vec![RdgImageAccess::all(b, RdgUsage::ComputeStorageWrite)],
            vec![(args, RdgBufferUsage::ComputeStorageWrite)],
            dispatch(),
            false,
        );
        g.add_image_system(
            "Return",
            vec![(c, RdgUsage::ComputeStorageWrite)],
            DispatchSize::indirect(args).command(PipelineHandle::null(), &(), false),
            true,
        );
        let (mut packet, report) = g.compile(1, vec![]).unwrap();
        packet.prepare_submission().unwrap();
        assert_eq!(report.generated_aliasing_barriers, 2);
        assert_eq!(report.async_compute_passes, usize::from(gap));
        if !gap {
            assert_eq!(packet.batches.len(), 1);
            assert!(packet.batches[0].wait_batches.is_empty());
            continue;
        }
        for (image, queue) in [(2, RhiQueueKind::AsyncCompute), (3, RhiQueueKind::Graphics)] {
            let batch = packet
                .batches
                .iter()
                .find(|b| b.queue == queue && !b.wait_batches.is_empty())
                .unwrap();
            let transition = batch
                .passes
                .iter()
                .find_map(|p| {
                    let barriers = match p {
                        CompiledPassSubmit::ComputeDispatch { barriers, .. }
                        | CompiledPassSubmit::ComputeDispatchIndirect { barriers, .. }
                        | CompiledPassSubmit::ClearColorImage { barriers, .. } => barriers,
                        _ => return None,
                    };
                    barriers.image_barriers.iter().find(|b| {
                        b.image == ImageHandle::from_raw(image)
                            && b.old_layout == ImageLayout::Undefined
                    })
                })
                .unwrap();
            let start = if poison {
                StageFlags::ALL_TRANSFER
            } else {
                StageFlags::COMPUTE_SHADER
            };
            let wait = batch.wait_batches[0].1;
            assert!(
                wait.contains(start) && transition.src_stage.contains(start),
                "image={image} wait={wait:?} transition={transition:?}"
            );
            if queue == RhiQueueKind::Graphics {
                assert!(wait.contains(StageFlags::DRAW_INDIRECT));
            }
        }
    }
}
