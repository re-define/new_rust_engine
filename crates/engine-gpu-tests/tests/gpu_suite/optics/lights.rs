//! Compare direct lighting against exhaustive evaluation with identical emitters and shadows.
use super::*;
use engine_render_core::{CameraExposure, DenoiseMode, DirectMode, LightSamples, LocalShadows};
use engine_world::LightComponent;

mod graph;
mod indirect;
mod visibility;

struct Samples {
    mean: [f32; 3],
    error: f32,
    delta: f32,
    last: Vec<u8>,
}

// Average RGB, per-channel absolute error and temporal difference in a
// fixed ROI. Keep at most two captures, independent of the frame count.
fn samples(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    exact: &[u8],
    radius: u32,
    warmup: usize,
) -> Result<Samples> {
    const COUNT: usize = 32;
    let mut mean = [0.; 3];
    let (mut error, mut delta) = (0_u64, 0_u64);
    let mut last = Vec::new();
    for t in 0..COUNT {
        let now = image(e, cam, phase, if t == 0 { warmup + 1 } else { 1 })?;
        for i in center_pixels(radius) {
            for c in 0..3 {
                mean[c] += f32::from(now[i + c]);
                error += u64::from(now[i + c].abs_diff(exact[i + c]));
                if t != 0 {
                    delta += u64::from(now[i + c].abs_diff(last[i + c]));
                }
            }
        }
        last = now;
    }
    let pixels = (4 * radius * radius) as f32;
    Ok(Samples {
        mean: mean.map(|sum| sum / (pixels * COUNT as f32)),
        error: error as f32 / (pixels * 3. * COUNT as f32),
        delta: delta as f32 / (pixels * 3. * (COUNT - 1) as f32),
        last,
    })
}

