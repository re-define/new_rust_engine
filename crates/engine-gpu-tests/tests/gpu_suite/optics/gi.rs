//! Global illumination bounce, motion gather history, irradiance clipmaps, and near occlusion.
use super::*;
use engine_render_core::{
    CameraExposure, GpuStreamStats, LocalShadows, RadianceMode, SecondaryRays,
};

#[test]
#[ignore = "requires Vulkan NV clusters"]
fn gi_bounce_motion_irradiance_and_secondary_light_selection() -> Result<()> {
    let (mut e, cam, phase, validation) = fixture(RenderOptions {
        indirect: IndirectMode::Gi12,
        shadow: ShadowMode::Mega,
        reflections: SurfaceMode::Off,
        ..Default::default()
    })?;
    let mut ids = Vec::new();

    // Phase 1: Gi12 offscreen emissive bounce without casting a shadow.
    ids.extend(check_emissive_bounce(
        &mut e,
        &cam,
        phase,
        IndirectMode::Gi12,
    )?);

    // Phase 2: Irradiance field tracks offscreen emissive edit & non-casting blocker.
    clear_phase(
        &mut e,
        &mut ids,
        &cam,
        phase,
        RenderOptions {
            indirect: IndirectMode::Irradiance,
            shadow: ShadowMode::Mega,
            reflections: SurfaceMode::Off,
            ..Default::default()
        },
    )?;
    ids.extend(check_emissive_bounce(
        &mut e,
        &cam,
        phase,
        IndirectMode::Irradiance,
    )?);

    // Phase 3: Offscreen motion shortens only moving gather history.
    clear_phase(
        &mut e,
        &mut ids,
        &cam,
        phase,
        RenderOptions {
            rays: SecondaryRays::Hardware,
            radiance_cache: RadianceMode::Off,
            reflections: SurfaceMode::Off,
            ..Default::default()
        },
    )?;
    ids.extend(check_offscreen_motion(&mut e, &cam, phase)?);

    // Phase 4: Hidden lamp bounce, radiance cache modes, counters, and near occlusion.
    clear_phase(
        &mut e,
        &mut ids,
        &cam,
        phase,
        RenderOptions {
            reflections: SurfaceMode::Off,
            shadow: ShadowMode::Mega,
            ..Default::default()
        },
    )?;
    ids.extend(check_hidden_lamp_and_near_occlusion(&mut e, &cam, phase)?);

    // Phase 5: Secondary light selection preserves flux over a sampled tail.
    clear_phase(
        &mut e,
        &mut ids,
        &cam,
        phase,
        RenderOptions {
            exposure: CameraExposure::Fixed { gain_ev: 0. },
            rays: SecondaryRays::Hardware,
            reflections: SurfaceMode::Off,
            local_shadows: LocalShadows::Mega,
            shadow: ShadowMode::Mega,
            ..Default::default()
        },
    )?;
    ids.extend(lights::indirect::check_secondary_light_selection(
        &mut e, &cam, phase,
    )?);
    despawn_all(&mut e.world, &mut ids);
    finish_fixture(e, validation)
}

