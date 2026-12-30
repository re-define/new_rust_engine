//! The complete light list does not imply complete area visibility.
use super::*;

fn receiver(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    z: f64,
    ids: &mut Vec<engine_core::EntityId>,
) -> Result<engine_core::AssetId> {
    let matte = e.assets.insert_named(
        "visibility/receiver",
        MaterialAsset {
            base_color: [0.66, 0.66, 0.66, 1.],
            roughness: 0.95,
            ..Default::default()
        },
    );
    ids.push(panel(e, cam, matte.id, z, 40.)?);
    Ok(matte.id)
}

fn shutter(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    material: engine_core::AssetId,
    center: DVec3,
    size: Vec3,
) -> Result<engine_core::EntityId> {
    let mesh = e
        .assets
        .insert_named("visibility/shutter", primitives::unit_cube());
    spawn_traditional(
        e,
        EntitySpawnDesc {
            world_position: cam.world_pos + center,
            mesh: mesh.id,
            material,
            scale: size,
            bounds_radius: size.length() * 0.5,
            ..Default::default()
        },
        true,
    )
}

pub(super) fn check_soft_shadow_coverage_and_disocclusion(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    let mut ids = Vec::new();
    let wall = receiver(e, cam, 4., &mut ids)?;
    let light =
        |color, power| LightComponent::point(color, power, 10., 0.82).with_casts_shadows(true);
    let warm = [1., 0.36, 0.04];
    let id = spawn_light(e, cam.world_pos + DVec3::new(3., 0., 1.), light(warm, 24.))?;
    ids.push(id);
    let roi = 8;
    let half = image(e, cam, phase, 12)?;
    let target = center_mean(&half, roi);
    assert!(e.world.insert_component(id, light(warm, 48.)));
    let read =
        |e: &mut EngineRuntime, n| -> Result<_> { Ok(center_mean(&image(e, cam, phase, n)?, roi)) };
    let lit = read(e, 12)?;
    // The far left edge of the shutter bisects the disk at the center
    // of the wall. Half power without the shutter approximates this ROI.
    let block = |e: &mut EngineRuntime, left: f64| {
        shutter(
            e,
            cam,
            wall,
            DVec3::new(left + 0.9, 0., 2.35),
            Vec3::new(1.8, 6., 0.04),
        )
    };
    let edge = block(e, 3. * (3.94 - 2.33) / (3.94 - 1.))?;
    e.render_config.options.denoise = DenoiseMode::Off;
    let raw = samples(e, cam, phase, &half, roi, 12)?;
    assert!(raw.delta > 20.);
    e.render_config.options.denoise = DenoiseMode::RelaxAtrous;
    for mode in [
        DirectMode::Clustered,
        DirectMode::MegaFull,
        DirectMode::Mega,
    ] {
        e.render_config.options.direct = mode;
        let stable = samples(e, cam, phase, &half, roi, 48)?;
        println!(
            "Area {mode:?} target {target:?} mean {:?}, drift {:.3} -> {:.3}",
            stable.mean, raw.delta, stable.delta
        );
        assert!((0..3).all(|c| (stable.mean[c] - target[c]).abs() < 5.));
        assert!(stable.delta < 3.);
    }

    e.world.despawn(edge);
    let exposed = read(e, 1)?;
    read(e, 40)?;
    let opaque = block(e, 0.73)?;
    let blocked = read(e, 1)?;
    let dark = read(e, 36)?;
    e.world.despawn(opaque);
    let open = read(e, 1)?;
    read(e, 40)?;
    assert!(e.world.insert_component(id, light([0.04, 0.36, 1.], 48.)));
    let changed = read(e, 1)?;
    let blue = read(e, 40)?;
    println!(
        "Area lit {lit:?}, exposed {exposed:?}, blocked {blocked:?}, dark {dark:?}, open {open:?}, changed {changed:?}, blue {blue:?}"
    );
    assert!(lit[0] > dark[0] + 100. && blue[2] > lit[2] + 100.);
    for (first, settled) in [
        (exposed, lit),
        (blocked, dark),
        (open, lit),
        (changed, blue),
    ] {
        assert!((0..3).all(|c| (first[c] - settled[c]).abs() < 3.));
    }
    Ok(ids)
}

