use super::*;
use engine_assets::{SvtTiledData, TextureAsset, TextureUsage, load_or_compress_texture};
use std::{
    fs,
    time::{Duration, Instant},
};

fn cook(dir: &Path, width: u32, base: u8) -> Result<SvtTiledData> {
    let tex = TextureAsset {
        name: "io".into(),
        width,
        height: 32,
        srgb: false,
        rgba8: vec![base; width as usize * 32 * 4],
    };
    Ok(
        load_or_compress_texture(&tex, TextureUsage::LinearData, false, Some(dir))?
            .0
            .tiled_svt
            .unwrap(),
    )
}

fn wait(r: &mut TileReads, frame: u64) -> Vec<(u32, u64)> {
    let limit = Instant::now() + Duration::from_secs(5);
    loop {
        let list = r.poll(frame);
        if r.batches.is_empty() {
            return list;
        }
        assert!(Instant::now() < limit, "SVT read did not return");
        std::thread::yield_now();
    }
}

#[test]
fn coalesces_only_requested_neighbors_and_validates_each_page() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let src = cook(dir.path(), 1024, 17)?;
    let (path, block) = src.file_block(0, 1, 0).unwrap();
    let mut bytes = fs::read(path)?;
    bytes[block.offset() as usize] ^= 1;
    fs::write(path, bytes)?;
    let io = IoPool::new(2, Default::default())?;
    let mut r = TileReads::new(&io);
    let mut size = 0;
    for x in [2, 1, 0, 5] {
        let loc = src.file_block(0, x, 0).unwrap();
        r.request(x, 1, loc, 5, 1);
        r.request(x, 1, loc, 7, 1);
        size += loc.1.stored_bytes() as u64;
    }
    r.issue(1, 0)?;
    assert_eq!(r.lane.stats().submitted, 0);
    r.issue(2, 16)?;
    assert_eq!(wait(&mut r, 3), [(0, 1), (2, 1), (5, 1)]);
    assert_eq!(r.stats.failed_tiles, 1);
    assert_eq!(r.lane.stats().submitted, 2);
    assert_eq!(r.lane.stats().bytes_read, size);
    assert!(r.ready(0, 2).is_none());
    assert!(r.ready(1, 1).is_none());
    assert!(r.ready(2, 1).unwrap().iter().all(|&b| b == 17));
    for x in [0, 2, 5] {
        r.installed(x, 3);
    }
    r.request(1, 1, src.file_block(0, 1, 0).unwrap(), 20, 4);
    r.issue(4, 16)?;
    assert_eq!(r.lane.stats().submitted, 2);
    assert_eq!(r.stats.pending, 0);
    r.retire(1);
    assert!(r.pages.is_empty());
    Ok(())
}

#[test]
fn bounded_ready_queue_promotes_visible_work_and_expires_old_demand() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let src = cook(dir.path(), 2048, 45)?;
    let io = IoPool::new(1, Default::default())?;
    let mut r = TileReads::new(&io);
    for x in 0..16 {
        r.request(x, 2, src.file_block(0, x, 0).unwrap(), 1, 1);
    }
    r.request(15, 2, src.file_block(0, 15, 0).unwrap(), 100, 1);
    r.issue(1, 1)?;
    let ready = wait(&mut r, 2);
    assert_eq!(ready.len(), 4);
    assert_eq!(ready[0], (15, 2));
    r.issue(2, 1)?;
    assert_eq!(r.stats.ready, 4);
    assert_eq!(r.lane.stats().submitted, 1);
    r.installed(15, 2);
    r.issue(3, 1)?;
    assert_eq!(wait(&mut r, 4).len(), 4);
    r.issue(GRACE + 3, 1)?;
    assert_eq!(r.stats.expired_tiles, 15);
    assert_eq!(r.stats.pending, 0);
    assert_eq!(r.stats.ready_bytes, 0);
    Ok(())
}

