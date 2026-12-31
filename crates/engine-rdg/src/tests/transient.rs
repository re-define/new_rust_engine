use super::*;

#[test]
fn hoisted_transfer_lifetime_covers_its_actual_wave_after_reset() {
    let mut graph = GpuSystemGraph::new();
    for enabled in [true, false, true] {
        graph.reset();
        graph.set_debug_config(RdgDebugConfig {
            enable_transfer_queue: enabled,
            ..Default::default()
        });
        let dst = graph.register_aliased_buffer(
            BufferHandle::from_raw(1),
            RdgAliasRegion {
                heap_id: 1024,
                byte_start: 0,
                byte_end: 64,
            },
            "Feedback",
        );
        let src = graph.track_buffer(BufferHandle::from_raw(2));
        graph.fill_buffer("Produce", src, 0);
        graph.add_image_system("Independent", vec![], dispatch(), true);
        graph.add_image_system("Present", vec![], dispatch(), true);
        graph.copy_buffer_on_queue("CopyFeedback", RdgQueue::Transfer, src, dst, 64);
        graph.mark_external_buffer_output(dst);

        let (_, report) = graph.compile_in_place(0, vec![]).unwrap();
        let interval = report.observed_lifetimes.buffer_intervals["Feedback"];
        assert_eq!(report.transfer_passes, usize::from(enabled));
        assert_eq!((interval.first_use, interval.last_use), (3, 3));
        assert_eq!(interval.async_range, enabled.then_some((0, 3)));
        assert_eq!(
            interval.conflicts_with(TransientInterval::new(1, 1, false)),
            enabled
        );
    }
}

#[test]
fn rdg_partial_alias_does_not_forget_the_rest_of_the_heap() {
    let mut graph = GpuSystemGraph::new();
    for (id, (name, byte_start, byte_end)) in [
        ("Full", 0, 256),
        ("Middle", 64, 128),
        ("Left", 0, 64),
        ("Right", 128, 256),
    ]
    .into_iter()
    .enumerate()
    {
        let image = graph.register_aliased_image(
            dummy_img(id as u64 + 1, 1),
            ImageLayout::Undefined,
            RdgAliasRegion {
                heap_id: 0,
                byte_start,
                byte_end,
            },
        );
        graph.add_image_system(
            name,
            vec![(image, RdgUsage::ComputeStorageWrite)],
            dispatch(),
            true,
        );
    }
    let (_, report) = graph.compile(1, vec![]).unwrap();
    assert_eq!(report.generated_aliasing_barriers, 3);
}