fn check_offscreen_motion(
    e: &mut EngineRuntime,
    base_cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    use engine_core::EntityTags;
    let mut cam = base_cam.clone();
    let matte = e
        .assets
        .insert_named("motion/receiver", MaterialAsset::default());
    let glow = e.assets.insert_named(
        "motion/emitter",
        MaterialAsset {
            emissive: [2., 1., 0.],
            ..Default::default()
        },
    );
    let r = panel(e, &cam, matte.id, 3., 12.)?;
    let wall = panel(e, &cam, glow.id, -2., 40.)?;
    e.world.set_tags(wall, EntityTags::MOVABLE);
    let origin = e.world.world_position(wall).unwrap();
    let mut counts = [[0u64; 4]; 4];
    // The visible receiver never moves. First translate the camera, then
    // move the hidden hit tangentially. The final phase freezes both.
    for (stage, counters) in counts.iter_mut().enumerate() {
        for frame in 0..16 {
            if stage == 1 {
                let step = DVec3::X * 0.04;
                cam.world_pos += step;
                cam.target += step;
            }
            if stage == 2 {
                e.world.set_world_transform(
                    wall,
                    origin + DVec3::X * (0.12 * f64::from(frame + 1)),
                    glam::Quat::IDENTITY,
                    None,
                );
            }
            let stats = e
                .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
                .metrics
                .gpu_stream;
            // Wait for feedback readback and one frame of fast-response hysteresis.
            if frame < 8 {
                continue;
            }
            let [_, _, _, _, moving, bins, _] = stats.probe_directions;
            let [_, reused, fast, _] = stats.gather_history;
            for (sum, value) in counters.iter_mut().zip([moving, bins, fast, reused]) {
                *sum += u64::from(value);
            }
        }
    }
    println!(
        "Offscreen movement [moving bins, active bins, fast pixels, reused pixels] {counts:?}"
    );
    for (stage, [moving, bins, fast, reused]) in counts.into_iter().enumerate() {
        assert!(bins > 0 && reused > 0);
        if stage == 2 {
            assert!(moving * 8 > bins && fast * 2 > reused);
        } else {
            assert!(moving * 100 < bins && fast * 20 < reused);
        }
    }
    Ok(vec![r, wall])
}

// Check actual submitted ray tiles across cold views, mixed priorities and cuts.
// A large cold batch must never index the BRDF tail or launch refined tiles.
pub(super) fn assert_probe_capacity(stats: &GpuStreamStats) {
    use engine_render_core::layout::draw_flags::{
        FIELD_RES, RC_COST_BUDGET, RC_MAX_UPDATES, RC_RES, RC_TILE,
    };
    let [_, _, traced, cold, ..] = stats.directional;
    let [base, detail, ..] = stats.radiance_pages;
    let [
        _,
        _,
        field_traced,
        field_cold,
        _,
        _,
        _,
        field_base,
        field_detail,
        ..,
    ] = stats.irradiance_field;
    for (side, jobs, new, coarse, fine) in [
        (RC_RES, traced, cold, base, detail),
        (
            FIELD_RES,
            field_traced,
            field_cold,
            field_base,
            field_detail,
        ),
    ] {
        assert!(new <= jobs && jobs <= RC_MAX_UPDATES);
        assert_eq!(coarse * 4 + fine, jobs * side * side);
        assert!(coarse + fine <= RC_COST_BUDGET.max(new) * (side / 2).pow(2));
        if jobs > RC_COST_BUDGET {
            assert_eq!(jobs, new);
            assert_eq!(fine, 0);
        }
        assert_eq!(coarse % (RC_TILE * RC_TILE), 0);
        assert_eq!(fine % (4 * RC_TILE * RC_TILE), 0);
    }
}

pub(super) fn check_irradiance_overlap_and_cut(
    e: &mut EngineRuntime,
    base_cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    let mut cam = base_cam.clone();
    let surface = e
        .assets
        .insert_named("field/receiver", MaterialAsset::default());
    let receiver = panel(e, &cam, surface.id, 35., 110.)?;
    let mut travel = None;
    let mut cut = None;
    let mut checked = [false; 2];
    for i in 0..27 {
        let mut input = FrameInput::WARMUP;
        if i == 12 {
            // Enough for a screen-history cut. The same panel remains in
            // the overlap of two world-space clipmaps.
            cam.world_pos += DVec3::Z * 26.;
            cam.target += DVec3::Z * 26.;
        } else if i == 18 {
            input = input.with_camera_cut();
        }
        let out = e.step_frame(cam.clone(), input, false, None, phase)?;
        if i == 12 {
            travel = Some(out.time.frame_id);
        }
        if i == 18 {
            cut = Some(out.time.frame_id);
        }
        let stats = out.metrics.gpu_stream;
        let Some(frame) = stats.feedback_frame_id else {
            continue;
        };
        assert_probe_capacity(&stats);
        let [marked, ready, traced, cold, ..] = stats.irradiance_field;
        if Some(frame) == travel {
            assert!(
                ready > 0 && ready <= marked,
                "no world overlap at {frame}, {:?}",
                stats.irradiance_field
            );
            checked[0] = true;
        }
        if Some(frame) == cut {
            assert!(marked > 0 && ready == 0 && traced > 0 && cold == traced);
            checked[1] = true;
        }
    }
    assert_eq!(checked, [true; 2]);
    Ok(vec![receiver])
}

