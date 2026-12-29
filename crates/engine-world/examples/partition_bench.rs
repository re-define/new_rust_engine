//! CPU-only streaming probe. Timing starts after writing the fixtures. The OS
//! page cache may be warm. Every measured call must respect the row cap.
use anyhow::{Result, ensure};
use engine_core::{AssetId, EntityTags};
use engine_world::{
    BLOCK_ENTITY_CAPACITY, ChunkBlueprint, EntitySpawnDesc, MaterialComponent, MeshComponent,
    ShadowComponent, StreamSources, StreamingConfig, World,
};
use glam::{DVec3, IVec3};
use std::{
    fs,
    hint::black_box,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const CHUNK_COUNT: usize = 16;

struct BenchArgs {
    count: usize,
    workers: usize,
    format: String,
    profile: String,
}

fn parse_args() -> Result<BenchArgs> {
    let mut args = std::env::args().skip(1);
    let count: usize = args.next().unwrap_or_else(|| "100000".into()).parse()?;
    ensure!(
        (CHUNK_COUNT..=1_000_000).contains(&count) && count.is_multiple_of(CHUNK_COUNT),
        "choose a multiple of 16 up to 1000000"
    );
    let workers = args.next().unwrap_or_else(|| "4".into()).parse()?;
    let format = args.next().unwrap_or_else(|| "wcell".into());
    ensure!(
        matches!(format.as_str(), "json" | "wcell"),
        "use json or wcell"
    );
    let profile = args.next().unwrap_or_else(|| "spatial".into());
    ensure!(
        matches!(profile.as_str(), "spatial" | "mesh" | "linked") && args.next().is_none(),
        "usage: partition_bench [rows] [workers] [json|wcell] [spatial|mesh|linked]"
    );
    Ok(BenchArgs {
        count,
        workers,
        format,
        profile,
    })
}

fn write_fixtures(w: &mut World, dir: &Path, args: &BenchArgs) -> Result<(Vec<PathBuf>, u64)> {
    fs::create_dir_all(dir)?;
    let mut files = Vec::with_capacity(CHUNK_COUNT);
    let mut size = 0;
    for i in 0..CHUNK_COUNT {
        let coord = IVec3::new((i % 4) as i32, 0, (i / 4) as i32);
        let path = dir.join(format!("{i}.{}", args.format));
        let mut row = EntitySpawnDesc {
            world_position: w.chunk_origin(coord) + DVec3::ONE,
            ..Default::default()
        };
        if args.profile != "spatial" {
            row.mesh = AssetId(11);
            row.material = AssetId(12);
            row.tags
                .insert(EntityTags::CAST_SHADOW | EntityTags::CLUSTER_LOD);
        }
        let bp = ChunkBlueprint {
            coord,
            detail_entities: vec![row; args.count / CHUNK_COUNT],
            ..Default::default()
        };
        let mut out = BufWriter::new(fs::File::create_new(&path)?);
        let info = if args.format == "json" {
            serde_json::to_writer(&mut out, &bp)?;
            None
        } else {
            Some(bp.write_binary(&mut out)?)
        };
        out.flush()?;
        drop(out);
        size += fs::metadata(&path)?.len();
        w.register_chunk_file(coord, path.clone(), info)?;
        files.push(path);
    }
    Ok((files, size))
}

fn run_streaming_convergence(
    w: &mut World,
    cfg: StreamingConfig,
    args: &BenchArgs,
    size: u64,
) -> Result<()> {
    let start = Instant::now();
    let mut samples = Vec::new();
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
                s.total_entities as usize == args.count
                    && built == s.total_entities
                    && s.activated_chunks as usize == CHUNK_COUNT,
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
        "{} rows={} workers={} bytes={size} total_ms={total:.3} builds={} peak_rows={peak} p95_ms={:.3} max_ms={:.3}",
        args.format,
        args.count,
        args.workers,
        samples.len(),
        samples[(samples.len() * 95).div_ceil(100) - 1],
        samples.last().unwrap()
    );
    Ok(())
}

