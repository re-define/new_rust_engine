use super::*;
use crate::io::IoPool;
use engine_core::trace::Trace;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

fn wait_ready<K, P>(streamer: &mut PageStreamer<K, P>, expected_total: usize)
where
    K: Eq + Hash + Clone + Send + 'static,
    P: Send + 'static,
{
    let deadline = Instant::now() + Duration::from_secs(5);
    while streamer.stats().ready_queued < expected_total {
        streamer.poll_ready();
        if streamer.stats().ready_queued >= expected_total {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for IO pages");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn dedup_promote_install_and_pinned_lru_eviction() -> Result<()> {
    let pool = IoPool::new(2, Trace::default())?;
    let lane = pool.lane("test_pages", 16, 1024 * 1024);
    let mut streamer: PageStreamer<u32, Vec<u8>> = PageStreamer::new(
        lane,
        PageStreamerConfig {
            max_resident_pages: 2,
            max_resident_bytes: 0,
            max_in_flight: 8,
            max_installs_per_tick: 2,
        },
    );

    let loads = Arc::new(AtomicUsize::new(0));
    for page_id in 0..3u32 {
        let counter = loads.clone();
        assert!(streamer.request(page_id, 1, 10, 64, move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
            Ok(vec![page_id as u8; 64])
        })?);
    }
    assert!(!streamer.request(1, 1, 50, 64, |_| Ok(vec![99; 64]))?);
    assert_eq!(streamer.stats().requests_submitted, 3);
    assert_eq!(streamer.stats().requests_deduped, 1);
    assert_eq!(streamer.stats().requests_promoted, 1);

    wait_ready(&mut streamer, 3);
    assert_eq!(loads.load(Ordering::Relaxed), 3);

    let batch1 = streamer.install_budgeted(10, |p| p.len() as u64);
    assert_eq!(batch1.len(), 2);
    let batch2 = streamer.install_budgeted(11, |p| p.len() as u64);
    assert_eq!(batch2.len(), 1);
    assert_eq!(streamer.stats().resident_pages, 3);
    assert_eq!(streamer.stats().resident_bytes, 192);

    assert!(streamer.get(&0, 20).is_some());
    assert!(streamer.get(&2, 15).is_some());
    let mut evicted_keys = Vec::new();
    let evicted = streamer.evict_lru(|&k, _| k == 1, |k, _| evicted_keys.push(k));
    assert_eq!(evicted, 1);
    assert_eq!(evicted_keys, vec![2]);
    assert!(streamer.contains(&0));
    assert!(streamer.contains(&1));
    assert!(!streamer.contains(&2));
    assert_eq!(streamer.stats().resident_bytes, 128);
    Ok(())
}

#[test]
fn generation_bump_cancels_in_flight_and_drops_stale_ready() -> Result<()> {
    let pool = IoPool::new(1, Trace::default())?;
    let lane = pool.lane("gen_test", 8, 64 * 1024);
    let mut streamer: PageStreamer<u32, u32> =
        PageStreamer::new(lane, PageStreamerConfig::default());

    assert!(streamer.request(10, 1, 10, 32, |_| Ok(42))?);
    wait_ready(&mut streamer, 1);
    assert_eq!(streamer.stats().ready_queued, 1);

    let new_gen = streamer.bump_generation();
    assert_eq!(new_gen, 2);
    assert_eq!(streamer.stats().ready_queued, 0);
    assert_eq!(streamer.stats().stale_dropped, 1);

    assert!(streamer.request(10, 2, 10, 32, |_| Ok(84))?);
    wait_ready(&mut streamer, 1);
    let installed = streamer.install_budgeted(2, |_| 4);
    assert_eq!(installed, vec![10]);
    assert_eq!(streamer.peek(&10), Some(&84));
    Ok(())
}

#[test]
fn synchronous_install_supersedes_unpublished_payload_for_same_key() -> Result<()> {
    let lane = IoPool::new(1, Trace::default())?.lane("override", 2, 64);
    let mut streamer = PageStreamer::new(lane, PageStreamerConfig::default());
    assert!(streamer.request(1, 1, 1, 4, |_| Ok(10))?);
    wait_ready(&mut streamer, 1);
    assert!(streamer.request(2, 1, 1, 4, |_| Ok(20))?);
    streamer.insert_resident(1, 11, 4, 2);
    streamer.insert_resident(2, 21, 4, 2);
    assert_eq!(streamer.in_flight_count(), 0);
    assert!(streamer.install_budgeted(3, |_| 4).is_empty());
    assert_eq!(
        (streamer.peek(&1), streamer.peek(&2)),
        (Some(&11), Some(&21))
    );
    assert_eq!(streamer.stats().resident_bytes, 8);
    Ok(())
}

#[test]
fn backpressure_and_worker_failure_are_counted_cleanly() -> Result<()> {
    let pool = IoPool::new(1, Trace::default())?;
    let lane = pool.lane("bp_test", 4, 64 * 1024);
    let mut streamer: PageStreamer<u32, u32> = PageStreamer::new(
        lane,
        PageStreamerConfig {
            max_in_flight: 1,
            ..Default::default()
        },
    );

    assert!(streamer.request(1, 1, 10, 32, |_| anyhow::bail!("disk error"))?);
    assert!(!streamer.request(2, 1, 10, 32, |_| Ok(2))?);
    assert_eq!(streamer.stats().requests_backpressured, 1);

    let deadline = Instant::now() + Duration::from_secs(5);
    while streamer.stats().in_flight > 0 {
        streamer.poll_ready();
        if streamer.stats().in_flight == 0 {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(streamer.stats().pages_failed, 1);
    assert_eq!(streamer.stats().ready_queued, 0);
    Ok(())
}