fn check_emissive_bounce(
    engine: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    indirect: IndirectMode,
) -> Result<Vec<engine_core::EntityId>> {
    let assets = engine.assets.clone();
    let mesh = assets.insert_named("optics/wall", primitives::unit_cube());
    let glow = |emissive| MaterialAsset {
        emissive,
        base_color: [0.01, 0.01, 0.01, 1.],
        ..Default::default()
    };
    let emitter = assets.insert_named("optics/glow", glow([6., 0., 0.]));
    let matte = assets.insert_named(
        "optics/matte",
        MaterialAsset {
            base_color: [0.6, 0.6, 0.6, 1.],
            roughness: 0.95,
            metallic: 0.,
            ..Default::default()
        },
    );
    let mut ids = Vec::new();
    for (z, material, width) in [(3., matte.id, 10.), (-2., emitter.id, 45.)] {
        ids.push(spawn_traditional(
            engine,
            EntitySpawnDesc {
                world_position: cam.world_pos + DVec3::Z * z,
                scale: Vec3::new(width, width, 0.25),
                mesh: mesh.id,
                material,
                bounds_radius: width,
                ..Default::default()
            },
            false,
        )?);
    }
    let red = capture(engine, cam, phase, 26)?;
    assets.insert_with_id(emitter.id, glow([0., 0., 6.]));
    let blue = capture(engine, cam, phase, 44)?;
    if indirect == IndirectMode::Irradiance {
        // No shadow-casting flags. Geometry still blocks indirect rays.
        let black = assets.insert_named(
            "field/absorber",
            MaterialAsset {
                base_color: [0., 0., 0., 1.],
                roughness: 1.,
                metallic: 0.,
                ..Default::default()
            },
        );
        let wall = panel(engine, cam, black.id, -0.75, 48.)?;
        let inserted = capture(engine, cam, phase, 1)?;
        let blocked = capture(engine, cam, phase, 18)?;
        engine.world.despawn(wall);
        let reopened = capture(engine, cam, phase, 10)?;
        println!(
            "Field blue {blue:?} inserted {inserted:?} blocked {blocked:?} reopened {reopened:?}"
        );
        assert!(blocked[2] < blue[2] * 0.25 && inserted[2] < blue[2] * 0.5);
        assert!((reopened[2] - blue[2]).abs() < 20.);
    }
    engine.render_config.options.indirect = IndirectMode::Ibl;
    let reference = capture(engine, cam, phase, 6)?;
    assets.insert_with_id(emitter.id, glow([6., 0., 0.]));
    let control = capture(engine, cam, phase, 6)?;
    println!("Hidden wall, GI red {red:?}, blue {blue:?}, IBL {reference:?} / {control:?}");
    assert!(red[0] > blue[0] + 15. && blue[2] > red[2] + 15.);
    assert!((0..3).all(|i| (reference[i] - control[i]).abs() < 2.));
    Ok(ids)
}