#[test]
fn cancellation_and_slot_reuse_do_not_publish_old_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let a = cook(dir.path(), 512, 10)?;
    let b = cook(dir.path(), 512, 200)?;
    let io = IoPool::new(1, Default::default())?;
    let mut r = TileReads::new(&io);
    let (tx, rx) = std::sync::mpsc::channel();
    let (started, active) = std::sync::mpsc::channel();
    let _hold = io
        .lane("barrier", 1, 1)
        .try_submit(
            IoRequest {
                frame: 0,
                generation: 0,
                estimated_bytes: 1,
                priority: 1,
            },
            move |_| {
                started.send(())?;
                rx.recv_timeout(Duration::from_secs(10))?;
                Ok(())
            },
        )?
        .unwrap();
    active.recv_timeout(Duration::from_secs(5))?;
    r.request(7, 1, a.file_block(0, 0, 0).unwrap(), 1, 1);
    r.issue(1, 8)?;
    assert_eq!(r.lane.stats().outstanding, 1);
    r.retire(1);
    assert_eq!(r.lane.stats().cancelled, 1);
    r.request(7, 2, b.file_block(0, 0, 0).unwrap(), 2, 2);
    r.issue(2, 8)?;
    tx.send(())?;
    assert_eq!(wait(&mut r, 3), [(7, 2)]);
    assert!(r.ready(7, 1).is_none());
    assert!(r.ready(7, 2).unwrap().iter().all(|&x| x == 200));
    r.retire(2);
    assert!(r.poll(4).is_empty());
    assert_eq!(r.lane.stats().reserved_bytes, 0);
    Ok(())
}

#[test]
fn late_batch_neither_stages_expired_tiles_nor_releases_its_budget_early() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let src = cook(dir.path(), 1024, 31)?;
    let io = IoPool::new(1, Default::default())?;
    let mut r = TileReads::new(&io);
    for x in 0..4 {
        r.request(x, 1, src.file_block(0, x, 0).unwrap(), 1, 0);
    }
    r.issue(0, 1)?;
    // Three keys expire before we poll. Their buffers are still owned by
    // the first ticket. No capacity for a second ticket under a 4-tile cap.
    for x in [0, 4] {
        r.request(x, 1, src.file_block(0, x, 0).unwrap(), 1, GRACE);
    }
    r.issue(GRACE + 1, 1)?;
    assert_eq!(r.stats.expired_tiles, 3);
    assert_eq!(r.stats.pending, 2);
    assert_eq!(r.lane.stats().submitted, 1);
    assert_eq!(wait(&mut r, GRACE + 1), [(0, 1)]);
    r.issue(GRACE + 1, 1)?;
    assert_eq!(r.lane.stats().submitted, 2);
    // Both the completed page and a late IO completion are now stale.
    let after_pause = 2 * GRACE + 1;
    assert!(wait(&mut r, after_pause).is_empty());
    r.issue(after_pause, 1)?;
    assert_eq!(r.stats.expired_tiles, 5);
    assert_eq!(r.stats.pending, 0);
    assert_eq!(r.stats.ready_bytes, 0);
    Ok(())
}

#[test]
fn transient_file_errors_retry_but_missing_archives_do_not_spin() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let src = cook(dir.path(), 512, 55)?;
    let (path, block) = src.file_block(0, 0, 0).unwrap();
    let late: Arc<Path> = dir.path().join("late.vtex").into();
    let missing: Arc<Path> = dir.path().join("missing.vtex").into();
    let io = IoPool::new(1, Default::default())?;
    let mut r = TileReads::new(&io);
    r.request(1, 1, (&late, block), 1, 0);
    r.request(2, 2, (&missing, block), 1, 0);
    r.issue(0, 1)?;
    assert!(wait(&mut r, 1).is_empty());
    fs::copy(path, &late)?;
    r.issue(1, 1)?;
    assert_eq!(wait(&mut r, 2), [(1, 1)]);
    assert!(r.ready(1, 1).unwrap().iter().all(|&b| b == 55));
    r.installed(1, 2);
    for frame in 2..8 {
        r.request(2, 2, (&missing, block), 1, frame);
        r.issue(frame, 1)?;
        assert!(wait(&mut r, frame).is_empty());
    }
    assert_eq!(r.stats.pending, 0);
    assert_eq!(r.lane.stats().submitted, 2 + 1 + u64::from(MAX_RETRIES));
    assert_eq!(r.stats.failed_tiles, 1);
    Ok(())
}
