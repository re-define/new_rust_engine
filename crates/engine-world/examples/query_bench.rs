//! Serial page scheduler probe. Compile and warm up before timing. Every run
//! checks all entities, including the rows that should remain untouched.
use anyhow::{Result, ensure};
use engine_world::{BLOCK_ENTITY_CAPACITY, EntitySpawnDesc, Schedule, SystemContext, World};
use std::time::Instant;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let count = args
        .next()
        .map(|v| v.parse::<usize>())
        .transpose()?
        .unwrap_or(100_000);
    let samples = args
        .next()
        .map(|v| v.parse::<usize>())
        .transpose()?
        .unwrap_or(120);
    ensure!(
        (1..=1_000_000).contains(&count)
            && (1..=100_000).contains(&samples)
            && args.next().is_none(),
        "usage: query_bench [entities: 1..=1000000] [samples: 1..=100000]"
    );
    let mib = count.div_ceil(BLOCK_ENTITY_CAPACITY).div_ceil(16) + 2;
    let mut world = World::new(Default::default(), mib.try_into()?)?;
    let ids =
        world.spawn_batch((0..count).map(|_| (EntitySpawnDesc::default(), (0_u32, 1_u16))))?;
    // Eight stable signatures sharing the same two columns.
    for (i, &id) in ids.iter().enumerate() {
        if i & 1 != 0 {
            world.insert_component(id, 0_i8);
        }
        if i & 2 != 0 {
            world.insert_component(id, 0_i16);
        }
        if i & 4 != 0 {
            world.insert_component(id, 0_i32);
        }
    }
    let mut schedule = Schedule::default();
    let node = schedule.add_with::<u32, u16>(|_, pos, vel, _, _| *pos += u32::from(*vel));
    schedule.set_active_only(node, true);
    let mut expected = vec![0u32; count];
    const WARMUP: usize = 8;
    for pattern in ["dense", "clustered", "scattered"] {
        let mut active = 0;
        for (i, &id) in ids.iter().enumerate() {
            let on = match pattern {
                "dense" => true,
                "clustered" => i < count.div_ceil(100),
                _ => i.is_multiple_of(100),
            };
            world.set_entity_sim_active(id, on);
            if on {
                active += 1;
                expected[i] += (samples + WARMUP) as u32;
            }
        }
        ensure!(world.query_active::<u32>().count() == active);
        let mut us = Vec::with_capacity(samples);
        for iteration in 0..samples + WARMUP {
            let start = Instant::now();
            schedule.run(&mut world, SystemContext::default())?;
            let elapsed = start.elapsed().as_secs_f64() * 1e6;
            if iteration >= WARMUP {
                us.push(elapsed);
            }
        }
        for (&id, value) in ids.iter().zip(&expected) {
            ensure!(
                world.component::<u32>(id) == Some(value),
                "mismatch in {pattern} for {id:?}"
            );
        }
        us.sort_by(f64::total_cmp);
        let percentile = |p: usize| us[(samples * p).div_ceil(100) - 1];
        println!(
            "pattern={pattern} rows={count} active={active} samples={samples} p50_us={:.2} p95_us={:.2} p99_us={:.2}",
            percentile(50),
            percentile(95),
            percentile(99)
        );
    }
    Ok(())
}