fn assert_warm_gi_counters(stats: &GpuStreamStats) {
    use engine_render_core::layout::draw_flags::{RC_PAGES, WC_CAPACITY};
    assert_probe_capacity(stats);
    let counts = stats.radiance;
    let [main, adaptive, _, offers, stored, _] = counts;
    let [
        queries,
        hits,
        parents,
        _,
        reads,
        _,
        full,
        no_data,
        published,
        _,
        active,
        screen,
        surface,
        shaded,
        sky,
        rays,
    ] = stats.world_cache;
    let [
        marked,
        ready,
        traced,
        _,
        rc_screen,
        rc_world,
        rc_sky,
        far,
        _,
    ] = stats.directional;
    let [candidates, pixels, gaps] = stats.probe_coverage;
    println!(
        "Surface {:?}, directional {:?}, coverage {:?}",
        stats.world_cache, stats.directional, stats.probe_coverage
    );
    assert_eq!(rays, screen + surface + shaded + far + sky);
    let [
        screen_hits,
        first,
        resumed,
        projected,
        bounces,
        hw_bounces,
        _,
        _,
    ] = stats.gi_traversal;
    assert_eq!(rays, screen_hits + first);
    assert_eq!(screen, screen_hits + projected);
    assert!(resumed <= first && projected <= first && hw_bounces <= bounces);
    let probes = main + adaptive;
    assert_eq!(rays, 64 * probes);
    assert!(
        stats.gi_disoccluded < probes,
        "no stable probes on a warm view"
    );
    let [split, history, guide, quarters, moving, bins, mixed] = stats.probe_directions;
    assert!(mixed <= history.min(guide));
    assert!(split <= 16 * probes && history + guide - mixed <= 64 * probes);
    // Dithering may merge neighbors across a fold. Area, unlike the
    // number of non-empty bins, is invariant under this remapping.
    assert!(bins > 0 && bins <= rays && moving <= bins);
    assert_eq!(quarters, 4 * (rays - 3 * split));
    assert!(candidates >= adaptive && pixels > gaps);
    assert!(hits > 0 && parents <= hits && hits <= queries);
    assert!(queries <= reads && reads <= 2 * queries);
    assert!(published <= stored && stored <= active && active <= WC_CAPACITY && no_data == 0);
    assert!(marked >= ready && ready > 0 && traced <= marked);
    let [coarse, fine, stalls, live] = stats.radiance_pages;
    assert!(traced > 0 && rc_screen + rc_world + rc_sky <= coarse + fine);
    assert!(stalls == 0 && live >= ready && live <= RC_PAGES);
    assert!(stats.probe_recovery.iter().sum::<u32>() <= gaps);
    assert!(far > 0);
    assert!(stats.radiance_merged > 0 && stored + stats.radiance_merged + full <= offers);
    assert!(
        main > 0 && offers >= main && stored > 0 && stored < offers,
        "{counts:?}"
    );
}