fn verify_mesh_profile(w: &mut World, cfg: StreamingConfig, args: &BenchArgs) -> Result<()> {
    let count = args.count;
    let pages = w.component_page_stats();
    ensure!(pages.rows == count && pages.runtime_pages == 0);
    ensure!(
        w.query3::<MeshComponent, MaterialComponent, ShadowComponent>()
            .filter(|(_, mesh, material, shadow)| mesh.0 == AssetId(11)
                && material.0 == AssetId(12)
                && shadow.cast)
            .count()
            == count
    );
    bench_activation(w, count)?;
    w.insert_resource(StreamingConfig {
        loading_range_m: 36.0,
        preload_margin_m: 200.0,
        ring_hysteresis_m: 0.0,
        ..cfg
    });
    let mixed = w.update_streaming(DVec3::ZERO)?;
    ensure!(
        mixed.loaded_chunks > 0
            && mixed.activated_chunks > 0
            && mixed.total_entities as usize == count
    );
    bench_activation(w, count)?;
    let tick = w.change_tick();
    ensure!(w.delta::<MeshComponent>(0).added().count() == count);
    // Exercise unloading independently of hierarchy insertion order.
    let parent = if args.profile == "linked" {
        let root = w.spawn(EntitySpawnDesc {
            tags: EntityTags::PERSISTENT,
            ..Default::default()
        })?;
        let mut ids: Vec<_> = w.query::<MeshComponent>().map(|(id, _)| id).collect();
        ids.sort_unstable();
        for id in ids {
            ensure!(w.attach(id, root));
        }
        ensure!(w.children(root).count() == count);
        Some(root)
    } else {
        None
    };
    let mut times = Vec::with_capacity(CHUNK_COUNT);
    for i in 0..CHUNK_COUNT {
        let coord = IVec3::new((i % 4) as i32, 0, (i / 4) as i32);
        let start = Instant::now();
        w.unload_chunk(coord);
        times.push(start.elapsed().as_secs_f64() * 1000.);
    }
    if let Some(root) = parent {
        ensure!(w.children(root).next().is_none());
        w.despawn(root);
    }
    let remaining = w.component_page_stats();
    ensure!(
        remaining.rows == 0 && remaining.cell_pages == 0 && w.query::<MeshComponent>().count() == 0,
        "retired cell still visible"
    );
    if let Some(ids) = w.removed::<MeshComponent>(tick).iter() {
        ensure!(ids.count() == count);
    } else {
        ensure!(count > 4096);
    }
    println!(
        "{} pages={} cached_after={} retirement_ms={:.3} slowest_cell_ms={:.3}",
        args.profile,
        pages.cell_pages,
        remaining.cached_pages,
        times.iter().sum::<f64>(),
        times.iter().copied().fold(0., f64::max)
    );
    Ok(())
}

fn main() -> Result<()> {
    let args = parse_args()?;
    let cfg = StreamingConfig {
        io_workers: args.workers,
        chunk_size_m: 32.,
        max_spawns_per_frame: 2048,
        ..Default::default()
    };
    let blocks = (args.count / CHUNK_COUNT).div_ceil(BLOCK_ENTITY_CAPACITY) * CHUNK_COUNT;
    let mut w = World::new(cfg, blocks.div_ceil(16) as u32 + 1)?;
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("partition-bench-{}", std::process::id()));
    let (files, size) = write_fixtures(&mut w, &dir, &args)?;
    run_streaming_convergence(&mut w, cfg, &args, size)?;
    if args.profile != "spatial" {
        verify_mesh_profile(&mut w, cfg, &args)?;
    }
    for path in files {
        fs::remove_file(path)?;
    }
    fs::remove_dir(dir)?;
    Ok(())
}

/// Run both paths in alternating order over identical mesh rows. Compare the
/// actual id sequence once before timing the same checksum on each iteration.
fn bench_activation(w: &World, count: usize) -> Result<()> {
    let by_page = || w.query_activated::<MeshComponent>();
    let by_row = || {
        w.query::<MeshComponent>()
            .filter(|(id, _)| w.is_entity_activated(*id))
    };
    ensure!(by_page().map(|(id, _)| id).eq(by_row().map(|(id, _)| id)));
    let sample = |page: bool| {
        let start = Instant::now();
        let key = |(id, mesh): (engine_core::EntityId, &MeshComponent)| id.to_u64() ^ mesh.0.0;
        let checksum: u64 = if page {
            by_page().map(key).fold(0, u64::wrapping_add)
        } else {
            by_row().map(key).fold(0, u64::wrapping_add)
        };
        black_box(checksum);
        start.elapsed()
    };
    let [mut rows, mut pages] = [[Duration::ZERO; 31]; 2];
    for (n, (row, page)) in rows.iter_mut().zip(&mut pages).enumerate() {
        if n % 2 == 0 {
            *row = sample(false);
            *page = sample(true);
        } else {
            *page = sample(true);
            *row = sample(false);
        }
    }
    let [row, page] = [rows, pages].map(|mut t| {
        t.sort_unstable();
        t[15].as_secs_f64() * 1e6
    });
    println!(
        "activation rows={count} active={} row_us={row:.2} page_us={page:.2}",
        by_page().count()
    );
    Ok(())
}