fn crowded_lights() -> Result<(EngineRuntime, CameraSnapshot, &'static str)> {
    fixture(RenderOptions {
        exposure: CameraExposure::Fixed { gain_ev: 0. },
        direct: DirectMode::Clustered,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        local_shadows: LocalShadows::Mega,
        shadow: ShadowMode::Mega,
        ..Default::default()
    })
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn odd_viewport_covers_the_last_row_with_and_without_visibility_jobs() -> Result<()> {
    const ODD: [u32; 2] = [641, 359];
    let (mut e, cam, phase) = fixture_sized(
        RenderOptions {
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            shadow: ShadowMode::Mega,
            denoise: DenoiseMode::Off,
            exposure: CameraExposure::Fixed { gain_ev: 0. },
            ..Default::default()
        },
        20.65,
        ODD,
    )?;
    let wall = e.assets.insert_named(
        "edge/matte",
        MaterialAsset {
            roughness: 0.96,
            ..Default::default()
        },
    );
    let cube = e.assets.insert_named("edge/box", primitives::unit_cube());
    e.world.spawn(EntitySpawnDesc {
        mesh: cube.id,
        material: wall.id,
        world_position: cam.world_pos + DVec3::Z * 4.,
        scale: Vec3::new(20., 20., 0.2),
        bounds_radius: 20.,
        ..Default::default()
    })?;
    spawn_light(
        &mut e,
        cam.world_pos + DVec3::Z,
        LightComponent::point([1., 0.7, 0.2], 42., 14., 0.).with_casts_shadows(true),
    )?;
    let mut draw = |mode, shadows| -> Result<_> {
        e.render_config.options.direct = mode;
        e.render_config.options.local_shadows = shadows;
        for _ in 0..10 {
            e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?;
        }
        let out = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
        let work = out.metrics.gpu_stream.mega_work;
        let jobs = out.metrics.gpu_stream.mega_traversal;
        assert_eq!(
            jobs.iter().sum::<u32>(),
            work[1],
            "lost or duplicated direct queries"
        );
        assert_eq!(
            jobs[0] + jobs[1],
            0,
            "automatic hardware mode pretraced a ray"
        );
        if shadows == LocalShadows::Contact {
            assert_eq!(jobs[3], work[1]);
        }
        eprintln!("odd extent {mode:?} {shadows:?} cells/queries/holes/shared={work:?}");
        Ok((out.rgba8.unwrap(), work))
    };
    let (reference, exact_work) = draw(DirectMode::Clustered, LocalShadows::Mega)?;
    assert_eq!(exact_work, [0; 4]);
    let [width, height] = ODD;
    assert_eq!(reference.len(), (width * height * 4) as usize);
    assert!(reference[reference.len() - 4] > 50);
    for (mode, shadow) in [
        (DirectMode::Mega, LocalShadows::Mega),
        (DirectMode::MegaFull, LocalShadows::Mega),
        (DirectMode::Mega, LocalShadows::Off),
        (DirectMode::MegaFull, LocalShadows::Contact),
    ] {
        let (result, [cells, queries, holes, shared]) = draw(mode, shadow)?;
        let stride = mode.sample_stride();
        assert_eq!(cells, width.div_ceil(stride) * height.div_ceil(stride));
        assert_eq!(holes + shared, width * height);
        if stride == 1 {
            assert_eq!(holes, 0);
        }
        if shadow == LocalShadows::Off {
            assert_eq!(queries, 0);
        } else {
            assert_eq!(queries, cells);
        }
        let worst = reference
            .iter()
            .zip(&result)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(worst <= 3, "{mode:?} {shadow:?} max error={worst}");
    }
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn direct_estimators_share_shadow_visibility_and_caster_coverage() -> Result<()> {
    use engine_assets::{
        MaterialGraph,
        material_graph::{Input, Node},
    };
    let (mut e, cam, phase) = fixture(RenderOptions {
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        shadow: ShadowMode::Mega,
        ..Default::default()
    })?;
    let assets = e.assets.clone();
    let cube = assets.insert_named("visibility/cube", primitives::unit_cube());
    let matte = assets.insert_named(
        "visibility/matte",
        MaterialAsset {
            roughness: 0.95,
            ..Default::default()
        },
    );
    let cutout = MaterialAsset {
        alpha_cutoff: 0.5,
        program: Some(
            MaterialGraph {
                nodes: vec![Node::Input(Input::Parameter), Node::Channel(0, 3)],
                opacity: Some(1),
                ..Default::default()
            }
            .compile()?,
        ),
        ..Default::default()
    };
    let blocker = assets.insert_named("visibility/cutout", cutout.clone());
    for (p, scale, m) in [
        (DVec3::Z * 4., Vec3::new(12., 12., 0.25), matte.id),
        (
            DVec3::new(1.5, 0., 2.4),
            Vec3::new(1.2, 3., 0.6),
            blocker.id,
        ),
    ] {
        spawn_traditional(
            &mut e,
            EntitySpawnDesc {
                mesh: cube.id,
                material: m,
                world_position: cam.world_pos + p,
                scale,
                bounds_radius: scale.max_element(),
                ..Default::default()
            },
            true,
        )?;
    }
    let lamp = |e: &mut EngineRuntime, x, y, power| {
        spawn_light(
            e,
            cam.world_pos + DVec3::new(x, y, 1.),
            LightComponent::point([1., 0.75, 0.5], power, 10., 0.03).with_casts_shadows(true),
        )
    };
    lamp(&mut e, 3., 0., 36.)?;
    let blocked = capture(&mut e, &cam, phase, 12)?;
    e.render_config.options.direct = DirectMode::Clustered;
    let reference = capture(&mut e, &cam, phase, 8)?;
    e.render_config.options.local_shadows = LocalShadows::Off;
    let lit = capture(&mut e, &cam, phase, 8)?;
    e.render_config.options.local_shadows = LocalShadows::Mega;
    let mut hole = cutout;
    hole.parameter[3] = 0.;
    assets.insert_with_id(blocker.id, hole);
    let transparent = capture(&mut e, &cam, phase, 8)?;
    println!(
        "Shadowed mega {blocked:?}, exact {reference:?}, disabled {lit:?}, cutout {transparent:?}"
    );
    assert!(reference[0] + 50. < lit[0] && blocked[0] + 50. < lit[0]);
    assert!((0..3).all(|i|(blocked[i]-reference[i]).abs()<3. && (lit[i]-transparent[i]).abs()<4.));
    for i in 0..12 {
        lamp(
            &mut e,
            -2. + i as f64 * 0.35,
            ((i * 5) % 9) as f64 * 0.28 - 1.,
            2. + i as f32 * 0.35,
        )?;
    }
    let exact = capture(&mut e, &cam, phase, 15)?;
    e.render_config.options.direct = DirectMode::Mega;
    let mut mean = [0.; 3];
    for _ in 0..16 {
        let c = capture(&mut e, &cam, phase, 2)?;
        for i in 0..3 {
            mean[i] += c[i] / 16.;
        }
    }
    println!("13 lights, exact {exact:?}, sampled mean {mean:?}");
    assert!((0..3).all(|i| (exact[i] - mean[i]).abs() < 8.));
    // Keep sky and GI deterministic to isolate the sampled direct term.
    let mut drift = |cold| -> Result<f64> {
        let step = if cold {
            FrameInput::WARMUP.with_camera_cut()
        } else {
            FrameInput::WARMUP
        };
        let mut previous = Vec::<u8>::new();
        let mut sum = 0u64;
        for t in 0..32 {
            if let Some(now) = e.step_frame(cam.clone(), step, t >= 16, None, phase)?.rgba8 {
                sum += now
                    .iter()
                    .zip(&previous)
                    .map(|(a, b)| u64::from(a.abs_diff(*b)))
                    .sum::<u64>();
                previous = now;
            }
        }
        Ok(sum as f64 / (15. * 3. * f64::from(SIZE[0] * SIZE[1])))
    };
    let raw = drift(true)?;
    let filtered = drift(false)?;
    println!("13 lights frame-to-frame error without TAA {raw:.4} -> {filtered:.4}");
    assert!(filtered < raw);
    Ok(())
}

fn check_direct_history_camera_cut(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<()> {
    let mut cut = false;
    for i in 0..24 {
        // Per-pixel denoisers on other signals must not disable MegaLights.
        e.render_config.options.denoise = if i < 16 {
            DenoiseMode::Off
        } else {
            DenoiseMode::RelaxAtrous
        };
        let step = if i == 6 {
            FrameInput::WARMUP.with_camera_cut()
        } else {
            FrameInput::WARMUP
        };
        let stats = e
            .step_frame(cam.clone(), step, false, None, phase)?
            .metrics
            .gpu_stream;
        let [fresh, temporal, cubic, recovered] = stats.direct_history;
        assert!(fresh > 0);
        if temporal == 0 {
            assert_eq!([cubic, recovered, stats.mega_guidance[0]], [0; 3]);
            assert!((6..12).contains(&i));
            cut = true;
        }
        if i >= 12 {
            assert!(cut && temporal > 0 && cubic > 0 && stats.mega_guidance[0] > 0);
        }
    }
    Ok(())
}

fn check_dominant_visibility_switch(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    lamps: [i32; 96],
    ids: Vec<engine_core::EntityId>,
    spawn_block: impl Fn(&mut EngineRuntime) -> Result<engine_core::EntityId>,
) -> Result<[f32; 3]> {
    // Leave a bright lamp on the right, plus 48 weak lamps on the left.
    // A single light changing visibility can dominate the entire receiver.
    let mut keep = Vec::new();
    for (i, id) in lamps.into_iter().zip(ids) {
        if i % 2 == 1 || i == 32 {
            let (color, power) = if i == 32 {
                ([1., 0.03, 0.01], 36.)
            } else {
                ([0.03, 0.2, 1.], 0.45)
            };
            e.world.insert_component(
                id,
                LightComponent::point(color, power, 10., 0.025).with_casts_shadows(true),
            );
            keep.push(id);
        } else {
            e.world.despawn(id);
        }
    }
    let open_ref = capture(e, cam, phase, 6)?;
    e.render_config.options.direct = DirectMode::Mega;
    capture(e, cam, phase, 16)?;
    let cover = spawn_block(e)?;
    let closed_first = capture(e, cam, phase, 1)?;
    let closed = capture(e, cam, phase, 16)?;
    e.world.despawn(cover);
    let open_first = capture(e, cam, phase, 1)?;
    let open = capture(e, cam, phase, 16)?;
    println!(
        "Dominant closed {closed_first:?} -> {closed:?}, open {open_first:?} -> {open:?} vs {open_ref:?}"
    );
    assert!(open_ref[0] > closed[0] + 80.);
    assert!((open_first[0] - open_ref[0]).abs() < 7. && (closed_first[0] - closed[0]).abs() < 5.);
    for id in keep {
        e.world.despawn(id);
    }
    capture(e, cam, phase, 1)
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn dense_lighting_tracks_visibility_and_rejects_removed_lights() -> Result<()> {
    let (mut e, cam, phase) = crowded_lights()?;
    let mat = e.assets.insert_named(
        "dense/matte",
        MaterialAsset {
            roughness: 0.84,
            base_color: [0.64, 0.64, 0.64, 1.],
            ..Default::default()
        },
    );
    panel(&mut e, &cam, mat.id, 4., 22.)?;
    let mesh = e
        .assets
        .insert_named("dense/block", primitives::unit_cube());
    // The camera can see the center. Its shadow rays can see just one bank.
    let spawn_block = |e: &mut EngineRuntime| {
        spawn_traditional(
            e,
            EntitySpawnDesc {
                world_position: cam.world_pos + DVec3::new(1.14, 0., 2.35),
                mesh: mesh.id,
                material: mat.id,
                scale: Vec3::new(1.4, 6., 0.2),
                bounds_radius: 6.,
                ..Default::default()
            },
            true,
        )
    };
    let block = spawn_block(&mut e)?;
    let dark = capture(&mut e, &cam, phase, 8)?;
    let mut ids = Vec::new();
    // Shuffle the two banks so no light ordering can separate the colors
    // into different strata and make the estimate artificially exact.
    let mut lamps: [i32; 96] = std::array::from_fn(|i| i as i32);
    let mut random = 19237_u32;
    for i in (1..lamps.len()).rev() {
        random = random.wrapping_mul(1664525).wrapping_add(1013904223);
        lamps.swap(i, ((random >> 8) as usize) % (i + 1));
    }
    for i in lamps {
        let side = if i % 2 == 0 { 1. } else { -1. };
        let x = side * (1.6 + 0.17 * f64::from((i / 2) % 8));
        let y = 0.5 * f64::from(i / 16) - 1.25;
        let color = if side > 0. {
            [1., 0.18, 0.03]
        } else {
            [0.04, 0.48, 1.]
        };
        ids.push(spawn_light(
            &mut e,
            cam.world_pos + DVec3::new(x, y, 0.65),
            LightComponent::point(color, 0.45, 10., 0.025).with_casts_shadows(true),
        )?);
    }
    let frame = image(&mut e, &cam, phase, 10)?;
    let exact = center_mean(&frame, 20);
    e.render_config.options.direct = DirectMode::Mega;
    // Changing budget in place keeps the same physical lights and receiver.
    for budget in [LightSamples::One, LightSamples::Two] {
        e.render_config.options.light_samples = budget;
        let s = samples(&mut e, &cam, phase, &frame, 20, 32)?;
        let gpu = e
            .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
            .metrics
            .gpu_stream;
        let [base, rays, _, _] = gpu.mega_work;
        println!(
            "DI {budget:?} mean {:?} reference {exact:?}, delta {}, rays {rays} for {} cells",
            s.mean, s.delta, base
        );
        assert!(rays > 0 && rays <= base * budget as u32);
        assert!(gpu.mega_guidance[0] > 0 && gpu.direct_history[1] > 0);
        assert!((0..3).all(|i| (s.mean[i] - exact[i]).abs() < 9.));
    }
    e.render_config.options.light_samples = LightSamples::Four;
    let Samples {
        mean: filtered,
        delta: residual,
        ..
    } = samples(&mut e, &cam, phase, &frame, 20, 24)?;
    let gpu = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream;
    let [guided, visible, hidden, merged] = gpu.mega_guidance;
    let [fresh, reused, bicubic, recovered] = gpu.direct_history;
    println!(
        "Guide {:?}, history {:?}, 96 lamps exact {exact:?}, sampled {filtered:?}, delta {residual:.3}",
        gpu.mega_guidance, gpu.direct_history
    );
    assert!(guided > 0 && visible > 0 && hidden > 0 && merged > 0);
    assert!(fresh > 0 && reused > 0 && bicubic > 0 && bicubic <= reused && recovered <= reused);
    assert_eq!(gpu.gather_history, [0; 4]);
    assert_eq!(gpu.reflection_resampling, [0; 4]);
    check_direct_history_camera_cut(&mut e, &cam, phase)?;
    e.world.despawn(block);
    let first = capture(&mut e, &cam, phase, 1)?;
    let after = capture(&mut e, &cam, phase, 11)?;
    e.render_config.options.direct = DirectMode::Clustered;
    let unblocked = capture(&mut e, &cam, phase, 8)?;
    e.render_config.options.direct = DirectMode::Mega;
    capture(&mut e, &cam, phase, 16)?;
    // Switch a single emitter in a tile with many competing visibility bits.
    assert!(e.world.insert_component(
        ids[0],
        LightComponent::point([1., 0.04, 0.01], 65., 10., 0.025).with_casts_shadows(true)
    ));
    let flash = image(&mut e, &cam, phase, 1)?;
    let first_flash = center_mean(&flash, 20);
    e.render_config.options.direct = DirectMode::Clustered;
    let truth = image(&mut e, &cam, phase, 8)?;
    let exact_flash = center_mean(&truth, 20);
    let flash_error = center_pixels(20)
        .map(|i| i32::from(flash[i].abs_diff(truth[i])))
        .sum::<i32>() as f32
        / 1600.;
    println!("Flash {first_flash:?} exact {exact_flash:?}, red MAE {flash_error:.3}");
    assert!(exact_flash[0] > unblocked[0] + 15.);
    assert!((first_flash[0] - exact_flash[0]).abs() < 8.);

    let removed = check_dominant_visibility_switch(&mut e, &cam, phase, lamps, ids, spawn_block)?;
    println!("Revealed {first:?} -> {after:?} vs {unblocked:?}, removed {removed:?} vs {dark:?}");
    assert!(exact[2] > exact[0] + 30. && unblocked[0] > exact[0] + 30.);
    assert!((0..3).all(|i| (filtered[i] - exact[i]).abs() < 5.));
    assert!((0..3).all(|i| (after[i] - unblocked[i]).abs() < 6.));
    assert!((first[0] - unblocked[0]).abs() < 9.);
    assert!(flash_error < 7.);
    assert!(residual < 1.4);
    assert!((0..3).all(|i| (removed[i] - dark[i]).abs() < 3.));
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn glossy_receiver_follows_a_small_light_in_a_crowd() -> Result<()> {
    let (mut e, cam, phase) = crowded_lights()?;
    let steel = e.assets.insert_named(
        "dense/steel",
        MaterialAsset {
            roughness: 0.19,
            metallic: 0.91,
            base_color: [0.76, 0.82, 0.87, 1.],
            ..Default::default()
        },
    );
    panel(&mut e, &cam, steel.id, 4., 22.)?;
    let lamp =
        |color, power| LightComponent::point(color, power, 8., 0.025).with_casts_shadows(true);
    // The ring supplies most of the total flux but lies outside the narrow
    // highlight in the center. A small lamp owns the highlight.
    for i in 0..64 {
        let a = i as f64 * 2.39996323;
        let radius = 1.4 + (i * 7 % 9) as f64 * 0.13;
        spawn_light(
            &mut e,
            cam.world_pos + DVec3::new(radius * a.cos(), radius * a.sin(), 1.),
            lamp([0.3, 0.45, 0.6], 0.55),
        )?;
    }
    let key = spawn_light(
        &mut e,
        cam.world_pos + DVec3::Z,
        lamp([1., 0.05, 0.02], 0.18),
    )?;
    let exact = image(&mut e, &cam, phase, 11)?;
    let reference = center_mean(&exact, 5);
    e.render_config.options.direct = DirectMode::Mega;
    let Samples {
        error,
        delta: change,
        last,
        ..
    } = samples(&mut e, &cam, phase, &exact, 16, 32)?;
    let warm = center_mean(&last, 5);
    assert_eq!(
        e.world.insert_batch([(key, lamp([0.03, 0.1, 1.], 0.75))]),
        1
    );
    let first = center_mean(&image(&mut e, &cam, phase, 1)?, 5);
    let settled = center_mean(&image(&mut e, &cam, phase, 7)?, 5);
    e.render_config.options.direct = DirectMode::Clustered;
    let blue = center_mean(&image(&mut e, &cam, phase, 9)?, 5);
    println!(
        "Glossy 65 lights, exact {reference:?} vs {warm:?}, absolute error {error:.3}, frame delta {change:.3}"
    );
    println!("Glossy switch, first {first:?} f8 {settled:?} exact {blue:?}");
    assert!(reference[0] > reference[2] + 30. && blue[2] > blue[0] + 30.);
    assert!(error < 4. && change < 1.5);
    assert!((first[2] - blue[2]).abs() < 6.);
    assert!(
        (0..3).all(|i| (warm[i] - reference[i]).abs() < 6. && (settled[i] - blue[i]).abs() < 6.)
    );
    Ok(())
}