pub(super) fn check_distant_occlusion_updates_visibility(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    let mut ids = Vec::new();
    e.render_config.options.direct = DirectMode::Mega;
    let wall = receiver(e, cam, 16., &mut ids)?;
    let light = LightComponent::point([1., 0.36, 0.04], 600., 25., 0.42).with_casts_shadows(true);
    ids.push(spawn_light(
        e,
        cam.world_pos + DVec3::new(8., 0., 1.),
        light,
    )?);
    let red = |e: &mut EngineRuntime, n| -> Result<_> {
        Ok(center_mean(&image(e, cam, phase, n)?, 6)[0])
    };
    let lit = red(e, 40)?;
    // The shadow caster is off screen, over 11 m from the wall. The
    // receiver's four-metre revision cell cannot see it come and go.
    let id = shutter(
        e,
        cam,
        wall,
        DVec3::new(6.12, 0., 4.5),
        Vec3::new(2.4, 2.5, 0.04),
    )?;
    let first_closed = red(e, 1)?;
    let dark = red(e, 40)?;
    e.world.despawn(id);
    let first_open = red(e, 1)?;
    println!("Distant area shadow lit {lit}, closed {first_closed} -> {dark}, open {first_open}");
    assert!(lit > dark + 100.);
    assert!((first_closed - dark).abs() < 5. && (first_open - lit).abs() < 5.);
    Ok(ids)
}

/// Verify per-sample BRDF integration on a long TubeArea light:
/// blocking only the specular segment suppresses glossy highlights while keeping
/// diffuse ends lit, and blocking only the ends preserves the specular highlight.
pub(super) fn check_tube_per_sample_brdf_partial_occlusion(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    use engine_world::LightKind;
    let mut ids = Vec::new();
    let cube = e
        .assets
        .insert_named("tube_vis/cube", primitives::unit_cube());
    let glossy_mat = e.assets.insert_named(
        "tube_vis/glossy",
        MaterialAsset {
            base_color: [0.92, 0.92, 0.92, 1.],
            metallic: 0.96,
            roughness: 0.14,
            ..Default::default()
        },
    );
    let matte_mat = e.assets.insert_named(
        "tube_vis/matte",
        MaterialAsset {
            base_color: [0.68, 0.68, 0.68, 1.],
            metallic: 0.0,
            roughness: 0.92,
            ..Default::default()
        },
    );
    let blocker_mat = e.assets.insert_named(
        "tube_vis/blocker",
        MaterialAsset {
            base_color: [0.1, 0.1, 0.1, 1.],
            roughness: 0.95,
            ..Default::default()
        },
    );

    let tube_pos = cam.world_pos + DVec3::new(0., 2.2, 1.77);
    let tube_light = LightComponent {
        kind: LightKind::TubeArea {
            length: 8.0,
            radius: 0.22,
            range: 14.0,
        },
        color: [1.0, 0.36, 0.04],
        intensity: 14.0,
        casts_shadows: true,
    };
    let light_id = e.world.spawn(EntitySpawnDesc {
        world_position: tube_pos,
        rotation: LightComponent::aiming_rotation(Vec3::X),
        light: Some(tube_light),
        bounds_radius: 18.,
        ..Default::default()
    })?;
    ids.push(light_id);

    // 1. Glossy metallic receiver: almost pure specular centered at s = 0.
    let g = sweep_tube_panel(e, cam, phase, cube.id, blocker_mat.id, glossy_mat.id)?;
    // 2. Matte diffuse receiver: exact same geometry and shutters.
    let m = sweep_tube_panel(e, cam, phase, cube.id, blocker_mat.id, matte_mat.id)?;
    assert_tube_occlusion_readings(&g, &m);
    Ok(ids)
}

