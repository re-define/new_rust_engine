use super::*;
use std::time::{Duration, Instant};
fn request(priority: u16) -> IoRequest {
    IoRequest {
        frame: 7,
        generation: 13,
        priority,
        estimated_bytes: 4,
    }
}
fn take<T>(mut t: IoTicket<T>) -> Result<T> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = t.poll() {
            return value;
        }
        assert!(Instant::now() < until, "IO ticket timed out");
        std::thread::yield_now();
    }
}

#[test]
fn bounds_promotion_cancellation_and_lane_isolation() -> Result<()> {
    let pool = IoPool::new(1, Trace::default())?;
    let pages = pool.lane("Pages", 5, 12);
    let cells = pool.lane("Cells", 1, 4);
    let (begin, entered) = bounded(1);
    let (release, gate) = bounded(1);
    let block = pages
        .try_submit(request(1), move |_| {
            begin.send(())?;
            gate.recv_timeout(Duration::from_secs(3))?;
            Ok(())
        })?
        .unwrap();
    entered.recv_timeout(Duration::from_secs(3))?;
    let (record, order) = bounded(4);
    let task = |v: u8| {
        let tx = record.clone();
        move |_: &mut IoContext<'_>| {
            tx.send(v)?;
            Ok(v)
        }
    };
    let cancel = pages.try_submit(request(7000), task(9))?.unwrap();
    let slow = pages.try_submit(request(2), task(2))?.unwrap();
    assert!(pages.try_submit(request(3), task(3))?.is_none());
    assert_eq!(pages.stats().reserved_bytes, 12);
    drop(cancel);
    let raised = pages.try_submit(request(1), task(1))?.unwrap();
    raised.promote(9);
    let cell = cells.try_submit(request(3), task(3))?.unwrap();
    assert!(cells.try_submit(request(2), task(4))?.is_none());
    release.send(())?;
    take(block)?;
    assert_eq!((take(slow)?, take(cell)?, take(raised)?), (2, 3, 1));
    assert_eq!(order.try_iter().collect::<Vec<_>>(), [1, 3, 2]);
    assert_eq!(pages.stats().cancelled, 1);
    assert_eq!(pages.stats().rejected, 1);
    wait_for(|| pages.stats().outstanding == 0);
    Ok(())
}

#[test]
fn failure_and_worker_panic_are_delivered_without_losing_the_worker() -> Result<()> {
    let pool = IoPool::new(1, Trace::default())?;
    let lane = pool.lane("test", 4, 128);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let read = |offset| {
        let path = path.clone();
        lane.try_submit(request(1), move |ctx| ctx.read_range(&path, 1, offset, 4))
            .unwrap()
            .unwrap()
    };
    assert!(take(read(1 << 24)).is_err());
    assert!(
        take(
            lane.try_submit::<()>(request(1), |_| panic!("decode failed"))?
                .unwrap()
        )
        .is_err()
    );
    assert_eq!(take(read(0))?, b"[pac");
    let stats = lane.stats();
    assert_eq!((stats.failed, stats.completed, stats.bytes_read), (2, 1, 4));
    Ok(())
}

#[test]
fn age_eventually_beats_a_continuous_urgent_stream() -> Result<()> {
    let mut q = Queue::default();
    let quota = Arc::new(Quota {
        name: "mock",
        max_requests: 1,
        max_bytes: 1,
        stats: Mutex::new(IoStats {
            outstanding: 1,
            ..Default::default()
        }),
    });
    let permit = Arc::new(Permit {
        quota,
        bytes: 0,
        settled: AtomicBool::new(false),
    });
    let make = |id, queued_at, priority| Job {
        receipt: IoReceipt {
            id,
            frame: 0,
            trace: Trace::default(),
        },
        priority,
        queued_at,
        permit: permit.clone(),
        operation: Box::new(|_| {}),
    };
    q.jobs.push(make(0, 0, 0));
    for id in 1..=65 {
        q.jobs.push(make(id, q.dispatched, u16::MAX));
        if q.pop().unwrap().receipt.id == 0 {
            return Ok(());
        }
    }
    anyhow::bail!("old work starved")
}

fn wait_for(mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < until, "IO worker timed out");
        std::thread::yield_now();
    }
}

#[test]
fn impossible_request_fails_without_reserving_or_retrying() -> Result<()> {
    let pool = IoPool::new(1, Trace::default())?;
    for lane in [pool.lane("tiny", 4, 3), pool.lane("off", 0, 32)] {
        assert!(lane.try_submit(request(1), |_| Ok(())).is_err());
        assert_eq!(lane.stats(), IoStats::default());
    }
    Ok(())
}

#[test]
fn discarding_an_unread_result_is_not_a_second_terminal_outcome() -> Result<()> {
    let pool = IoPool::new(1, Trace::default())?;
    let lane = pool.lane("test", 2, 8);
    let ok = lane.try_submit(request(1), |_| Ok(()))?.unwrap();
    let bad = lane
        .try_submit::<()>(request(1), |_| anyhow::bail!("bad"))?
        .unwrap();
    wait_for(|| lane.stats().failed == 1);
    assert_eq!(lane.stats().outstanding, 2);
    drop((ok, bad));
    wait_for(|| lane.stats().outstanding == 0);
    let stats = lane.stats();
    assert_eq!((stats.completed, stats.failed, stats.cancelled), (1, 1, 0));
    Ok(())
}

#[test]
fn cancellation_after_dispatch_holds_quota_until_the_reader_leaves() -> Result<()> {
    let pool = IoPool::new(1, Trace::default())?;
    let lane = pool.lane("test", 1, 4);
    let (started, enter) = bounded(1);
    let (exit, done) = bounded(1);
    let read = lane
        .try_submit(request(1), move |ctx| {
            started.send(())?;
            done.recv_timeout(Duration::from_secs(3))?;
            assert!(ctx.cancelled());
            ctx.account_read(2);
            Ok(())
        })?
        .unwrap();
    enter.recv_timeout(Duration::from_secs(3))?;
    drop(read);
    assert!(lane.try_submit(request(1), |_| Ok(()))?.is_none());
    exit.send(())?;
    wait_for(|| lane.stats().outstanding == 0);
    let stats = lane.stats();
    assert_eq!(
        (
            stats.completed,
            stats.failed,
            stats.cancelled,
            stats.bytes_read
        ),
        (0, 0, 1, 2)
    );
    Ok(())
}

#[test]
fn repeated_read_range_calls_cannot_exceed_cumulative_reserved_bytes() -> Result<()> {
    let pool = IoPool::new(1, Trace::default())?;
    let lane = pool.lane("quota", 2, 128);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    // Permit reserves 6 bytes: two 4-byte reads total 8 > 6, so the second must be rejected.
    let ticket = lane
        .try_submit(
            IoRequest {
                frame: 1,
                generation: 1,
                priority: 1,
                estimated_bytes: 6,
            },
            move |ctx| {
                let first = ctx.read_range(&path, 1, 0, 4)?;
                assert_eq!(first.len(), 4);
                let second = ctx.read_range(&path, 1, 4, 4);
                assert!(second.is_err(), "second read must reject cumulative overflow");
                let third = ctx.read_range(&path, 1, 4, 2)?;
                assert_eq!(third.len(), 2);
                Ok(())
            },
        )?
        .unwrap();
    take(ticket)?;
    assert_eq!(lane.stats().bytes_read, 6);
    Ok(())
}
