use super::*;

fn batch(queue: GpuQueue, bits: u32) -> GpuBatch {
    GpuBatch {
        queue,
        family: 0,
        valid_bits: bits,
        index: None,
        waits: vec![],
        passes: vec![GpuPass {
            name: "test".into(),
            kind: GpuPassKind::Dispatch,
            start_ms: None,
            gpu_ms: None,
        }],
    }
}

#[test]
fn wraps_valid_bits_and_keeps_queue_origins_independent() {
    use GpuQueue::*;
    let mut frame = GpuFrame {
        mode: GpuProfileMode::Overlap,
        frame_index: 17,
        batches: vec![
            batch(Graphics, 36),
            batch(AsyncCompute, 64),
            batch(Transfer, 0),
            batch(Graphics, 36),
        ],
    };
    decode(
        &mut frame,
        &[Some(0), Some(2), None, Some(4)],
        &[(1 << 36) - 3, 2, u64::MAX - 1, 1, 8, 12],
        2.0,
    );
    let g = &frame.batches;
    assert!((g[0].duration_ms().unwrap() - 0.000010).abs() < 1e-12);
    assert_eq!(g[1].passes[0].start_ms, Some(0.));
    assert!((g[1].duration_ms().unwrap() - 0.000006).abs() < 1e-12);
    assert!(g[2].duration_ms().is_none());
    assert!((g[3].passes[0].start_ms.unwrap() - 0.000022).abs() < 1e-12);
}

#[test]
fn calibrated_tick_handles_wrap_and_signed_offsets() {
    let anchor = ClockAnchor {
        gpu_tick: (1u64 << 36) - 10,
        cpu_trace_ns: 100_000,
        max_deviation_ns: 500,
    };
    // +15 ticks across 36-bit wrap at 2 ns/tick => +30 ns
    assert_eq!(calibrate_tick_ns(5, anchor, 36, 2.0), 100_030);
    // -20 ticks before anchor at 2 ns/tick => -40 ns
    assert_eq!(
        calibrate_tick_ns((1u64 << 36) - 30, anchor, 36, 2.0),
        99_960
    );
}

#[test]
fn will_sample_tracks_stride_accurately() {
    let p = GpuProfiler::default();
    assert!(!p.will_sample(0));
    assert!(!p.will_sample(1));
    p.set_interval(4);
    assert!(p.will_sample(0));
    assert!(!p.will_sample(1));
    assert!(!p.will_sample(3));
    assert!(p.will_sample(4));
    assert!(p.will_sample(8));
}

#[test]
fn late_results_do_not_leak_into_new_captures() {
    let p = GpuProfiler::default();
    p.set_interval(12);
    let old = p.0.config.load(Ordering::Relaxed);
    p.set_interval(1);
    p.publish(old, GpuFrame::default());
    assert!(p.latest().is_none());
    let current = p.0.config.load(Ordering::Relaxed);
    for n in [12, 11] {
        p.publish(
            current,
            GpuFrame {
                frame_index: n,
                ..Default::default()
            },
        );
    }
    assert_eq!(p.latest().unwrap().frame_index, 12);
    assert_eq!(
        p.drain().iter().map(|f| f.frame_index).collect::<Vec<_>>(),
        [11, 12]
    );
    assert!(p.latest().is_none());
}