fn sweep_tube_panel(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    cube: engine_core::AssetId,
    blocker_mat: engine_core::AssetId,
    mat_id: engine_core::AssetId,
) -> Result<TubeOcclusionReadings> {
    // Tilt the receiver 22.5 deg around +X so the center reflection ray aims 45 deg
    // up and back toward (0, +2.2, 1.77), keeping shutters strictly above camera view.
    let tilt = glam::Quat::from_rotation_x(22.5_f32.to_radians());
    let panel_id = spawn_traditional(
        e,
        EntitySpawnDesc {
            mesh: cube,
            material: mat_id,
            world_position: cam.world_pos + DVec3::Z * 4.,
            rotation: tilt,
            scale: Vec3::new(14., 10., 0.12),
            bounds_radius: 10.,
            ..Default::default()
        },
        false,
    )?;
    let spawn_shutter = |e: &mut EngineRuntime, x: f64, width: f32| {
        spawn_traditional(
            e,
            EntitySpawnDesc {
                world_position: cam.world_pos + DVec3::new(x, 1.1, 2.86),
                mesh: cube,
                material: blocker_mat,
                scale: Vec3::new(width, 0.85, 0.06),
                bounds_radius: width,
                ..Default::default()
            },
            true,
        )
    };
    let roi = 6;
    let measure = |e: &mut EngineRuntime, mode: DirectMode, shadows: LocalShadows| -> Result<f32> {
        e.render_config.options.direct = mode;
        e.render_config.options.local_shadows = shadows;
        let frames = if mode == DirectMode::Clustered {
            12
        } else {
            40
        };
        Ok(center_mean(&image(e, cam, phase, frames)?, roi)[0])
    };
    let measure_pair = |e: &mut EngineRuntime| -> Result<[f32; 2]> {
        Ok([
            measure(e, DirectMode::Clustered, LocalShadows::Mega)?,
            measure(e, DirectMode::Mega, LocalShadows::Mega)?,
        ])
    };
    let unshadowed = measure(e, DirectMode::Clustered, LocalShadows::Off)?;
    let open = measure_pair(e)?;

    // Center shutter blocks s in [-0.8, +0.8] (20% of strip), leaving 80% ends open.
    let center_block = spawn_shutter(e, 0., 0.8)?;
    let center_blocked = measure_pair(e)?;
    e.world.despawn(center_block);

    // End shutters block |s| > 0.8 (80% of strip), leaving only specular center open.
    let left_block = spawn_shutter(e, -2.0, 3.2)?;
    let right_block = spawn_shutter(e, 2.0, 3.2)?;
    let ends_blocked = measure_pair(e)?;
    e.world.despawn(left_block);
    e.world.despawn(right_block);
    e.world.despawn(panel_id);
    Ok(TubeOcclusionReadings {
        unshadowed,
        open,
        center_blocked,
        ends_blocked,
    })
}

fn assert_tube_occlusion_readings(g: &TubeOcclusionReadings, m: &TubeOcclusionReadings) {
    println!(
        "Tube glossy R: unshd={:.1} open=({:.1},{:.1}) \
         center_blk=({:.1},{:.1}) ends_blk=({:.1},{:.1})",
        g.unshadowed,
        g.open[0],
        g.open[1],
        g.center_blocked[0],
        g.center_blocked[1],
        g.ends_blocked[0],
        g.ends_blocked[1]
    );
    println!(
        "Tube matte  R: unshd={:.1} open=({:.1},{:.1}) \
         center_blk=({:.1},{:.1}) ends_blk=({:.1},{:.1})",
        m.unshadowed,
        m.open[0],
        m.open[1],
        m.center_blocked[0],
        m.center_blocked[1],
        m.ends_blocked[0],
        m.ends_blocked[1]
    );

    // Unoccluded shadowed tube matches unshadowed quadrature (non-clipping HDR range)
    // and MegaLights agrees with Clustered.
    assert!(
        (110.0..248.0).contains(&g.open[0]) && (80.0..230.0).contains(&m.open[0]),
        "unexpected open tube brightness: glossy={} matte={}",
        g.open[0],
        m.open[0]
    );
    assert!((g.open[0] - g.unshadowed).abs() < 4.);
    assert!((m.open[0] - m.unshadowed).abs() < 4.);
    assert!((g.open[1] - g.open[0]).abs() < 10.);
    assert!((m.open[1] - m.open[0]).abs() < 6.);

    // Blocking ONLY the specular center (20% of strip) collapses glossy highlight
    // while keeping matte diffuse brighter than when the ends are blocked.
    assert!(
        g.center_blocked[0] < g.open[0] * 0.40 && g.center_blocked[1] < g.open[1] * 0.45,
        "specular leaked through center occluder"
    );
    assert!(
        m.center_blocked[0] > m.open[0] * 0.68 && m.center_blocked[1] > m.open[1] * 0.68,
        "diffuse lost open tube ends"
    );

    // Blocking ONLY the ends (80% of strip) keeps glossy highlight near full
    // brightness while dimming matte diffuse well below the center-blocked case.
    assert!(
        g.ends_blocked[0] > g.open[0] * 0.85 && g.ends_blocked[1] > g.open[1] * 0.85,
        "specular dimmed by off-highlight occluders"
    );
    assert!(
        m.ends_blocked[0] + 15. < m.center_blocked[0]
            && m.ends_blocked[1] + 15. < m.center_blocked[1],
        "diffuse did not invert relative to specular occlusion"
    );
}

struct TubeOcclusionReadings {
    unshadowed: f32,
    open: [f32; 2],
    center_blocked: [f32; 2],
    ends_blocked: [f32; 2],
}
