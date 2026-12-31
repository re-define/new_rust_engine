//! CPU barrier probe. Leave one actor per original block in place and move
//! the others across a cell boundary, then return, checking every handle.
use anyhow::{Result, ensure};
use engine_core::{AssetId, EntityTags};
use engine_world::{BLOCK_ENTITY_CAPACITY, EntitySpawnDesc, MeshComponent, World};
use glam::{DVec3, Quat};
use std::time::Instant;

fn main() -> Result<()> {
    const BLOCKS: usize = 24;
    let mut args = std::env::args().skip(1);
    let samples = args
        .next()
        .map(|s| s.parse::<usize>())
        .transpose()?
        .unwrap_or(40);
    let pattern = args.next().unwrap_or_else(|| "grouped".into());
    ensure!(
        (1..=100_000).contains(&samples)
            && matches!(pattern.as_str(), "grouped" | "interleaved" | "disjoint")
            && args.next().is_none(),
        "usage: migration_bench [samples: 1..=100000] [grouped|interleaved|disjoint]"
    );
    let mut w = World::new(Default::default(), 4)?;
    let tags = EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED;
    // Round-robin actors across twelve independent pairs in the no-locality case.
    let lanes = if pattern == "disjoint" { 12 } else { 1 };
    let mut handles = Vec::with_capacity(BLOCKS * BLOCK_ENTITY_CAPACITY);
    for i in 0..BLOCKS * BLOCK_ENTITY_CAPACITY {
        let home = DVec3::ONE + DVec3::Z * (256 * (i % lanes)) as f64;
        let axis = if pattern == "interleaved" && i % 2 != 0 {
            DVec3::Z
        } else {
            DVec3::X
        };
        let mobile = !(i / lanes).is_multiple_of(BLOCK_ENTITY_CAPACITY);
        let id = w.spawn(EntitySpawnDesc {
            tags,
            mesh: AssetId(11),
            world_position: home,
            ..Default::default()
        })?;
        handles.push((
            id,
            w.location(id).unwrap().archetype_row(),
            home,
            mobile.then_some(home + axis * 136.0),
        ));
    }
    let mut times = Vec::with_capacity(samples);
    let mut whole = Vec::with_capacity(samples);
    let mut peak = 0;
    for step in 0..(4 + samples) {
        let far = step % 2 == 0;
        let frame = Instant::now();
        // Reverse write order to exercise deterministic migration ordering.
        for &(id, _, home, away) in handles.iter().rev() {
            if let Some(target) = away {
                w.set_world_transform(id, if far { target } else { home }, Quat::IDENTITY, None);
            }
        }
        let start = Instant::now();
        let moved = w.migrate_dirty()?;
        let us = start.elapsed().as_secs_f64() * 1e6;
        let total = frame.elapsed().as_secs_f64() * 1e6;
        ensure!(moved as usize == handles.len() - BLOCKS);
        if step >= 4 {
            times.push(us);
            whole.push(total);
        }
        peak = peak.max(w.arena().used_blocks_count());
        for &(id, addr, home, away) in &handles {
            let expected = if far { away.unwrap_or(home) } else { home };
            ensure!(w.world_position(id) == Some(expected));
            ensure!(w.location(id).unwrap().archetype_row() == addr);
            ensure!(w.component::<MeshComponent>(id) == Some(&MeshComponent(AssetId(11))));
        }
        w.advance_message_epoch();
    }
    times.sort_by(f64::total_cmp);
    whole.sort_by(f64::total_cmp);
    let median = |v: &[f64]| (v[(samples - 1) / 2] + v[samples / 2]) * 0.5;
    println!(
        "pattern={pattern} actors={} moved={} peak_blocks={peak} barrier_us={:.2} p95_us={:.2} with_writes_us={:.2}",
        handles.len(),
        handles.len() - BLOCKS,
        median(&times),
        times[(samples * 95).div_ceil(100) - 1],
        median(&whole)
    );
    Ok(())
}