fn check_hidden_lamp_and_near_occlusion(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    use engine_world::LightComponent;
    let mut ids = Vec::new();
    let mesh = e
        .assets
        .insert_named("bounce/wall", primitives::unit_cube());
    let matte = e.assets.insert_named(
        "bounce/matte",
        MaterialAsset {
            base_color: [0.85, 0.85, 0.85, 1.],
            roughness: 1.,
            ..Default::default()
        },
    );
    for z in [2., -6.] {
        ids.push(spawn_traditional(
            e,
            EntitySpawnDesc {
                world_position: cam.world_pos + DVec3::Z * z,
                scale: Vec3::new(30., 30., 0.25),
                mesh: mesh.id,
                material: matte.id,
                bounds_radius: 30.,
                ..Default::default()
            },
            false,
        )?);
    }
    let dark = capture(e, cam, phase, 18)?;
    // The entire influence sphere is behind the eye, too far to reach
    // the receiver. A frustum-only light list cannot reproduce this bounce.
    let lamp = spawn_light(
        e,
        cam.world_pos - DVec3::Z * 4.2,
        LightComponent::point([1., 0., 0.], 200., 4., 0.1),
    )?;
    let bounce = capture(e, cam, phase, 54)?;
    let stats = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream;
    assert_warm_gi_counters(&stats);
    let counts = stats.radiance;
    e.render_config.options.radiance_cache = RadianceMode::World;
    let world = capture(e, cam, phase, 32)?;
    let world_stats = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream;
    assert!(world_stats.world_cache[1] > 0);
    assert_eq!(world_stats.directional, [0; 9]);
    e.render_config.options.radiance_cache = RadianceMode::Off;
    let uncached = capture(e, cam, phase, 32)?;
    let disabled = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream;
    assert_eq!(disabled.radiance[2..], [0; 4]);
    assert_eq!(disabled.world_cache[0..11], [0; 11]);
    assert_eq!(disabled.directional, [0; 9]);
    e.render_config.options.radiance_cache = RadianceMode::Auto;
    e.render_config.options.indirect = IndirectMode::Ibl;
    let control = capture(e, cam, phase, 10)?;
    e.render_config.options.indirect = IndirectMode::Gi12;
    let _ = capture(e, cam, phase, 32)?;
    e.world.despawn(lamp);
    let unlit = capture(e, cam, phase, 12)?;
    // Splitting an unshadowed lamp into many coincident emitters with the
    // same total flux cannot make the secondary surface go dark.
    for _ in 0..96 {
        ids.push(spawn_light(
            e,
            cam.world_pos - DVec3::Z * 4.2,
            LightComponent::point([1., 0., 0.], 200. / 96., 4., 0.1),
        )?);
    }
    let split = capture(e, cam, phase, 54)?;
    check_near_occlusion(e, cam, phase, dark[0])?;
    println!("96 hidden lamps {split:?} compared to one {bounce:?}");
    println!(
        "Hidden lamp off {dark:?}, on {bounce:?}, IBL {control:?}, world {world:?}, uncached {uncached:?}, removed {unlit:?}, counters {counts:?}"
    );
    assert!((unlit[0] - dark[0]).abs() < 7.);
    assert!((split[0] - bounce[0]).abs() < 9.);
    assert!((uncached[0] - bounce[0]).abs() < 20.);
    assert!((world[0] - bounce[0]).abs() < 20.);
    assert!(bounce[0] > dark[0] + 10. && bounce[0] > control[0] + 10.);
    assert!(bounce[0] > bounce[1] + 10.);
    Ok(ids)
}

fn check_near_occlusion(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    dark: f32,
) -> Result<()> {
    // A near black wall must win over an already valid bright far field.
    // The receiver and all lights remain in place through this transition.
    let black = e.assets.insert_named(
        "bounce/absorber",
        MaterialAsset {
            base_color: [0., 0., 0., 1.],
            roughness: 1.,
            metallic: 0.,
            ..Default::default()
        },
    );
    for mode in [RadianceMode::Auto, RadianceMode::World, RadianceMode::Off] {
        e.render_config.options.radiance_cache = mode;
        let warm = capture(e, cam, phase, 32)?[0];
        let blocker = panel(e, cam, black.id, -0.75, 48.)?;
        let blocked = capture(e, cam, phase, 1)?[0];
        let steady = capture(e, cam, phase, 18)?[0];
        e.world.set_world_transform(
            blocker,
            cam.world_pos - DVec3::Z * 14.,
            glam::Quat::IDENTITY,
            None,
        );
        let moved = capture(e, cam, phase, 1)?[0];
        e.world.set_world_transform(
            blocker,
            cam.world_pos - DVec3::Z * 0.75,
            glam::Quat::IDENTITY,
            None,
        );
        let back = capture(e, cam, phase, 1)?[0];
        e.world.despawn(blocker);
        let reopened = capture(e, cam, phase, 1)?[0];
        println!(
            "Occlusion {mode:?} warm {warm} inserted {blocked} steady {steady} moved {moved} returned {back} removed {reopened}"
        );
        assert!(blocked < dark + 15. && steady < dark + 15. && back < dark + 15.);
        assert!(warm > 150. && (reopened - warm).abs() < 30. && (moved - warm).abs() < 30.);
    }
    Ok(())
}
