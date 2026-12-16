//! The complete light list does not imply complete area visibility.
use super::*;

fn receiver(e: &mut EngineRuntime, cam: &CameraSnapshot, z: f64) -> Result<engine_core::AssetId> {
    let matte = e.assets.insert_named(
        "visibility/receiver",
        MaterialAsset {
            base_color: [0.66, 0.66, 0.66, 1.],
            roughness: 0.95,
            ..Default::default()
        },
    );
    panel(e, cam, matte.id, z, 40.)?;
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
    let id = e.world.spawn(EntitySpawnDesc {
        world_position: cam.world_pos + center,
        mesh: mesh.id,
        material,
        scale: size,
        bounds_radius: size.length() * 0.5,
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
    Ok(id)
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn soft_shadow_preserves_coverage_and_tracks_disocclusion() -> Result<()> {
    let (mut e, cam, phase) = crowded_lights()?;
    let wall = receiver(&mut e, &cam, 4.)?;
    let light =
        |color, power| LightComponent::point(color, power, 10., 0.82).with_casts_shadows(true);
    let warm = [1., 0.36, 0.04];
    let id = e.world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
        world_position: cam.world_pos + DVec3::new(3., 0., 1.),
        light: Some(light(warm, 24.)),
        ..Default::default()
    })?;
    let roi = 8;
    let half = image(&mut e, &cam, phase, 12)?;
    let target = center_mean(&half, roi);
    assert!(e.world.insert_component(id, light(warm, 48.)));
    let read = |e: &mut EngineRuntime, n| -> Result<_> {
        Ok(center_mean(&image(e, &cam, phase, n)?, roi))
    };
    let lit = read(&mut e, 12)?;
    // The far left edge of the shutter bisects the disk at the center
    // of the wall. Half power without the shutter approximates this ROI.
    let block = |e: &mut EngineRuntime, left: f64| {
        shutter(
            e,
            &cam,
            wall,
            DVec3::new(left + 0.9, 0., 2.35),
            Vec3::new(1.8, 6., 0.04),
        )
    };
    let edge = block(&mut e, 3. * (3.94 - 2.33) / (3.94 - 1.))?;
    e.render_config.options.denoise = DenoiseMode::Off;
    let raw = samples(&mut e, &cam, phase, &half, roi, 12)?;
    assert!(raw.delta > 20.);
    e.render_config.options.denoise = DenoiseMode::RelaxAtrous;
    for mode in [
        DirectMode::Clustered,
        DirectMode::MegaFull,
        DirectMode::Mega,
    ] {
        e.render_config.options.direct = mode;
        let stable = samples(&mut e, &cam, phase, &half, roi, 48)?;
        println!(
            "Area {mode:?} target {target:?} mean {:?}, drift {:.3} -> {:.3}",
            stable.mean, raw.delta, stable.delta
        );
        assert!((0..3).all(|c| (stable.mean[c] - target[c]).abs() < 5.));
        assert!(stable.delta < 3.);
    }

    e.world.despawn(edge);
    let exposed = read(&mut e, 1)?;
    read(&mut e, 40)?;
    let opaque = block(&mut e, 0.73)?;
    let blocked = read(&mut e, 1)?;
    let dark = read(&mut e, 36)?;
    e.world.despawn(opaque);
    let open = read(&mut e, 1)?;
    read(&mut e, 40)?;
    assert!(e.world.insert_component(id, light([0.04, 0.36, 1.], 48.)));
    let changed = read(&mut e, 1)?;
    let blue = read(&mut e, 40)?;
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
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn distant_occlusion_updates_visibility_without_receiver_edits() -> Result<()> {
    let (mut e, cam, phase) = crowded_lights()?;
    e.render_config.options.direct = DirectMode::Mega;
    let wall = receiver(&mut e, &cam, 16.)?;
    let light = LightComponent::point([1., 0.36, 0.04], 600., 25., 0.42).with_casts_shadows(true);
    e.world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
        world_position: cam.world_pos + DVec3::new(8., 0., 1.),
        light: Some(light),
        ..Default::default()
    })?;
    let red = |e: &mut EngineRuntime, n| -> Result<_> {
        Ok(center_mean(&image(e, &cam, phase, n)?, 6)[0])
    };
    let lit = red(&mut e, 40)?;
    // The shadow caster is off screen, over 11 m from the wall. The
    // receiver's four-metre revision cell cannot see it come and go.
    let id = shutter(
        &mut e,
        &cam,
        wall,
        DVec3::new(6.12, 0., 4.5),
        Vec3::new(2.4, 2.5, 0.04),
    )?;
    let first_closed = red(&mut e, 1)?;
    let dark = red(&mut e, 40)?;
    e.world.despawn(id);
    let first_open = red(&mut e, 1)?;
    println!("Distant area shadow lit {lit}, closed {first_closed} -> {dark}, open {first_open}");
    assert!(lit > dark + 100.);
    assert!((first_closed - dark).abs() < 5. && (first_open - lit).abs() < 5.);
    Ok(())
}
