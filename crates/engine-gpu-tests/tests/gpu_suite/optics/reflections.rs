//! Offscreen reflections, TAA motion response, animated TLAS wind poses, and thin-bar jitter.
use super::*;
use engine_render_core::SecondaryRays;

#[test]
#[ignore = "requires Vulkan NV clusters"]
fn reflection_replaces_sky_and_survives_thin_bar_jitter() -> Result<()> {
    use engine_render_core::CameraExposure;
    let (mut e, cam, phase, validation) = fixture(RenderOptions {
        shadow: ShadowMode::Off,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Hybrid,
        rays: SecondaryRays::Mega,
        ..Default::default()
    })?;
    let mut ids = check_offscreen_mirror_and_taa(&mut e, &cam, phase)?;

    // Phase 2: thin reflected signs survive Halton jitter without flashing.
    clear_phase(
        &mut e,
        &mut ids,
        &cam,
        phase,
        RenderOptions {
            exposure: CameraExposure::Fixed { gain_ev: 0. },
            shadow: ShadowMode::Off,
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Hybrid,
            rays: SecondaryRays::Mega,
            ..Default::default()
        },
    )?;
    check_thin_bar_jitter_reflection(&mut e, cam, phase)?;
    finish_fixture(e, validation)
}

fn check_offscreen_mirror_and_taa(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    let assets = e.assets.clone();
    let mirror = assets.insert_named(
        "reflection/silver",
        MaterialAsset {
            base_color: [0.93, 0.93, 0.93, 1.],
            roughness: 0.09,
            metallic: 1.,
            ..Default::default()
        },
    );
    let mirror_ent = panel(e, cam, mirror.id, 3., 14.)?;
    let wall = |emissive| MaterialAsset {
        emissive,
        base_color: [0., 0., 0., 1.],
        roughness: 1.,
        ..Default::default()
    };
    let back = assets.insert_named("reflection/back", wall([2., 0., 0.]));
    let id = panel(e, cam, back.id, -3., 20.)?;
    let red = capture(e, cam, phase, 16)?;
    assets.insert_with_id(back.id, wall([0., 0., 2.]));
    let blue = capture(e, cam, phase, 10)?;
    e.render_config.options.reflections = SurfaceMode::Screen;
    let screen = capture(e, cam, phase, 8)?;
    e.render_config.options.reflections = SurfaceMode::Off;
    let sky = capture(e, cam, phase, 8)?;
    e.render_config.options.reflections = SurfaceMode::Hybrid;
    assets.insert_with_id(back.id, wall([0.; 3]));
    let black = capture(e, cam, phase, 10)?;
    e.world.despawn(id);
    let miss = capture(e, cam, phase, 10)?;
    // Change only the transform. The receiver and the lighting revisions
    // remain stationary while a saturated reflection leaves the center.
    let animated = assets.insert_named("reflection/animated", wall([2., 0., 0.]));
    let id = panel(e, cam, animated.id, -3., 10.)?;
    let prior = capture(e, cam, phase, 14)?;
    e.world.set_world_transform(
        id,
        cam.world_pos + DVec3::new(32., 0., -3.),
        glam::Quat::IDENTITY,
        None,
    );
    let after = capture(e, cam, phase, 1)?;
    println!("Moving mirror image, receiver stationary {prior:?} -> {after:?}");
    assert!(prior[0] > after[0] + 90. && (after[0] - miss[0]).abs() < 4.);
    e.world.set_world_transform(
        id,
        cam.world_pos - DVec3::Z * 3.,
        glam::Quat::IDENTITY,
        None,
    );
    let restored = capture(e, cam, phase, 1)?;
    assert!((restored[0] - prior[0]).abs() < 5.);

    // A fixed projection bypasses TAA's one-frame clamp deferral. Advance
    // the Halton sequence across both transform changes on the same mirror.
    e.render_config.enable_taa = true;
    let jittered = |frame| {
        let mut view = cam.clone();
        view.jitter_ndc = jitter(frame, SIZE[0], SIZE[1]);
        view
    };
    const PRE: u32 = 17;
    for f in 0..PRE {
        e.step_frame(jittered(f), FrameInput::WARMUP, false, None, phase)?;
    }
    let with_aa = capture(e, &jittered(PRE), phase, 1)?;
    assert!(with_aa[0] > miss[0] + 90.);
    e.world.set_world_transform(
        id,
        cam.world_pos + DVec3::new(32., 0., -3.),
        glam::Quat::IDENTITY,
        None,
    );
    let aa_after = capture(e, &jittered(PRE + 1), phase, 1)?;
    e.world.set_world_transform(
        id,
        cam.world_pos - DVec3::Z * 3.,
        glam::Quat::IDENTITY,
        None,
    );
    let aa_restored = capture(e, &jittered(PRE + 2), phase, 1)?;
    println!("Moving mirror with TAA {with_aa:?} -> {aa_after:?} -> {aa_restored:?}");
    assert!((aa_after[0] - miss[0]).abs() < 6.);
    assert!((aa_restored[0] - with_aa[0]).abs() < 6.);
    println!(
        "Rear panel red {red:?} blue {blue:?} screen {screen:?} sky {sky:?} black {black:?} miss {miss:?}"
    );
    assert!(red[0] > blue[0] + 60. && blue[2] > red[2] + 60.);
    assert!(black[2] + 5. < sky[2]);
    assert!((0..3).all(|i| (sky[i] - screen[i]).abs() < 2. && (sky[i] - miss[i]).abs() < 2.));

    // A completely black dielectric still has a specular lobe. Mistaking the
    // albedo buffer for the BRDF LUT drops the entire receiver in classification.
    e.render_config.enable_taa = false;
    e.render_config.options.rays = SecondaryRays::Auto;
    assets.insert_with_id(
        mirror.id,
        MaterialAsset {
            roughness: 0.09,
            ..wall([0.; 3])
        },
    );
    assets.insert_with_id(animated.id, wall([32., 0., 0.]));
    let hybrid = capture(e, cam, phase, 10)?;
    e.render_config.options.reflections = SurfaceMode::Screen;
    let ssr = capture(e, cam, phase, 10)?;
    println!("Black dielectric, offscreen red emitter: auto {hybrid:?}, screen {ssr:?}");
    assert!(
        hybrid[0] > ssr[0] + 60.,
        "black dielectric {hybrid:?} vs {ssr:?}"
    );
    Ok(vec![mirror_ent, id])
}

