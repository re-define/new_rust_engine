//! Compare direct lighting against exhaustive evaluation with identical emitters and shadows.
use super::*;
use engine_core::EntityTags;
use engine_render_core::{
    CameraExposure, DenoiseMode, DirectMode, LightGuideMode, LightSamples, LocalShadows,
};
use engine_world::LightComponent;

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
    e.world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
        world_position: cam.world_pos + DVec3::Z,
        light: Some(LightComponent::point([1., 0.7, 0.2], 42., 14., 0.).with_casts_shadows(true)),
        ..Default::default()
    })?;
    let mut draw = |mode, shadows| -> Result<_> {
        e.render_config.options.direct = mode;
        e.render_config.options.local_shadows = shadows;
        for _ in 0..10 {
            e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?;
        }
        let out = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
        let work = out.metrics.gpu_stream.mega_work;
        eprintln!("odd extent {mode:?} {shadows:?} cells/queries/repair/shared={work:?}");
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
        let (result, [cells, queries, repair, shared]) = draw(mode, shadow)?;
        let stride = mode.sample_stride();
        assert_eq!(cells, width.div_ceil(stride) * height.div_ceil(stride));
        assert_eq!(repair + shared, width * height);
        if stride == 1 {
            assert_eq!(repair, 0);
        }
        if shadow == LocalShadows::Off {
            assert_eq!(queries, 0);
        } else {
            assert_eq!(queries, cells + repair);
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
        let id = e.world.spawn(EntitySpawnDesc {
            mesh: cube.id,
            material: m,
            world_position: cam.world_pos + p,
            scale,
            bounds_radius: scale.max_element(),
            ..Default::default()
        })?;
        e.world.insert_bundle(
            id,
            (
                ShadowComponent { cast: true },
                ClusterGeometryComponent {
                    mode: GeometryMode::Traditional,
                    ..Default::default()
                },
            ),
        );
    }
    let lamp = |e: &mut EngineRuntime, x, y, power| {
        e.world.spawn(EntitySpawnDesc {
            tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
            world_position: cam.world_pos + DVec3::new(x, y, 1.),
            light: Some(
                LightComponent::point([1., 0.75, 0.5], power, 10., 0.03).with_casts_shadows(true),
            ),
            ..Default::default()
        })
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
    let mut drift = |mode| -> Result<f64> {
        e.render_config.options.denoise = mode;
        let mut previous = Vec::<u8>::new();
        let mut sum = 0u64;
        for t in 0..32 {
            if let Some(now) = e
                .step_frame(cam.clone(), FrameInput::WARMUP, t >= 16, None, phase)?
                .rgba8
            {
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
    let raw = drift(engine_render_core::DenoiseMode::Off)?;
    let filtered = drift(engine_render_core::DenoiseMode::RelaxAtrous)?;
    println!("13 lights frame-to-frame error without TAA {raw:.4} -> {filtered:.4}");
    assert!(filtered < raw);
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn dense_lighting_tracks_visibility_and_rejects_removed_lights() -> Result<()> {
    check_dense_lighting(LightGuideMode::Screen, false)
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn dense_lighting_with_world_guide_retests_occluders() -> Result<()> {
    check_dense_lighting(LightGuideMode::World, false)
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn resampled_lights_retest_shadows_and_reject_stale_ids() -> Result<()> {
    check_dense_lighting(LightGuideMode::Screen, true)
}

fn check_dense_lighting(mode: LightGuideMode, reuse: bool) -> Result<()> {
    let (mut e, cam, phase) = crowded_lights()?;
    e.render_config.options.light_guide = mode;
    e.render_config.options.restir.direct = reuse;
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
    let spawn_block = |e: &mut EngineRuntime| -> Result<_> {
        let block = e.world.spawn(EntitySpawnDesc {
            world_position: cam.world_pos + DVec3::new(1.14, 0., 2.35),
            mesh: mesh.id,
            material: mat.id,
            scale: Vec3::new(1.4, 6., 0.2),
            bounds_radius: 6.,
            ..Default::default()
        })?;
        e.world.insert_bundle(
            block,
            (
                ShadowComponent { cast: true },
                ClusterGeometryComponent {
                    mode: GeometryMode::Traditional,
                    ..Default::default()
                },
            ),
        );
        Ok(block)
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
        ids.push(e.world.spawn(EntitySpawnDesc {
            world_position: cam.world_pos + DVec3::new(x, y, 0.65),
            tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
            light: Some(LightComponent::point(color, 0.45, 10., 0.025).with_casts_shadows(true)),
            ..Default::default()
        })?);
    }
    let frame = image(&mut e, &cam, phase, 10)?;
    let exact = center_mean(&frame, 20);
    e.render_config.options.direct = DirectMode::Mega;
    if mode == LightGuideMode::Screen {
        // Change the sample count without resizing the viewport. The same
        // shuffled bank must be covered with fewer rays, including ReSTIR DI.
        for budget in [LightSamples::One, LightSamples::Two] {
            e.render_config.options.light_samples = budget;
            let s = samples(&mut e, &cam, phase, &frame, 20, 32)?;
            let gpu = e
                .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
                .metrics
                .gpu_stream;
            let [base, rays, repair, _] = gpu.mega_work;
            println!(
                "DI {reuse} {budget:?} mean {:?} reference {exact:?}, delta {}, rays {rays} for {} cells",
                s.mean,
                s.delta,
                base + repair
            );
            assert!(rays > 0 && rays <= (base + repair) * budget as u32);
            assert!((0..3).all(|i| (s.mean[i] - exact[i]).abs() < 9.));
            assert_eq!(gpu.resampling[0][0] > 0, reuse);
        }
        e.render_config.options.light_samples = LightSamples::Four;
    }
    e.render_config.options.denoise = DenoiseMode::Off;
    let Samples {
        mean: raw,
        delta: drift,
        ..
    } = samples(&mut e, &cam, phase, &frame, 20, 24)?;
    e.render_config.options.denoise = DenoiseMode::RelaxAtrous;
    let Samples {
        mean: filtered,
        delta: residual,
        ..
    } = samples(&mut e, &cam, phase, &frame, 20, 24)?;
    let gpu = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream;
    let guide = gpu.light_guide;
    let [direct, gi, reflection] = gpu.resampling;
    println!("Proposal {mode:?} stats {guide:?}, DI {direct:?}");
    assert_eq!([gi, reflection], [[0; 4]; 2]);
    if reuse {
        let [fresh, temporal, spatial, selected] = direct;
        assert!(temporal > 0 && spatial > 0 && temporal + spatial <= fresh);
        assert!(selected > 0 && selected <= temporal + spatial);
        // Toggle without reallocating the frame targets. Validate the first
        // frame after a cut even when feedback is delayed by the GPU ring.
        let mut restarted = false;
        let mut cut = false;
        for i in 0..36 {
            e.render_config.options.restir.direct = i >= 6;
            // These two options have no active producer in this fixture.
            // Neither should interrupt a live DI reservoir.
            e.render_config.options.restir.indirect = (22..28).contains(&i);
            e.render_config.options.restir.reflection = (25..31).contains(&i);
            let mut step = FrameInput::WARMUP;
            if i == 12 {
                step = step.with_camera_cut();
            }
            let [fresh, t, s, r] = e
                .step_frame(cam.clone(), step, false, None, phase)?
                .metrics
                .gpu_stream
                .resampling[0];
            if i == 5 {
                assert_eq!([fresh, t, s, r], [0; 4]);
            }
            if (6..12).contains(&i) {
                restarted |= fresh > 0 && t + s + r == 0;
            }
            if (12..22).contains(&i) {
                cut |= fresh > 0 && t + s + r == 0;
            }
            if i >= 22 {
                assert!(restarted && cut && t > 0 && s > 0 && r > 0);
            }
        }
    } else {
        assert_eq!(direct, [0; 4]);
    }
    if mode == LightGuideMode::World {
        let [queries, hits, extra, _] = guide;
        assert!(queries > 0 && hits > 0 && hits <= queries && extra > 0 && extra <= hits);
    } else {
        assert_eq!(guide, [0; 4]);
    }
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
    assert!(flash_error < 7.);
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
    let open_ref = capture(&mut e, &cam, phase, 6)?;
    e.render_config.options.direct = DirectMode::Mega;
    capture(&mut e, &cam, phase, 16)?;
    let cover = spawn_block(&mut e)?;
    let closed_first = capture(&mut e, &cam, phase, 1)?;
    let closed = capture(&mut e, &cam, phase, 16)?;
    e.world.despawn(cover);
    let open_first = capture(&mut e, &cam, phase, 1)?;
    let open = capture(&mut e, &cam, phase, 16)?;
    println!(
        "Dominant closed {closed_first:?} -> {closed:?}, open {open_first:?} -> {open:?} vs {open_ref:?}"
    );
    assert!(open_ref[0] > closed[0] + 80.);
    assert!((open_first[0] - open_ref[0]).abs() < 7. && (closed_first[0] - closed[0]).abs() < 5.);
    for id in keep {
        e.world.despawn(id);
    }
    let removed = capture(&mut e, &cam, phase, 1)?;
    println!(
        "96 lamps, exact {exact:?}, raw {raw:?}, filtered {filtered:?}, drift {drift:.4} -> {residual:.4}"
    );
    println!("Revealed {first:?} -> {after:?} vs {unblocked:?}, removed {removed:?} vs {dark:?}");
    assert!(exact[2] > exact[0] + 30. && unblocked[0] > exact[0] + 30.);
    assert!((0..3).all(|i| (filtered[i] - exact[i]).abs() < 5.));
    assert!(residual < 1.4 && residual < drift * 0.15);
    // Both proposal providers must drop stale visibility when blockers
    // change, even if the motion/depth at the receiver are identical.
    assert!((first[0] - unblocked[0]).abs() < 9.);
    if mode == LightGuideMode::World {
        assert!(residual < 1.0 && drift < 12.);
    }
    assert!(
        (0..3).all(|i| (after[i] - unblocked[i]).abs() < 6. && (removed[i] - dark[i]).abs() < 3.)
    );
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
        e.world.spawn(EntitySpawnDesc {
            tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
            world_position: cam.world_pos + DVec3::new(radius * a.cos(), radius * a.sin(), 1.),
            light: Some(lamp([0.3, 0.45, 0.6], 0.55)),
            ..Default::default()
        })?;
    }
    let key = e.world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
        world_position: cam.world_pos + DVec3::Z,
        light: Some(lamp([1., 0.05, 0.02], 0.18)),
        ..Default::default()
    })?;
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

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn consumers_request_the_world_grid_and_vsm_owns_its_clear() -> Result<()> {
    use engine_render_core::SecondaryRays;
    let base = RenderOptions {
        direct: DirectMode::Clustered,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        transmission: SurfaceMode::Off,
        light_guide: LightGuideMode::Off,
        shadow: ShadowMode::Off,
        local_shadows: LocalShadows::Off,
        rays: SecondaryRays::Screen,
        particles: ParticleMode::Off,
        ..Default::default()
    };
    let (mut e, cam, phase) = fixture(base)?;
    let mat = e
        .assets
        .insert_named("grid/receiver", MaterialAsset::default());
    panel(&mut e, &cam, mat.id, 3., 2.)?;
    e.render_config.capture_graph = true;
    e.render_config.enable_shadows = true;
    // Keep the device, scene and frame slots alive across all mode changes.
    for (options, lights, revisions) in [
        (base, false, false),
        (
            RenderOptions {
                reflections: SurfaceMode::Screen,
                ..base
            },
            true,
            true,
        ),
        (
            RenderOptions {
                direct: DirectMode::Mega,
                ..base
            },
            true,
            false,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Gi12,
                ..base
            },
            true,
            true,
        ),
        (
            RenderOptions {
                shadow: ShadowMode::Vsm,
                ..base
            },
            false,
            false,
        ),
        (base, false, false),
    ] {
        e.render_config.options = options;
        let result = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
        let graph = result.metrics.rdg.graph.as_ref().unwrap();
        let ran = |name: &str| graph.gpu.nodes.iter().any(|p| p.name == name && !p.skipped);
        assert_eq!(ran("WorldLightGridReset"), lights, "{options:?}");
        assert_eq!(ran("WorldOccluders"), revisions, "{options:?}");
        let wanted = graph
            .gpu
            .nodes
            .iter()
            .find(|p| p.name == "ClearVsmWantedBuf");
        if options.shadow == ShadowMode::Vsm {
            let clear = wanted.expect("VSM has to initialize its own request mask");
            assert_eq!(clear.group, "VsmMark");
            assert!(!clear.skipped && ran("VsmMarkVisiblePagesPass"));
        } else {
            assert!(wanted.is_none());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires MegaGeometry, Vulkan and Afterlight assets"]
fn independent_cache_consumers_can_request_and_release_each_layer() -> Result<()> {
    use engine_render_core::{RadianceMode, ReflectionCache, SecondaryRays};
    let base = RenderOptions {
        indirect: IndirectMode::Ibl,
        rays: SecondaryRays::Mega,
        reflection_cache: ReflectionCache::Request,
        ..Default::default()
    };
    let (mut e, cam, phase) = fixture_sized(base, 20.65, [323, 185])?;
    let mat = e
        .assets
        .insert_named("cache/receiver", MaterialAsset::default());
    panel(&mut e, &cam, mat.id, 3., 2.)?;
    e.render_config.capture_graph = true;
    for (opts, surface, far) in [
        (
            RenderOptions {
                indirect: IndirectMode::Gi12,
                rays: SecondaryRays::Hardware,
                ..base
            },
            true,
            true,
        ),
        (base, true, true),
        (
            RenderOptions {
                radiance_cache: RadianceMode::Directional,
                ..base
            },
            false,
            true,
        ),
        (
            RenderOptions {
                radiance_cache: RadianceMode::World,
                ..base
            },
            true,
            false,
        ),
        (
            RenderOptions {
                reflection_cache: ReflectionCache::Shared,
                ..base
            },
            false,
            false,
        ),
        (
            RenderOptions {
                reflection_cache: ReflectionCache::Off,
                ..base
            },
            false,
            false,
        ),
        (
            RenderOptions {
                rays: SecondaryRays::Screen,
                ..base
            },
            false,
            false,
        ),
        (
            RenderOptions {
                reflections: SurfaceMode::Off,
                ..base
            },
            false,
            false,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Gi12,
                reflection_cache: ReflectionCache::Off,
                ..base
            },
            true,
            true,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Irradiance,
                ..base
            },
            true,
            true,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Irradiance,
                reflection_cache: ReflectionCache::Shared,
                ..base
            },
            true,
            false,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Irradiance,
                radiance_cache: RadianceMode::Off,
                ..base
            },
            false,
            false,
        ),
        (base, true, true),
    ] {
        e.render_config.options = opts;
        for _ in 0..4 {
            e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?;
        }
        let result = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
        let graph = result.metrics.rdg.graph.as_ref().unwrap();
        let ran = |name: &str| graph.gpu.nodes.iter().any(|p| p.name == name && !p.skipped);
        assert_eq!(ran("PublishWorldCache"), surface, "{opts:?}");
        assert_eq!(ran("RadianceMark"), far, "{opts:?}");
        assert_eq!(ran("RadianceTrace"), far, "{opts:?}");
        let gather = opts.indirect == IndirectMode::Gi12;
        assert_eq!(ran("Gi12TraceProbes"), gather);
        let field = opts.indirect == IndirectMode::Irradiance;
        for pass in [
            "IrradianceMark",
            "IrradianceRelocate",
            "IrradianceTrace",
            "IrradianceIntegrate",
            "IrradianceOcclusion",
            "IrradianceInterpolate",
            "IrradianceResolve",
        ] {
            assert_eq!(ran(pass), field, "{pass} {opts:?}");
        }
        assert_eq!(ran("Gi12Resolve"), gather);
        let produced = graph
            .gpu
            .nodes
            .iter()
            .any(|n| !n.skipped && n.writes.iter().any(|s| s.starts_with("DiffuseExitance ")));
        assert_eq!(produced, surface || far || gather || field);
        for node in graph.gpu.nodes.iter().filter(|p| {
            !p.skipped
                && matches!(
                    p.name.as_str(),
                    "TraceWorldCache"
                        | "RadianceTrace"
                        | "IrradianceTrace"
                        | "Gi12TraceProbes"
                        | "GiTraceBounces"
                )
        }) {
            assert!(node.reads.iter().any(|s| s.starts_with("DiffuseExitance ")));
            assert!(!node.reads.iter().any(|s| s.starts_with("raw_direct ")));
        }
        let stats = result.metrics.gpu_stream;
        assert_eq!(stats.directional[0] > 0, far, "{opts:?}");
        let [
            marked,
            ready,
            traced,
            cold,
            screen,
            world,
            sky,
            base,
            detail,
            stalls,
            pages,
            moved,
            invalid,
            pixels,
            missing,
        ] = stats.irradiance_field;
        assert_eq!(marked > 0, field, "{opts:?}");
        if field {
            use engine_render_core::layout::draw_flags::{
                FIELD_RES, RC_COST_BUDGET, RC_MAX_UPDATES, RC_PAGES,
            };
            assert!(marked >= ready && ready > 0 && traced > 0 && cold <= traced);
            assert_eq!(base * 4 + detail, traced * FIELD_RES * FIELD_RES);
            assert!(
                traced <= RC_MAX_UPDATES
                    && base + detail <= RC_COST_BUDGET.max(cold) * (FIELD_RES / 2).pow(2)
                    && screen + world + sky <= base + detail
            );
            assert!(moved <= traced && invalid <= traced && pages >= ready && pages <= RC_PAGES);
            assert!(
                pixels > 0 && missing < pixels && stalls == 0,
                "{:?}",
                stats.irradiance_field
            );
            if !surface {
                assert_eq!(world, 0);
            }
        } else {
            assert_eq!(stats.irradiance_field, [0; 15]);
        }
        let [redundant, rejected, pairs] = stats.adaptive_allocation;
        let allocated = stats.radiance[1];
        let tiles = cam.width.div_ceil(16) * cam.height.div_ceil(16);
        assert_eq!(allocated + redundant + rejected, stats.probe_coverage[0]);
        assert!(2 * pairs <= allocated && allocated <= tiles.div_ceil(2));
        if opts.rays == SecondaryRays::Hardware {
            let [
                screen,
                first,
                resumed,
                reused,
                bounce,
                second,
                world_screen,
                world_hw,
            ] = stats.gi_traversal;
            assert_eq!((screen, world_screen), (0, 0));
            assert_eq!(first, stats.world_cache[15]);
            assert_eq!(bounce, second);
            assert!(first > 0 && world_hw > 0 && resumed <= first && reused <= first);
        }
        if opts.reflection_cache == ReflectionCache::Off {
            assert_eq!(stats.directional[8], 0);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires MegaGeometry, Vulkan and Afterlight assets"]
fn changing_direct_sampling_preserves_probe_and_cache_history_until_a_cut() -> Result<()> {
    let (mut e, cam, phase) = fixture(RenderOptions::default())?;
    let mat = e
        .assets
        .insert_named("history/receiver", MaterialAsset::default());
    panel(&mut e, &cam, mat.id, 3., 20.)?;
    panel(&mut e, &cam, mat.id, -4., 20.)?;
    let mut start = u64::MAX;
    let mut cut = None;
    let mut checked = 0;
    let mut cleared = false;
    let mut prior_rows = None;
    for i in 0..42 {
        let mut input = FrameInput::WARMUP;
        if (22..32).contains(&i) {
            let o = &mut e.render_config.options;
            o.light_samples = [LightSamples::Two, LightSamples::One][i % 2];
            o.direct = [DirectMode::MegaFull, DirectMode::Mega][i % 2];
            o.reflections = [SurfaceMode::Off, SurfaceMode::Hybrid][i % 2];
        }
        if i == 32 {
            input = input.with_camera_cut();
        }
        let out = e.step_frame(cam.clone(), input, false, None, phase)?;
        if i == 32 {
            cut = Some(out.time.frame_id);
        }
        if i == 22 {
            start = out.time.frame_id;
        }
        let stats = out.metrics.gpu_stream;
        let Some(frame) = stats.feedback_frame_id else {
            continue;
        };
        // Every successful reservation contributes a measurement. Many
        // observers may merge into one row, but a row is published only once.
        let [_, _, _, offers, stored, _] = stats.radiance;
        let [_, _, _, _, _, _, full, no_data, new, retired, active, ..] = stats.world_cache;
        assert!(new <= stored && stored <= active, "frame {frame}");
        assert!(stored + stats.radiance_merged + full + no_data <= offers);
        if let Some((last, rows)) = prior_rows
            && last + 1 == frame
            && Some(frame) != cut
        {
            assert_eq!(rows + new, active + retired, "row accounting at {frame}");
        }
        prior_rows = Some((frame, active));
        // Same-frame publications may already be hit on a camera cut.
        let support = [
            active - new,
            stats.directional[1],
            stats.probe_directions[1],
        ];
        if Some(frame) == cut {
            assert_eq!(support, [0; 3], "cut {frame}");
            cleared = true;
        } else if frame >= start && cut.is_none_or(|c| frame < c) {
            assert!(
                support.iter().all(|&n| n > 0),
                "frame {frame}, cache survivors/ready/history {support:?}"
            );
            checked += 1;
        }
    }
    assert!(cleared);
    assert_eq!(checked, 10);
    Ok(())
}