#[test]
fn p0_transient_buffer_aliasing_and_conflict_detection() {
    let mut g = GpuSystemGraph::new();
    let reg = RdgAliasRegion {
        heap_id: 1024,
        byte_start: 0,
        byte_end: 4096,
    };
    let a = g.register_aliased_buffer(BufferHandle::from_raw(50), reg, "ScratchA");
    let b = g.register_aliased_buffer(BufferHandle::from_raw(51), reg, "ScratchB");
    let out = g.track_buffer(BufferHandle::from_raw(52));

    g.add_system(
        "WriteA",
        RdgQueue::Graphics,
        vec![],
        vec![(a, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    g.add_system(
        "ReadA",
        RdgQueue::Graphics,
        vec![],
        vec![
            (a, RdgBufferUsage::ComputeStorageRead),
            (out, RdgBufferUsage::ComputeStorageWrite),
        ],
        dispatch(),
        false,
    );
    g.add_system(
        "WriteB_ReuseHeap",
        RdgQueue::Graphics,
        vec![],
        vec![(b, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    g.add_system(
        "ReadB",
        RdgQueue::Graphics,
        vec![],
        vec![
            (b, RdgBufferUsage::ComputeStorageRead),
            (out, RdgBufferUsage::ComputeStorageReadWrite),
        ],
        dispatch(),
        false,
    );
    g.mark_external_buffer_output(out);
    // The renderer requests a diagnostic graph only after all feature passes are recorded.
    g.capture(GraphSnapshot::default());
    let (_pkt, rep) = g.compile(1, vec![]).unwrap();
    let graph = &rep.graph.as_ref().unwrap().gpu;
    let writer = &graph.nodes[0].writes[0];
    assert!(writer.starts_with("ScratchA [B"));
    assert!(graph.nodes[1].reads.contains(writer));
    assert!(graph.nodes[2].writes[0].starts_with("ScratchB [B"));
    assert_eq!(rep.executed_passes, 4);
    assert_eq!(rep.generated_aliasing_barriers, 1);
    assert!(
        rep.observed_lifetimes
            .buffer_intervals
            .contains_key("ScratchA")
    );
    assert!(
        rep.observed_lifetimes
            .buffer_intervals
            .contains_key("ScratchB")
    );

    // Overlapping aliased buffers MUST fail compilation cleanly.
    let mut bad = GpuSystemGraph::new();
    let ba = bad.register_aliased_buffer(BufferHandle::from_raw(60), reg, "BadA");
    let bb = bad.register_aliased_buffer(BufferHandle::from_raw(61), reg, "BadB");
    bad.add_system(
        "W1",
        RdgQueue::Graphics,
        vec![],
        vec![(ba, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        true,
    );
    bad.add_system(
        "W2",
        RdgQueue::Graphics,
        vec![],
        vec![(bb, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        true,
    );
    bad.add_system(
        "R1_Overlap",
        RdgQueue::Graphics,
        vec![],
        vec![(ba, RdgBufferUsage::ComputeStorageRead)],
        dispatch(),
        true,
    );
    assert!(bad.compile(1, vec![]).is_err());
}

#[test]
fn p2_multilayer_subresource_byte_range_and_clobber_poisoning() {
    let mut g = GpuSystemGraph::new();
    g.set_clobber_resources(true);
    let alias_img_reg = RdgAliasRegion {
        heap_id: 0,
        byte_start: 0,
        byte_end: 1024,
    };
    let arr = g.register_aliased_image(
        dummy_array_img(90, 2, 2),
        ImageLayout::Undefined,
        alias_img_reg,
    );
    let buf = g.track_buffer(BufferHandle::from_raw(91));

    // Disjoint layer writes + disjoint buffer byte ranges should NOT create false RAW/WAW edges.
    g.add_system_ranged(
        "WriteLayer0_Range0",
        RdgQueue::Graphics,
        vec![RdgImageAccess::subresource(
            arr,
            RdgUsage::ComputeStorageWrite,
            0,
            1,
            0,
            1,
        )],
        vec![RdgBufferRange::range(
            buf,
            RdgBufferUsage::ComputeStorageWrite,
            0,
            256,
        )],
        dispatch(),
        false,
    );
    g.add_system_ranged(
        "WriteLayer1_Range1",
        RdgQueue::Graphics,
        vec![RdgImageAccess::subresource(
            arr,
            RdgUsage::ComputeStorageWrite,
            0,
            1,
            1,
            1,
        )],
        vec![RdgBufferRange::range(
            buf,
            RdgBufferUsage::ComputeStorageWrite,
            256,
            256,
        )],
        dispatch(),
        false,
    );
    g.add_system_ranged(
        "ReadBoth",
        RdgQueue::Graphics,
        vec![
            RdgImageAccess::subresource(arr, RdgUsage::ShaderSampledRead, 0, 1, 0, 1),
            RdgImageAccess::subresource(arr, RdgUsage::ShaderSampledRead, 0, 1, 1, 1),
        ],
        vec![RdgBufferRange::range(
            buf,
            RdgBufferUsage::ComputeStorageRead,
            0,
            512,
        )],
        dispatch(),
        true,
    );

    let (pkt, rep) = g.compile(1, vec![]).unwrap();
    assert_eq!(rep.executed_passes, 3);
    assert!(
        rep.clobber_passes_injected >= 1,
        "clobber_resources must inject NaN clear passes for aliased color images"
    );
    assert!(
        pkt.batches[0]
            .passes
            .iter()
            .any(|p| matches!(p, CompiledPassSubmit::ClearColorImage { .. }))
    );
}

#[test]
fn transient_interval_packing_respects_overlap_external_memory_types_and_dual_pipe() {
    use crate::transient::*;

    // Disjoint intervals reuse byte zero.
    let res = pack_transient_intervals(&[
        IntervalPackSpec {
            size: 8 * 1024 * 1024,
            alignment: 65536,
            memory_type_bits: 0b1111,
            interval: TransientInterval::new(1, 5, false),
        },
        IntervalPackSpec {
            size: 8 * 1024 * 1024,
            alignment: 65536,
            memory_type_bits: 0b1111,
            interval: TransientInterval::new(6, 10, false),
        },
        IntervalPackSpec {
            size: 4 * 1024 * 1024,
            alignment: 65536,
            memory_type_bits: 0b1111,
            interval: TransientInterval::new(11, 12, true),
        },
    ]);
    assert_eq!(res.heap_sizes.len(), 1);
    assert_eq!(res.physical_bytes, 8 * 1024 * 1024);
    assert_eq!(res.saved_bytes(), 12 * 1024 * 1024);
    assert_eq!(res.placements[0].byte_start, 0);
    assert_eq!(res.placements[1].byte_start, 0);
    assert_eq!(res.placements[2].byte_start, 0);

    // Overlapping intervals receive disjoint aligned offsets; non-overlapping reuse.
    let res = pack_transient_intervals(&[
        IntervalPackSpec {
            size: 100_000,
            alignment: 65536,
            memory_type_bits: 0b0010,
            interval: TransientInterval::new(1, 10, false),
        },
        IntervalPackSpec {
            size: 200_000,
            alignment: 65536,
            memory_type_bits: 0b0010,
            interval: TransientInterval::new(5, 15, false),
        },
        IntervalPackSpec {
            size: 90_000,
            alignment: 65536,
            memory_type_bits: 0b0010,
            interval: TransientInterval::new(11, 14, false),
        },
    ]);
    assert_eq!(res.heap_sizes.len(), 1);
    assert_eq!(res.placements[1].byte_start, 0);
    assert_eq!(res.placements[0].byte_start, 262_144);
    assert_eq!(res.placements[2].byte_start, 262_144);
    assert!(
        !res.placements[0]
            .as_rdg_region()
            .overlaps(res.placements[1].as_rdg_region())
    );
    assert!(
        !res.placements[2]
            .as_rdg_region()
            .overlaps(res.placements[1].as_rdg_region())
    );

    // External output cannot be overwritten by a later target.
    let res = pack_transient_intervals(&[
        IntervalPackSpec {
            size: 1024,
            alignment: 256,
            memory_type_bits: 1,
            interval: TransientInterval::new(5, 6, true),
        },
        IntervalPackSpec {
            size: 1024,
            alignment: 256,
            memory_type_bits: 1,
            interval: TransientInterval::new(7, 8, false),
        },
    ]);
    assert!(
        !res.placements[0]
            .as_rdg_region()
            .overlaps(res.placements[1].as_rdg_region()),
        "later target must not alias external output"
    );

    // Incompatible memory types split into separate heaps.
    let res = pack_transient_intervals(&[
        IntervalPackSpec {
            size: 4096,
            alignment: 256,
            memory_type_bits: 0b0001,
            interval: TransientInterval::new(0, 1, false),
        },
        IntervalPackSpec {
            size: 4096,
            alignment: 256,
            memory_type_bits: 0b0010,
            interval: TransientInterval::new(2, 3, false),
        },
    ]);
    assert_eq!(res.heap_sizes.len(), 2);
    assert_ne!(res.placements[0].heap_id, res.placements[1].heap_id);

    // Dual-pipe async range blocks unsafe concurrent overlap and allows post-join reuse.
    let res = pack_transient_intervals(&[
        IntervalPackSpec {
            size: 65536,
            alignment: 4096,
            memory_type_bits: 1,
            interval: TransientInterval::dual_pipe(1, 3, 2, 8, false),
        },
        IntervalPackSpec {
            size: 65536,
            alignment: 4096,
            memory_type_bits: 1,
            interval: TransientInterval::new(5, 7, false),
        },
        IntervalPackSpec {
            size: 65536,
            alignment: 4096,
            memory_type_bits: 1,
            interval: TransientInterval::new(9, 12, false),
        },
    ]);
    assert!(
        !res.placements[0]
            .as_rdg_region()
            .overlaps(res.placements[1].as_rdg_region()),
        "async compute window must protect against concurrent graphics aliasing"
    );
    assert_eq!(res.placements[2].byte_start, res.placements[0].byte_start);
    assert_eq!(res.physical_bytes, 131_072);
    assert_eq!(res.saved_bytes(), 65_536);
}

#[test]
fn transient_packing_matches_exhaustive_aligned_first_fit() {
    use crate::transient::{IntervalPackSpec, pack_transient_intervals};
    use std::cmp::Reverse;

    let specs: Vec<_> = (0usize..96)
        .map(|i| {
            let first = (i * 7) % 29;
            let last = first + (i * 5) % 9;
            let mut interval = TransientInterval::new(first, last, i % 17 == 0);
            if i % 4 == 0 {
                interval = interval.with_async_range(first.saturating_sub(3), last + 2);
            }
            IntervalPackSpec {
                size: (i * 13 % 23 + 1) as u64,
                alignment: [1, 2, 3, 8, 16][i % 5],
                memory_type_bits: 1 << (i % 3),
                interval,
            }
        })
        .collect();
    let packed = pack_transient_intervals(&specs);
    let mut order: Vec<_> = (0..specs.len()).collect();
    order.sort_unstable_by_key(|&i| {
        (
            Reverse(specs[i].size),
            specs[i].interval.effective_first(),
            i,
        )
    });
    let mut heap_sizes = [0; 3];
    for (rank, &i) in order.iter().enumerate() {
        let spec = specs[i];
        let heap = i % 3;
        let start = (0..=heap_sizes[heap] + spec.alignment)
            .step_by(spec.alignment as usize)
            .find(|&offset| {
                order[..rank].iter().all(|&j| {
                    let prior = packed.placements[j];
                    j % 3 != heap
                        || !spec.interval.conflicts_with(specs[j].interval)
                        || offset + spec.size <= prior.byte_start
                        || prior.byte_end <= offset
                })
            })
            .unwrap();
        let placement = packed.placements[i];
        assert_eq!(placement.heap_id as usize, heap);
        assert_eq!(
            (placement.byte_start, placement.byte_end),
            (start, start + spec.size)
        );
        heap_sizes[heap] = heap_sizes[heap].max(placement.byte_end);
    }
    assert_eq!(packed.heap_sizes, heap_sizes);
    assert_eq!(packed.physical_bytes, heap_sizes.iter().sum::<u64>());
}

#[test]
fn cache_evicts_expired_then_oldest_once_across_shared_placements() {
    let mut cache = crate::transient::PlacedResourceCache::new(2, 10);
    cache.release(0, "expired", 1);
    for (value, epoch) in [("a", 5), ("b", 5), ("c", 5), ("keep", 10), ("d", 5)] {
        cache.release(1, value, epoch);
    }
    cache.release(2, "e", 6);
    cache.release(2, "recent", 12);
    cache.release(3, "f", 7);

    // Equal epochs use the first current slot. Moving the tail into that slot
    // must preserve the old eviction order and never return a moved entry twice.
    assert_eq!(
        cache.collect_garbage(12),
        ["expired", "a", "d", "b", "c", "e", "f"]
    );
    assert_eq!(cache.len(), 2);
    assert!(cache.collect_garbage(12).is_empty());
    assert_eq!(cache.acquire(&1), Some("keep"));
    assert_eq!(cache.evict_where(|id| *id == 2), ["recent"]);
    assert!(cache.is_empty());
}

#[test]
fn placed_resource_cache_reuses_and_gcs_after_latency() {
    use crate::transient::PlacedResourceCache;
    let mut cache = PlacedResourceCache::<u32, &'static str>::new(4, 16);
    assert_eq!(cache.acquire(&1), None);
    assert_eq!(cache.misses, 1);
    cache.release(1, "img_a", 1);
    cache.release(1, "img_b", 1);
    assert_eq!(
        cache.len(),
        2,
        "duplicate placement keys must never overwrite/drop live entries"
    );
    let first = cache.acquire(&1).unwrap();
    let second = cache.acquire(&1).unwrap();
    assert_ne!(first, second);
    assert_eq!(cache.hits, 2);
    cache.release(1, "img_a", 2);
    assert!(cache.collect_garbage(18).is_empty());
    let evicted = cache.collect_garbage(19);
    assert_eq!(evicted, vec!["img_a"]);
}
