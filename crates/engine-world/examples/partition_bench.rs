//! CPU-only streaming probe. Timing starts after writing the fixtures. The OS
//! page cache may be warm. Every measured call must respect the row cap.
use anyhow::{Result, ensure};
use engine_world::{
    BLOCK_ENTITY_CAPACITY, ChunkBlueprint, EntitySpawnDesc, StreamSources, StreamingConfig, World,
};
use glam::{DVec3, IVec3};
use std::{
    fs,
    io::BufWriter,
    time::{Duration, Instant},
};

fn main() -> Result<()> {
    const N: usize = 16;
    let mut args = std::env::args().skip(1);
    let count: usize = args.next().unwrap_or_else(|| "100000".into()).parse()?;
    ensure!(
        (N..=1_000_000).contains(&count) && count.is_multiple_of(N),
        "choose a multiple of 16 up to 1000000"
    );
    let workers = args.next().unwrap_or_else(|| "4".into()).parse()?;
    let format = args.next().unwrap_or_else(|| "wcell".into());
    ensure!(
        matches!(format.as_str(), "json" | "wcell"),
        "use json or wcell"
    );
    let cfg = StreamingConfig {
        io_workers: workers,
        chunk_size_m: 32.,
        max_spawns_per_frame: 2048,
        ..Default::default()
    };
    let blocks = (count / N).div_ceil(BLOCK_ENTITY_CAPACITY) * N;
    let mut w = World::new(cfg, blocks.div_ceil(16) as u32 + 1)?;
    let dir = std::env::temp_dir().join(format!("partition-bench-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let mut files = vec![];
    let mut size = 0;
    for i in 0..N {
        let coord = IVec3::new((i % 4) as i32, 0, (i / 4) as i32);
        let path = dir.join(format!("{i}.{format}"));
        let row = EntitySpawnDesc {
            world_position: w.chunk_origin(coord) + DVec3::ONE,
            ..Default::default()
        };
        let bp = ChunkBlueprint {
            coord,
            detail_entities: vec![row; count / N],
            ..Default::default()
        };
        let mut out = BufWriter::new(fs::File::create_new(&path)?);
        if format == "json" {
            serde_json::to_writer(&mut out, &bp)?;
        } else {
            bp.write_binary(&mut out)?;
        }
        std::io::Write::flush(&mut out)?;
        drop(out);
        size += fs::metadata(&path)?.len();
        w.register_chunk_file(coord, path.clone());
        files.push(path);
    }
    let start = Instant::now();
    let mut samples = vec![];
    let mut peak = 0;
    let mut built = 0;
    loop {
        let now = Instant::now();
        let s = w.stream_frame(StreamSources::camera(DVec3::ZERO))?;
        let ms = now.elapsed().as_secs_f64() * 1000.;
        peak = peak.max(s.committed_entities);
        built += s.committed_entities;
        ensure!(
            s.committed_entities as usize <= cfg.max_spawns_per_frame,
            "row cap exceeded"
        );
        if s.committed_entities > 0 {
            samples.push(ms);
        } else {
            std::thread::yield_now();
        }
        if s.deferred_transitions == 0 {
            ensure!(
                s.total_entities as usize == count
                    && built == s.total_entities
                    && s.active_chunks as usize == N,
                "incomplete publication"
            );
            break;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(60),
            "streaming stalled"
        );
    }
    let total = start.elapsed().as_secs_f64() * 1000.;
    samples.sort_by(f64::total_cmp);
    println!(
        "{format} rows={count} workers={workers} bytes={size} total_ms={total:.3} builds={} peak_rows={peak} p95_ms={:.3} max_ms={:.3}",
        samples.len(),
        samples[(samples.len() * 95).div_ceil(100) - 1],
        samples.last().unwrap()
    );
    for path in files {
        fs::remove_file(path)?;
    }
    fs::remove_dir(dir)?;
    Ok(())
}
