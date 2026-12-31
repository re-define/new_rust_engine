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
    block.wait()?;
    assert_eq!((slow.wait()?, cell.wait()?, raised.wait()?), (2, 3, 1));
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
    assert!(read(1 << 24).wait().is_err());
    assert!(
        lane.try_submit::<()>(request(1), |_| panic!("decode failed"))?
            .unwrap()
            .wait()
            .is_err()
    );
    assert_eq!(read(0).wait()?, b"[pac");
    let stats = lane.stats();
    assert_eq!((stats.failed, stats.completed, stats.bytes_read), (2, 1, 4));
    Ok(())
}

#[test]
fn range_checks_precede_allocation_and_byte_telemetry_cannot_kill_the_worker() -> Result<()> {
    let lane = IoPool::new(1, Trace::default())?.lane("ranges", 1, u64::MAX);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let req = IoRequest {
        estimated_bytes: u64::MAX,
        ..request(1)
    };
    lane.quota.stats.lock().bytes_read = u64::MAX - 2;
    let ticket = lane
        .try_submit(req, move |ctx| {
            let overflow = ctx.read_range(&path, 1, u64::MAX, 2).unwrap_err();
            assert!(overflow.to_string().contains("range overflow"));
            let past_eof = ctx.read_range(&path, 1, 0, usize::MAX).unwrap_err();
            assert!(past_eof.to_string().contains("exceeds"));
            ctx.read_range(&path, 1, 0, 4)
        })?
        .unwrap();
    assert_eq!(ticket.wait()?, b"[pac");
    wait_for(|| lane.stats().outstanding == 0);
    assert_eq!(lane.stats().reserved_bytes, 0);
    assert_eq!(lane.stats().bytes_read, u64::MAX);
    assert_eq!(lane.try_submit(request(1), |_| Ok(7))?.unwrap().wait()?, 7);
    assert_eq!(lane.stats().completed, 2);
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
fn polling_releases_lane_reservation_and_consumed_ticket_cannot_be_waited_twice() -> Result<()> {
    let pool = IoPool::new(1, Trace::default())?;
    let lane = pool.lane("single", 1, 4);
    let mut first = lane.try_submit(request(0), |_| Ok(7))?.unwrap();
    let mut value = None;
    wait_for(|| {
        value = first.poll();
        value.is_some()
    });
    assert_eq!(value.unwrap()?, 7);
    // Retaining the receipt/ticket for later publication must not keep the lane blocked.
    wait_for(|| lane.stats().outstanding == 0);
    let next = lane.try_submit(request(1), |_| Ok(9))?.unwrap();
    assert!(first.poll().is_none());
    assert!(first.wait().is_err());
    assert_eq!(next.wait()?, 9);
    assert_eq!(lane.stats().cancelled, 0);
    Ok(())
}

#[test]
fn io_worker_cannot_block_its_pool_waiting_for_another_ticket() -> Result<()> {
    // Use two workers so a broken guard fails this assertion instead of wedging the test.
    let lane = IoPool::new(2, Trace::default())?.lane("nested", 2, 8);
    let child_lane = lane.clone();
    let parent = lane
        .try_submit(request(1), move |_| {
            child_lane
                .try_submit(request(1), |_| Ok(42))?
                .unwrap()
                .wait()
        })?
        .unwrap();
    assert!(
        parent
            .wait()
            .unwrap_err()
            .to_string()
            .contains("blocking wait on IO worker")
    );
    wait_for(|| lane.stats().outstanding == 0);
    Ok(())
}

#[test]
fn shutdown_unblocks_queued_wait_without_aborting_the_running_reader() -> Result<()> {
    let lane = IoPool::new(1, Trace::default())?.lane("shutdown", 2, 8);
    let (started, enter) = bounded(1);
    let (release, gate) = bounded(1);
    let running = lane
        .try_submit(request(1), move |_| {
            started.send(())?;
            gate.recv_timeout(Duration::from_secs(5))?;
            Ok(1)
        })?
        .unwrap();
    enter.recv_timeout(Duration::from_secs(3))?;
    let queued = lane.try_submit(request(1), |_| Ok(2))?.unwrap();
    let quota = lane.quota.clone();
    let shutdown = std::thread::spawn(move || drop(lane));
    assert!(
        queued
            .wait()
            .unwrap_err()
            .to_string()
            .contains("IO executor stopped")
    );
    release.send(())?;
    assert_eq!(running.wait()?, 1);
    shutdown.join().unwrap();
    let stats = *quota.stats.lock();
    assert_eq!((stats.completed, stats.failed, stats.cancelled), (1, 1, 0));
    assert_eq!((stats.outstanding, stats.reserved_bytes), (0, 0));
    Ok(())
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
                assert!(
                    second.is_err(),
                    "second read must reject cumulative overflow"
                );
                let third = ctx.read_range(&path, 1, 4, 2)?;
                assert_eq!(third.len(), 2);
                Ok(())
            },
        )?
        .unwrap();
    ticket.wait()?;
    assert_eq!(lane.stats().bytes_read, 6);
    Ok(())
}