fn check_thin_bar_jitter_reflection(
    e: &mut EngineRuntime,
    mut cam: CameraSnapshot,
    phase: &str,
) -> Result<()> {
    e.render_config.enable_taa = true;
    let jitter_mirror = e.assets.insert_named(
        "jitter/mirror",
        MaterialAsset {
            base_color: [0.94, 0.94, 0.94, 1.],
            roughness: 0.09,
            metallic: 1.,
            ..Default::default()
        },
    );
    panel(e, &cam, jitter_mirror.id, 3., 24.)?;
    let sign = e.assets.insert_named(
        "jitter/sign",
        MaterialAsset {
            emissive: [3., 2., 0.5],
            ..Default::default()
        },
    );
    let mesh = e.assets.insert_named("jitter/bar", primitives::unit_cube());
    for i in -15..=15 {
        spawn_traditional(
            e,
            EntitySpawnDesc {
                world_position: cam.world_pos + DVec3::new(f64::from(i) * 0.38, 0., -3.),
                mesh: mesh.id,
                material: sign.id,
                scale: Vec3::new(0.038, 7., 0.12),
                bounds_radius: 7.,
                ..Default::default()
            },
            false,
        )?;
    }
    // Preserve the entire evaluation region, without retaining 16 full readbacks.
    let columns = 86..234;
    let rows = 56..124;
    let pixels = columns.len() * rows.len();
    let mut frames = Vec::with_capacity(16);
    for f in 0..64 {
        cam.jitter_ndc = jitter(f, SIZE[0], SIZE[1]);
        let out = e.step_frame(cam.clone(), FrameInput::WARMUP, f >= 48, None, phase)?;
        if f >= 48 {
            let rgba = readback_pixels(&out, SIZE);
            let mut region = Vec::with_capacity(pixels * 4);
            for y in rows.clone() {
                let start = 4 * (y * SIZE[0] as usize + columns.start);
                region.extend_from_slice(&rgba[start..start + columns.len() * 4]);
            }
            frames.push(region);
        }
    }
    let mut severe = 0;
    let mut bright = 0;
    for pixel in 0..pixels {
        let (peak, last) = oscillation(&frames, pixel);
        severe += usize::from(peak > 22.);
        bright += usize::from(last > 70.);
    }
    println!("Reflected bars under jitter, severe {severe}, bright {bright}, total {pixels}");
    assert!(bright * 20 > pixels && bright * 2 < pixels);
    assert!(severe * 100 < pixels);
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters"]
fn moving_leaf_reflection_uses_the_uploaded_pose_not_the_bind_pose() -> Result<()> {
    use engine_render_core::RayAccelBackend;
    for backend in [
        RayAccelBackend::Auto,
        RayAccelBackend::KhrTlas,
        RayAccelBackend::StandardKhr,
    ] {
        check_leaf_reflection(backend)?;
    }
    Ok(())
}

fn spawn_wind_leaf(e: &mut EngineRuntime, cam: &CameraSnapshot) -> Result<engine_core::EntityId> {
    use engine_core::EntityTags as T;
    let mirror = e.assets.insert_named(
        "wind/mirror",
        MaterialAsset {
            base_color: [0.96, 0.96, 0.96, 1.],
            metallic: 1.,
            roughness: 0.08,
            ..Default::default()
        },
    );
    panel(e, cam, mirror.id, 3., 36.)?;
    // An offscreen emitter attached to the tip of an eight metre branch.
    // A change in camera wind alone has to move its reflected centroid.
    let mut leaf = primitives::unit_cube();
    for v in &mut leaf.positions {
        v[2] += 8.;
    }
    leaf.joints = vec![[4, 3, 0, 0]; leaf.positions.len()];
    leaf.weights = vec![[0.75, 0.25, 0., 0.]; leaf.positions.len()];
    leaf.flags |= engine_assets::MeshFlags::DAG_ELIGIBLE;
    leaf.compute_bounds();
    let mesh = e.assets.insert_named("wind/leaf", leaf);
    let mat = e.assets.insert_named(
        "wind/red",
        MaterialAsset {
            base_color: [0., 0., 0., 1.],
            emissive: [3., 0., 0.],
            ..Default::default()
        },
    );
    let row = e.world.spawn(EntitySpawnDesc {
        tags: T::PERSISTENT | T::VISIBLE | T::WIND_ANIMATED | T::CLUSTER_LOD,
        world_position: cam.world_pos - DVec3::Z * 10.,
        mesh: mesh.id,
        material: mat.id,
        bounds_radius: 11.,
        ..Default::default()
    })?;
    assert!(e.world.insert_bundle(
        row,
        (
            ShadowComponent { cast: false },
            ClusterGeometryComponent {
                mode: GeometryMode::ClusterLod,
                ..Default::default()
            },
        ),
    ));
    Ok(row)
}

fn check_leaf_reflection(backend: engine_render_core::RayAccelBackend) -> Result<()> {
    use engine_render_core::{RayAccelBackend, RayWind};
    let options = RenderOptions {
        ray_backend: backend,
        shadow: ShadowMode::Off,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Hybrid,
        rays: SecondaryRays::Mega,
        denoise: engine_render_core::DenoiseMode::Off,
        particles: ParticleMode::Off,
        pcg: PcgMode::Off,
        ..Default::default()
    };
    let (mut e, mut cam, validation) = ray_fixture::isolated(options)?;
    if matches!(
        backend,
        RayAccelBackend::Auto | RayAccelBackend::StandardKhr
    ) {
        filtering::check_probe_material_on(&mut e, &cam, backend)?;
        e.render_config.options = options;
        e.step_frame(
            cam.clone(),
            FrameInput::WARMUP.with_camera_cut(),
            false,
            None,
            "Night",
        )?;
    }
    let eye = cam.world_pos;
    let row = spawn_wind_leaf(&mut e, &cam)?;
    let mut measure = |e: &mut EngineRuntime, mode, strength, poses| -> Result<glam::Vec2> {
        e.render_config.options.ray_wind = mode;
        cam.wind_strength = strength;
        for _ in 0..4 {
            e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, "Night")?;
        }
        let frame = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, "Night")?;
        let stats = &frame.metrics.gpu_stream;
        assert_eq!(
            stats.ray_dyn_instances[0], 2,
            "mirror and leaf must survive"
        );
        assert_eq!(stats.ray_wind[0], poses);
        assert_eq!(stats.ray_wind[2], poses);
        let mut center = glam::Vec2::ZERO;
        let mut count = 0;
        for (i, px) in frame.rgba8.unwrap().as_chunks::<4>().0.iter().enumerate() {
            if px[0] > 170 && px[1] < 45 && px[2] < 45 {
                center += glam::Vec2::new((i as u32 % SIZE[0]) as f32, (i as u32 / SIZE[0]) as f32);
                count += 1;
            }
        }
        assert!(count > 20);
        Ok(center / count as f32)
    };
    let poses = u32::from(backend != RayAccelBackend::StandardKhr);
    let rest = measure(&mut e, RayWind::Near, 0., poses)?;
    let moved = measure(&mut e, RayWind::Near, 3., poses)?;
    let fixed = measure(&mut e, RayWind::Static, 3., 0)?;
    let restored = measure(&mut e, RayWind::Near, 0., poses)?;
    println!("Wind {backend:?}: {rest:?} => {moved:?}, static {fixed:?}, restored {restored:?}");
    if backend == RayAccelBackend::StandardKhr {
        // Standard KHR retains the static mesh for low horizontal foliage.
        assert!(rest.distance(moved) < 1.);
    } else {
        assert!(rest.distance(moved) > 2.);
    }
    assert!(rest.distance(fixed) < 1. && rest.distance(restored) < 1.);
    // A horizontal branch beyond the ground-cover cutoff stays at rest,
    // even with a large culling radius.
    let far = eye - DVec3::Z * 26.;
    e.world
        .set_world_transform(row, far, glam::Quat::IDENTITY, None);
    let distant = measure(&mut e, RayWind::Near, 3., 0)?;
    assert!(rest.distance(distant) < 1.);

    // Stand the same branch upright, with its tip at eye height. Backing
    // away beyond 22 m must not detach the reflected tip from its skeleton.
    e.world.set_world_transform(
        row,
        far - DVec3::Y * 8.,
        glam::Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
        None,
    );
    let upright = measure(&mut e, RayWind::Near, 0., 1)?;
    let swaying = measure(&mut e, RayWind::Near, 3., 1)?;
    let still = measure(&mut e, RayWind::Static, 3., 0)?;
    println!("Distant upright wind {backend:?}: {upright:?} => {swaying:?}, static {still:?}");
    assert!(upright.distance(still) < 1.);
    assert!(upright.distance(swaying) > 1.);

    // Switching this same asset to explicit indexed geometry must bypass the
    // resident DAG pose, even while the underlying mesh is still eligible.
    e.world
        .set_world_transform(row, eye - DVec3::Z * 10., glam::Quat::IDENTITY, None);
    assert!(e.world.insert_component(
        row,
        ClusterGeometryComponent {
            mode: GeometryMode::Traditional,
            ..Default::default()
        },
    ));
    let indexed = measure(&mut e, RayWind::Near, 3., 0)?;
    assert!(rest.distance(indexed) < 1.);
    // A backend switch would reuse incompatible page tables and BLAS addresses.
    // Reject it before the first upload and leave the original scene usable.
    if backend == RayAccelBackend::Auto {
        e.render_config.options.ray_backend = RayAccelBackend::StandardKhr;
        let rejected = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, "Night");
        let Err(error) = rejected else {
            anyhow::bail!("accepted a live switch to an incompatible acceleration backend");
        };
        assert!(format!("{error:#}").contains("requires a new GPU scene"));
        e.render_config.options.ray_backend = backend;
        e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, "Night")?;
    }
    finish_fixture(e, validation)
}
