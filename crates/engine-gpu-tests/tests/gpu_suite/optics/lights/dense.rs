//! Dense multi-light crowd sampling, dominant visibility switching, and glossy key highlights.
use super::*;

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

fn check_single_emitter_flash(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    light_id: engine_core::EntityId,
    unblocked: [f32; 3],
) -> Result<f32> {
    // Switch a single emitter in a tile with many competing visibility bits.
    assert!(e.world.insert_component(
        light_id,
        LightComponent::point([1., 0.04, 0.01], 65., 10., 0.025).with_casts_shadows(true)
    ));
    let flash = image(e, cam, phase, 1)?;
    let first_flash = center_mean(&flash, 20);
    e.render_config.options.direct = DirectMode::Clustered;
    let truth = image(e, cam, phase, 8)?;
    let exact_flash = center_mean(&truth, 20);
    let flash_error = center_pixels(20)
        .map(|i| i32::from(flash[i].abs_diff(truth[i])))
        .sum::<i32>() as f32
        / 1600.;
    println!("Flash {first_flash:?} exact {exact_flash:?}, red MAE {flash_error:.3}");
    assert!(exact_flash[0] > unblocked[0] + 15.);
    assert!((first_flash[0] - exact_flash[0]).abs() < 8.);
    Ok(flash_error)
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
    despawn_all(&mut e.world, &mut keep);
    capture(e, cam, phase, 1)
}

pub(super) fn check_dense_lighting(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    let mat = e.assets.insert_named(
        "dense/matte",
        MaterialAsset {
            roughness: 0.84,
            base_color: [0.64, 0.64, 0.64, 1.],
            ..Default::default()
        },
    );
    let wall = panel(e, cam, mat.id, 4., 22.)?;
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
    let block = spawn_block(e)?;
    let dark = capture(e, cam, phase, 8)?;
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
            e,
            cam.world_pos + DVec3::new(x, y, 0.65),
            LightComponent::point(color, 0.45, 10., 0.025).with_casts_shadows(true),
        )?);
    }
    let frame = image(e, cam, phase, 10)?;
    let exact = center_mean(&frame, 20);
    e.render_config.options.direct = DirectMode::Mega;
    // Changing budget in place keeps the same physical lights and receiver.
    for budget in [LightSamples::One, LightSamples::Two] {
        e.render_config.options.light_samples = budget;
        let s = samples(e, cam, phase, &frame, 20, 32)?;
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
    } = samples(e, cam, phase, &frame, 20, 24)?;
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
    check_direct_history_camera_cut(e, cam, phase)?;
    e.world.despawn(block);
    let first = capture(e, cam, phase, 1)?;
    let after = capture(e, cam, phase, 11)?;
    e.render_config.options.direct = DirectMode::Clustered;
    let unblocked = capture(e, cam, phase, 8)?;
    e.render_config.options.direct = DirectMode::Mega;
    capture(e, cam, phase, 16)?;
    let flash_error = check_single_emitter_flash(e, cam, phase, ids[0], unblocked)?;
    let removed = check_dominant_visibility_switch(e, cam, phase, lamps, ids, spawn_block)?;
    println!("Revealed {first:?} -> {after:?} vs {unblocked:?}, removed {removed:?} vs {dark:?}");
    assert!(exact[2] > exact[0] + 30. && unblocked[0] > exact[0] + 30.);
    assert!((0..3).all(|i| (filtered[i] - exact[i]).abs() < 5.));
    assert!((0..3).all(|i| (after[i] - unblocked[i]).abs() < 6.));
    assert!((first[0] - unblocked[0]).abs() < 9.);
    assert!(flash_error < 7.);
    assert!(residual < 1.4);
    assert!((0..3).all(|i| (removed[i] - dark[i]).abs() < 3.));
    Ok(vec![wall])
}

pub(super) fn check_glossy_receiver(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    let mut ids = Vec::new();
    let steel = e.assets.insert_named(
        "dense/steel",
        MaterialAsset {
            roughness: 0.19,
            metallic: 0.91,
            base_color: [0.76, 0.82, 0.87, 1.],
            ..Default::default()
        },
    );
    ids.push(panel(e, cam, steel.id, 4., 22.)?);
    let lamp =
        |color, power| LightComponent::point(color, power, 8., 0.025).with_casts_shadows(true);
    // The ring supplies most of the total flux but lies outside the narrow
    // highlight in the center. A small lamp owns the highlight.
    for i in 0..64 {
        let a = i as f64 * 2.39996323;
        let radius = 1.4 + (i * 7 % 9) as f64 * 0.13;
        ids.push(spawn_light(
            e,
            cam.world_pos + DVec3::new(radius * a.cos(), radius * a.sin(), 1.),
            lamp([0.3, 0.45, 0.6], 0.55),
        )?);
    }
    let key = spawn_light(e, cam.world_pos + DVec3::Z, lamp([1., 0.05, 0.02], 0.18))?;
    ids.push(key);
    let exact = image(e, cam, phase, 11)?;
    let reference = center_mean(&exact, 5);
    e.render_config.options.direct = DirectMode::Mega;
    let Samples {
        error,
        delta: change,
        last,
        ..
    } = samples(e, cam, phase, &exact, 16, 32)?;
    let warm = center_mean(&last, 5);
    assert_eq!(
        e.world.insert_batch([(key, lamp([0.03, 0.1, 1.], 0.75))]),
        1
    );
    let first = center_mean(&image(e, cam, phase, 1)?, 5);
    let settled = center_mean(&image(e, cam, phase, 7)?, 5);
    e.render_config.options.direct = DirectMode::Clustered;
    let blue = center_mean(&image(e, cam, phase, 9)?, 5);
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
    Ok(ids)
}
