//! Controlled optical tests use real Vulkan passes, not scene-specific switches.
use super::*;
use engine_assets::{MaterialAsset, primitives};
use engine_render_core::{
    CameraSnapshot, IndirectMode, ParticleMode, RenderOptions, ShadowMode, SurfaceMode,
};
use engine_runtime::EngineRuntime;
use engine_world::{ClusterGeometryComponent, EntitySpawnDesc, GeometryMode, ShadowComponent};
use glam::{DVec3, Vec3};

const SIZE: [u32; 2] = [320, 180];

fn fixture(options: RenderOptions) -> Result<(EngineRuntime, CameraSnapshot, &'static str)> {
    fixture_at(options, 20.65)
}

fn fixture_at(
    options: RenderOptions,
    hour: f32,
) -> Result<(EngineRuntime, CameraSnapshot, &'static str)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/afterlight"))?;
    let run = packages::StudioRun {
        hour: Some(hour),
        trace: Default::default(),
        validation: engine_runtime::ResourceValidation::capture(),
        size: SIZE,
        npcs: 0,
        render: RenderOptions {
            particles: ParticleMode::Off,
            ..options
        },
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
    engine.synchronous_streaming = true;
    engine.use_scene_camera = true;
    engine.render_config.enable_taa = false;
    let cel = clock.publish_daylight(
        &mut engine.world,
        engine.hour_override,
        false,
        FrameInput::WARMUP,
    );
    let center = DVec3::new(0., 340., 0.);
    let cam = make_camera(
        scene.camera(),
        (center, center + DVec3::Z),
        SIZE,
        SIZE,
        &cel,
        [0.; 2],
    );
    Ok((engine, cam, cel.phase))
}

fn capture(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    frames: usize,
) -> Result<[f32; 3]> {
    for _ in 1..frames {
        e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?;
    }
    let image = e
        .step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?
        .rgba8
        .unwrap();
    let mut result = [0.; 3];
    for y in SIZE[1] / 2 - 20..SIZE[1] / 2 + 20 {
        for x in SIZE[0] / 2 - 20..SIZE[0] / 2 + 20 {
            let i = ((x + y * SIZE[0]) * 4) as usize;
            for (c, sum) in result.iter_mut().enumerate() {
                *sum += f32::from(image[i + c]);
            }
        }
    }
    Ok(result.map(|v| v / 1600.))
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn offscreen_emitter_tints_receiver_without_casting_a_shadow() -> Result<()> {
    let (mut engine, cam, phase) = fixture(RenderOptions {
        shadow: ShadowMode::Mega,
        reflections: SurfaceMode::Off,
        ..Default::default()
    })?;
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
    for (z, material, width) in [(3., matte.id, 10.), (-2., emitter.id, 45.)] {
        let id = engine.world.spawn(EntitySpawnDesc {
            world_position: cam.world_pos + DVec3::Z * z,
            scale: Vec3::new(width, width, 0.25),
            mesh: mesh.id,
            material,
            bounds_radius: width,
            ..Default::default()
        })?;
        engine.world.insert_bundle(
            id,
            (
                ShadowComponent { cast: false },
                ClusterGeometryComponent {
                    mode: GeometryMode::Traditional,
                    ..Default::default()
                },
            ),
        );
    }
    let red = capture(&mut engine, &cam, phase, 26)?;
    assets.insert_with_id(emitter.id, glow([0., 0., 6.]));
    let blue = capture(&mut engine, &cam, phase, 44)?;
    engine.render_config.options.indirect = IndirectMode::Ibl;
    let reference = capture(&mut engine, &cam, phase, 6)?;
    assets.insert_with_id(emitter.id, glow([6., 0., 0.]));
    let control = capture(&mut engine, &cam, phase, 6)?;
    println!("Hidden wall, GI red {red:?}, blue {blue:?}, IBL {reference:?} / {control:?}");
    assert!(red[0] > blue[0] + 15. && blue[2] > red[2] + 15.);
    assert!((0..3).all(|i| (reference[i] - control[i]).abs() < 2.));
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn material_program_matches_baked_value_and_respects_visibility_slice() -> Result<()> {
    use engine_assets::{
        MaterialGraph, TextureAsset,
        material_graph::{Input, Node},
    };
    let (mut e, cam, phase) = fixture(RenderOptions {
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        shadow: ShadowMode::Vsm,
        ..Default::default()
    })?;
    let assets = e.assets.clone();
    let cube = assets.insert_named("optics/tile", primitives::unit_cube());
    let tex = assets.insert_named(
        "optics/layer",
        TextureAsset {
            name: "layer".into(),
            width: 4,
            height: 4,
            srgb: false,
            rgba8: [255, 0, 0, 255].repeat(16),
        },
    );
    let graph = MaterialGraph {
        nodes: vec![
            Node::Input(Input::Parameter),
            Node::Input(Input::Detail),
            Node::Constant([0.25; 4]),
            Node::Mix(0, 1, 2),
            Node::Input(Input::Coverage),
            Node::Channel(0, 3),
            Node::Mul(4, 5),
        ],
        emission: Some(3),
        opacity: Some(6),
        ..Default::default()
    }
    .compile()?;
    let parameter = [0., 0.6, 2., 1.];
    let wall = MaterialAsset {
        base_color: [0., 0., 0., 1.],
        parameter,
        detail_tex_a: Some(tex),
        program: Some(graph.clone()),
        alpha_cutoff: 0.5,
        ..Default::default()
    };
    let mat = assets.insert_named("optics/program", wall.clone());
    let id = e.world.spawn(EntitySpawnDesc {
        mesh: cube.id,
        material: mat.id,
        world_position: cam.world_pos + 3. * DVec3::Z,
        scale: Vec3::new(10., 10., 0.2),
        bounds_radius: 10.,
        ..Default::default()
    })?;
    e.world.insert_bundle(
        id,
        (
            ShadowComponent { cast: false },
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                ..Default::default()
            },
        ),
    );
    let shader = capture(&mut e, &cam, phase, 16)?;
    let compiled = graph.evaluate(false, |i| match i {
        Input::Parameter => parameter,
        Input::Coverage => [1.; 4],
        Input::Detail => [1., 0., 0., 1.],
        _ => unreachable!(),
    })[2]
        .unwrap();
    assets.insert_with_id(
        mat.id,
        MaterialAsset {
            program: None,
            emissive: compiled[..3].try_into()?,
            ..wall.clone()
        },
    );
    let reference = capture(&mut e, &cam, phase, 8)?;
    let mut cut = wall;
    cut.parameter[3] = 0.;
    assets.insert_with_id(mat.id, cut);
    let hidden = capture(&mut e, &cam, phase, 8)?;
    println!("Baked {compiled:?} GPU {shader:?} reference {reference:?} hidden {hidden:?}");
    assert!(shader[2] > shader[0]);
    assert!((0..3).all(|i| (shader[i] - reference[i]).abs() < 3.));
    assert!((0..3).any(|i| (shader[i] - hidden[i]).abs() > 50.));
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn direct_estimators_share_shadow_visibility_and_caster_coverage() -> Result<()> {
    use engine_assets::{
        MaterialGraph,
        material_graph::{Input, Node},
    };
    use engine_core::EntityTags;
    use engine_render_core::{DirectMode, LocalShadows};
    use engine_world::LightComponent;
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
fn hidden_lamp_lights_only_the_secondary_surface() -> Result<()> {
    use engine_core::EntityTags;
    use engine_world::LightComponent;
    let (mut e, cam, phase) = fixture(RenderOptions {
        reflections: SurfaceMode::Off,
        shadow: ShadowMode::Mega,
        ..Default::default()
    })?;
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
        let id = e.world.spawn(EntitySpawnDesc {
            world_position: cam.world_pos + DVec3::Z * z,
            scale: Vec3::new(30., 30., 0.25),
            mesh: mesh.id,
            material: matte.id,
            bounds_radius: 30.,
            ..Default::default()
        })?;
        e.world.insert_bundle(
            id,
            (
                ShadowComponent { cast: false },
                ClusterGeometryComponent {
                    mode: GeometryMode::Traditional,
                    ..Default::default()
                },
            ),
        );
    }
    let dark = capture(&mut e, &cam, phase, 18)?;
    // The entire influence sphere is behind the eye, too far to reach
    // the receiver. A frustum-only light list cannot reproduce this bounce.
    let lamp = e.world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
        world_position: cam.world_pos - DVec3::Z * 4.2,
        light: Some(LightComponent::point([1., 0., 0.], 200., 4., 0.1)),
        ..Default::default()
    })?;
    let bounce = capture(&mut e, &cam, phase, 54)?;
    let counts = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream
        .radiance;
    let [main, _, _, offers, stored, _] = counts;
    assert!(
        main > 0 && offers >= main && stored > 0 && stored < offers,
        "{counts:?}"
    );
    e.render_config.options.radiance_cache = engine_render_core::RadianceMode::Off;
    let uncached = capture(&mut e, &cam, phase, 32)?;
    let disabled = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream
        .radiance;
    assert_eq!(disabled[2..], [0; 4]);
    e.render_config.options.radiance_cache = engine_render_core::RadianceMode::Auto;
    e.render_config.options.indirect = IndirectMode::Ibl;
    let control = capture(&mut e, &cam, phase, 10)?;
    e.render_config.options.indirect = IndirectMode::Gi12;
    let _ = capture(&mut e, &cam, phase, 32)?;
    e.world.despawn(lamp);
    let unlit = capture(&mut e, &cam, phase, 12)?;
    println!(
        "Hidden lamp off {dark:?}, on {bounce:?}, IBL {control:?}, uncached {uncached:?}, removed {unlit:?}, counters {counts:?}"
    );
    assert!((unlit[0] - dark[0]).abs() < 7.);
    assert!((uncached[0] - bounce[0]).abs() < 20.);
    assert!(bounce[0] > dark[0] + 10. && bounce[0] > control[0] + 10.);
    assert!(bounce[0] > bounce[1] + 10.);
    Ok(())
}

fn panel(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    material: engine_core::AssetId,
    z: f64,
    width: f32,
) -> Result<engine_core::EntityId> {
    let mesh = e
        .assets
        .insert_named("optics/panel", primitives::unit_cube());
    let id = e.world.spawn(EntitySpawnDesc {
        world_position: cam.world_pos + DVec3::Z * z,
        mesh: mesh.id,
        material,
        scale: Vec3::new(width, width, 0.12),
        bounds_radius: width,
        ..Default::default()
    })?;
    e.world.insert_bundle(
        id,
        (
            ShadowComponent { cast: false },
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
fn reflection_replaces_sky_even_for_an_offscreen_black_wall() -> Result<()> {
    use engine_render_core::SecondaryRays;
    let (mut e, cam, phase) = fixture(RenderOptions {
        shadow: ShadowMode::Off,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Hybrid,
        rays: SecondaryRays::Mega,
        ..Default::default()
    })?;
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
    panel(&mut e, &cam, mirror.id, 3., 14.)?;
    let wall = |emissive| MaterialAsset {
        emissive,
        base_color: [0., 0., 0., 1.],
        roughness: 1.,
        ..Default::default()
    };
    let back = assets.insert_named("reflection/back", wall([2., 0., 0.]));
    let id = panel(&mut e, &cam, back.id, -3., 20.)?;
    let red = capture(&mut e, &cam, phase, 16)?;
    assets.insert_with_id(back.id, wall([0., 0., 2.]));
    let blue = capture(&mut e, &cam, phase, 10)?;
    e.render_config.options.reflections = SurfaceMode::Screen;
    let screen = capture(&mut e, &cam, phase, 8)?;
    e.render_config.options.reflections = SurfaceMode::Off;
    let sky = capture(&mut e, &cam, phase, 8)?;
    e.render_config.options.reflections = SurfaceMode::Hybrid;
    assets.insert_with_id(back.id, wall([0.; 3]));
    let black = capture(&mut e, &cam, phase, 10)?;
    e.world.despawn(id);
    let miss = capture(&mut e, &cam, phase, 10)?;
    // Change only the transform. The receiver and the lighting revisions
    // remain stationary while a saturated reflection leaves the center.
    let animated = assets.insert_named("reflection/animated", wall([2., 0., 0.]));
    let id = panel(&mut e, &cam, animated.id, -3., 10.)?;
    let prior = capture(&mut e, &cam, phase, 14)?;
    e.world.set_world_transform(
        id,
        cam.world_pos + DVec3::new(32., 0., -3.),
        glam::Quat::IDENTITY,
        None,
    );
    let after = capture(&mut e, &cam, phase, 1)?;
    println!("Moving mirror image, receiver stationary {prior:?} -> {after:?}");
    assert!(prior[0] > after[0] + 90. && (after[0] - miss[0]).abs() < 4.);
    e.world.set_world_transform(
        id,
        cam.world_pos - DVec3::Z * 3.,
        glam::Quat::IDENTITY,
        None,
    );
    let restored = capture(&mut e, &cam, phase, 1)?;
    assert!((restored[0] - prior[0]).abs() < 5.);
    e.render_config.enable_taa = true;
    let with_aa = capture(&mut e, &cam, phase, 18)?;
    e.world.set_world_transform(
        id,
        cam.world_pos + DVec3::new(32., 0., -3.),
        glam::Quat::IDENTITY,
        None,
    );
    let aa_after = capture(&mut e, &cam, phase, 1)?;
    println!("Moving mirror with TAA {with_aa:?} -> {aa_after:?}");
    assert!((aa_after[0] - miss[0]).abs() < 6.);
    println!(
        "Rear panel red {red:?} blue {blue:?} screen {screen:?} sky {sky:?} black {black:?} miss {miss:?}"
    );
    assert!(red[0] > blue[0] + 60. && blue[2] > red[2] + 60.);
    assert!(black[2] + 5. < sky[2]);
    assert!((0..3).all(|i| (sky[i] - screen[i]).abs() < 2. && (sky[i] - miss[i]).abs() < 2.));
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn moving_leaf_reflection_uses_the_uploaded_pose_not_the_bind_pose() -> Result<()> {
    use engine_core::EntityTags as T;
    use engine_render_core::{RayWind, SecondaryRays};
    let (mut e, mut cam, phase) = fixture(RenderOptions {
        shadow: ShadowMode::Off,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Hybrid,
        rays: SecondaryRays::Mega,
        denoise: engine_render_core::DenoiseMode::Off,
        ..Default::default()
    })?;
    let mirror = e.assets.insert_named(
        "wind/mirror",
        MaterialAsset {
            base_color: [0.96, 0.96, 0.96, 1.],
            metallic: 1.,
            roughness: 0.08,
            ..Default::default()
        },
    );
    panel(&mut e, &cam, mirror.id, 3., 36.)?;
    // An offscreen emitter attached to the tip of an eight metre branch.
    // A change in camera wind alone has to move its reflected centroid.
    let mut leaf = primitives::unit_cube();
    for v in &mut leaf.positions {
        v[2] += 8.;
    }
    leaf.joints = vec![[4, 3, 0, 0]; leaf.positions.len()];
    leaf.weights = vec![[0.75, 0.25, 0., 0.]; leaf.positions.len()];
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
        tags: T::PERSISTENT | T::VISIBLE | T::WIND_ANIMATED | T::TRADITIONAL_MESH,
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
                mode: GeometryMode::Traditional,
                ..Default::default()
            },
        ),
    ));
    let mut measure = |mode, strength| -> Result<glam::Vec2> {
        e.render_config.options.ray_wind = mode;
        cam.wind_strength = strength;
        let _ = capture(&mut e, &cam, phase, 4)?;
        let frame = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
        if mode == RayWind::Near {
            assert!(frame.metrics.gpu_stream.ray_wind[2] > 0);
        }
        let mut center = glam::Vec2::ZERO;
        let mut count = 0;
        for (i, px) in frame.rgba8.unwrap().chunks_exact(4).enumerate() {
            if px[0] > 170 && px[1] < 45 && px[2] < 45 {
                center += glam::Vec2::new((i as u32 % SIZE[0]) as f32, (i as u32 / SIZE[0]) as f32);
                count += 1;
            }
        }
        assert!(count > 20);
        Ok(center / count as f32)
    };
    let rest = measure(RayWind::Near, 0.)?;
    let moved = measure(RayWind::Near, 3.)?;
    let fixed = measure(RayWind::Static, 3.)?;
    let restored = measure(RayWind::Near, 0.)?;
    println!("Wind reflection {rest:?} => {moved:?}, static {fixed:?}, restored {restored:?}");
    assert!(rest.distance(moved) > 2.);
    assert!(rest.distance(fixed) < 1. && rest.distance(restored) < 1.);
    Ok(())
}

fn display(x: f32) -> f32 {
    255. * ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).powf(1. / 2.2)
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn display_exposure_is_applied_once_and_metering_restarts_after_manual() -> Result<()> {
    use engine_render_core::CameraExposure::{Auto, Fixed, Physical};
    let (mut e, mut cam, phase) = fixture(RenderOptions {
        shadow: ShadowMode::Off,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        ..Default::default()
    })?;
    e.render_config.atmosphere.mist_density_and_globals[2] = 0.;
    let gray = e.assets.insert_named(
        "exposure/gray",
        MaterialAsset {
            shading: engine_assets::ShadingModel::Emitter,
            emissive: [0.18; 3],
            base_color: [0., 0., 0., 1.],
            ..Default::default()
        },
    );
    panel(&mut e, &cam, gray.id, 2., 32.)?;
    let mut measure = |mode, scene| -> Result<f32> {
        cam.exposure_ev = scene;
        e.render_config.options.exposure = mode;
        Ok(capture(&mut e, &cam, phase, 1)?[0])
    };
    let metered = measure(Auto, 0.)?;
    let linear = measure(Fixed { gain_ev: 0. }, 3.)?;
    let brighter = measure(Fixed { gain_ev: 1. }, -2.)?;
    let equivalent = measure(
        Physical {
            aperture: 1.,
            shutter_s: 1.,
            iso: 120.,
        },
        -6.,
    )?;
    let restarted = measure(Auto, 0.)?;
    println!(
        "Gray chart auto {metered:.2}, gain=1 {linear:.2}, gain=2 {brighter:.2}, physical {equivalent:.2}, auto again {restarted:.2}"
    );
    assert!((linear - display(0.18)).abs() < 2. && (brighter - display(0.36)).abs() < 2.);
    assert!((linear - equivalent).abs() < 1. && (metered - restarted).abs() < 2.);
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn transmission_separates_sheets_closed_solids_and_occluded_backgrounds() -> Result<()> {
    use engine_assets::OpticalLayers;
    use engine_render_core::{CameraExposure, SecondaryRays};
    let (mut e, cam, phase) = fixture(RenderOptions {
        exposure: CameraExposure::Fixed { gain_ev: 0. },
        shadow: ShadowMode::Off,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        rays: SecondaryRays::Mega,
        ..Default::default()
    })?;
    e.render_config.atmosphere.mist_density_and_globals[2] = 0.;
    let assets = e.assets.clone();
    let window = |thin, absorption| MaterialAsset {
        layers: OpticalLayers {
            thin,
            absorption,
            thickness: 0.008,
            transmission: 1.,
            ior: 1.5,
            ..Default::default()
        },
        base_color: [0., 0., 0., 1.],
        roughness: 0.09,
        metallic: 0.,
        ..Default::default()
    };
    let emitter = |emissive| MaterialAsset {
        shading: engine_assets::ShadingModel::Emitter,
        emissive,
        base_color: [0., 0., 0., 1.],
        ..Default::default()
    };
    let sheet = assets.insert_named("glass/pane", window(true, [0.; 3]));
    let back = assets.insert_named("glass/back", emitter([0.45, 0., 0.]));
    panel(&mut e, &cam, sheet.id, 2., 8.)?;
    let source = panel(&mut e, &cam, back.id, 6., 4.)?;
    let red = capture(&mut e, &cam, phase, 4)?;
    assets.insert_with_id(back.id, emitter([0., 0., 0.45]));
    let blue = capture(&mut e, &cam, phase, 2)?;
    e.render_config.options.transmission = SurfaceMode::Screen;
    let screen = capture(&mut e, &cam, phase, 2)?;
    assets.insert_with_id(back.id, emitter([0.45, 0., 0.]));
    let hidden = capture(&mut e, &cam, phase, 2)?;
    e.render_config.options.transmission = SurfaceMode::Off;
    let off = capture(&mut e, &cam, phase, 2)?;
    e.render_config.options.transmission = SurfaceMode::Hybrid;
    assets.insert_with_id(back.id, emitter([0.45; 3]));
    assets.insert_with_id(sheet.id, window(true, [0., 25., 180.]));
    let thin = capture(&mut e, &cam, phase, 2)?;
    let second = panel(&mut e, &cam, sheet.id, 3.5, 8.)?;
    let stacked = capture(&mut e, &cam, phase, 2)?;
    e.world.despawn(second);
    assets.insert_with_id(sheet.id, window(false, [0., 25., 180.]));
    let solid = capture(&mut e, &cam, phase, 2)?;
    e.render_config.enable_taa = true;
    assets.insert_with_id(sheet.id, window(true, [0.; 3]));
    let lit = capture(&mut e, &cam, phase, 10)?;
    e.world.set_world_transform(
        source,
        cam.world_pos + DVec3::new(35., 0., 6.),
        glam::Quat::IDENTITY,
        None,
    );
    let gone = capture(&mut e, &cam, phase, 1)?;
    println!("Glass {red:?} {blue:?}, screen {screen:?} {hidden:?}, off {off:?}");
    println!(
        "Absorption thin {thin:?}, stacked {stacked:?}, solid {solid:?}, TAA {lit:?} -> {gone:?}"
    );
    assert!(red[0] > red[2] + 100. && blue[2] > blue[0] + 100.);
    assert!(red[0] > off[0] + 80.);
    assert!((0..3).all(|i| (screen[i] - hidden[i]).abs() < 2.));
    assert!(thin[0] > thin[2] + 45. && thin[1] > solid[1] + 45.);
    assert!(thin[2] > stacked[2] + 25. && stacked[0] > 150.);
    assert!(lit[0] > gone[0] + 80.);
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn cloud_extinction_reaches_the_receiver_and_clear_sky_is_recoverable() -> Result<()> {
    use engine_render_core::{CameraExposure, CloudMode, FogMode, SecondaryRays};
    let (mut e, mut cam, phase) = fixture_at(
        RenderOptions {
            exposure: CameraExposure::Fixed { gain_ev: 0. },
            shadow: ShadowMode::Off,
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            transmission: SurfaceMode::Off,
            rays: SecondaryRays::Screen,
            clouds: CloudMode::Clear,
            fog: FogMode::Off,
            ..Default::default()
        },
        12.,
    )?;
    let normal = cam.sun_toward_sky.normalize();
    let matte = e.assets.insert_named(
        "sky/matte",
        MaterialAsset {
            base_color: [0.65, 0.65, 0.65, 1.],
            roughness: 1.,
            metallic: 0.,
            ..Default::default()
        },
    );
    cam.target = cam.world_pos - normal.as_dvec3();
    let id = panel(&mut e, &cam, matte.id, 3., 12.)?;
    e.world.set_world_transform(
        id,
        cam.world_pos - normal.as_dvec3() * 3.,
        glam::Quat::from_rotation_arc(-Vec3::Z, normal),
        None,
    );
    let clear = capture(&mut e, &cam, phase, 6)?;
    e.render_config.options.clouds = CloudMode::Overcast;
    let dark = capture(&mut e, &cam, phase, 5)?;
    e.render_config.options.clouds = CloudMode::Clear;
    let recovered = capture(&mut e, &cam, phase, 5)?;
    cam.target = cam.world_pos + normal.as_dvec3();
    // Use a narrower lens so the emitter occupies measurable screen area.
    cam.fov_y_rad = 0.18;
    e.render_config.options.exposure = CameraExposure::Fixed { gain_ev: -11. };
    let sun = capture(&mut e, &cam, phase, 4)?;
    e.render_config.options.clouds = CloudMode::Overcast;
    let behind = capture(&mut e, &cam, phase, 4)?;
    println!(
        "Noon matte {clear:?}, overcast {dark:?}, clear again {recovered:?}. Disk {sun:?} behind clouds {behind:?}"
    );
    assert!(clear[0] > dark[0] + 35.);
    assert!((0..3).all(|i| (clear[i] - recovered[i]).abs() <= 1.));
    assert!(sun[0] > behind[0] + 5.);
    // A pure absorbing medium has no source, even with a bright sky.
    cam.target = cam.world_pos - normal.as_dvec3();
    e.render_config.options.clouds = CloudMode::Clear;
    e.render_config.options.exposure = CameraExposure::Fixed { gain_ev: 0. };
    let white = e.assets.insert_named(
        "sky/white",
        MaterialAsset {
            shading: engine_assets::ShadingModel::Emitter,
            base_color: [0., 0., 0., 1.],
            emissive: [0.5; 3],
            ..Default::default()
        },
    );
    let screen = panel(&mut e, &cam, white.id, 1., 10.)?;
    e.world.set_world_transform(
        screen,
        cam.world_pos - normal.as_dvec3() * 2.,
        glam::Quat::from_rotation_arc(-Vec3::Z, normal),
        None,
    );
    let vacuum = capture(&mut e, &cam, phase, 4)?;
    e.render_config.atmosphere.fog_height_params = [0.55, 0., 0., 0.];
    e.render_config.atmosphere.fog_extent = [1000., 0., 60., 0.];
    e.render_config.atmosphere.fog_albedo_and_aerial = [0.; 4];
    e.render_config.options.fog = FogMode::Scene;
    let fog = capture(&mut e, &cam, phase, 4)?;
    println!("Two metre emissive panel {vacuum:?} -> {fog:?}");
    // The froxel volume begins at VF_Z_NEAR (1 m). The camera sees the
    // near face of the 12 cm panel, so only 94 cm are inside the volume.
    let expected = display(0.5 * (-0.55_f32 * (2. - 0.06 - 1.)).exp());
    assert!((vacuum[0] - display(0.5)).abs() < 2. && (fog[0] - expected).abs() < 2.);
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn thin_reflected_signs_survive_jitter_without_flashing() -> Result<()> {
    use engine_render_core::{CameraExposure, SecondaryRays};
    let (mut e, mut cam, phase) = fixture(RenderOptions {
        exposure: CameraExposure::Fixed { gain_ev: 0. },
        shadow: ShadowMode::Off,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Hybrid,
        rays: SecondaryRays::Mega,
        ..Default::default()
    })?;
    e.render_config.enable_taa = true;
    let mirror = e.assets.insert_named(
        "jitter/mirror",
        MaterialAsset {
            base_color: [0.94, 0.94, 0.94, 1.],
            roughness: 0.09,
            metallic: 1.,
            ..Default::default()
        },
    );
    panel(&mut e, &cam, mirror.id, 3., 24.)?;
    let sign = e.assets.insert_named(
        "jitter/sign",
        MaterialAsset {
            emissive: [3., 2., 0.5],
            ..Default::default()
        },
    );
    let mesh = e.assets.insert_named("jitter/bar", primitives::unit_cube());
    for i in -15..=15 {
        let id = e.world.spawn(EntitySpawnDesc {
            world_position: cam.world_pos + DVec3::new(f64::from(i) * 0.38, 0., -3.),
            mesh: mesh.id,
            material: sign.id,
            scale: Vec3::new(0.038, 7., 0.12),
            bounds_radius: 7.,
            ..Default::default()
        })?;
        e.world.insert_bundle(
            id,
            (
                ShadowComponent { cast: false },
                ClusterGeometryComponent {
                    mode: GeometryMode::Traditional,
                    ..Default::default()
                },
            ),
        );
    }
    let mut frames = Vec::new();
    for f in 0..64 {
        cam.jitter_ndc = jitter(f, SIZE[0], SIZE[1]);
        if let Some(frame) = e
            .step_frame(cam.clone(), FrameInput::WARMUP, f >= 48, None, phase)?
            .rgba8
        {
            frames.push(frame);
        }
    }
    let mut severe = 0;
    let mut bright = 0;
    let mut pixels = 0;
    for y in 56..124 {
        for x in 86..234 {
            let (peak, last) = oscillation(&frames, (y * SIZE[0] + x) as usize);
            severe += u32::from(peak > 22.);
            bright += u32::from(last > 70.);
            pixels += 1;
        }
    }
    println!("Reflected bars under jitter, severe {severe}, bright {bright}, total {pixels}");
    assert!(bright * 20 > pixels && bright * 2 < pixels);
    assert!(severe * 100 < pixels);
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn dense_lighting_tracks_visibility_and_rejects_removed_lights() -> Result<()> {
    use engine_core::EntityTags;
    use engine_render_core::{CameraExposure, DenoiseMode, DirectMode, LocalShadows};
    use engine_world::LightComponent;
    let (mut e, cam, phase) = fixture(RenderOptions {
        exposure: CameraExposure::Fixed { gain_ev: 0. },
        direct: DirectMode::Clustered,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        local_shadows: LocalShadows::Mega,
        shadow: ShadowMode::Mega,
        ..Default::default()
    })?;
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
    let exact = capture(&mut e, &cam, phase, 10)?;
    e.render_config.options.direct = DirectMode::Mega;
    let mut stats = |mode| -> Result<([f32; 3], f32)> {
        e.render_config.options.denoise = mode;
        let mut sum = [0.; 3];
        let mut change = 0_u64;
        let mut previous = Vec::new();
        for i in 0..56 {
            let Some(now) = e
                .step_frame(cam.clone(), FrameInput::WARMUP, i >= 24, None, phase)?
                .rgba8
            else {
                continue;
            };
            for y in 70..110 {
                for x in 140..180 {
                    let p = ((y * SIZE[0] + x) * 4) as usize;
                    for k in 0..3 {
                        sum[k] += f32::from(now[p + k]);
                        if !previous.is_empty() {
                            change += u64::from(now[p + k].abs_diff(previous[p + k]));
                        }
                    }
                }
            }
            previous = now;
        }
        Ok((
            sum.map(|s| s / (1600. * 32.)),
            change as f32 / (1600. * 3. * 31.),
        ))
    };
    let (raw, drift) = stats(DenoiseMode::Off)?;
    let (filtered, residual) = stats(DenoiseMode::RelaxAtrous)?;
    e.world.despawn(block);
    let first = capture(&mut e, &cam, phase, 1)?;
    let after = capture(&mut e, &cam, phase, 11)?;
    e.render_config.options.direct = DirectMode::Clustered;
    let unblocked = capture(&mut e, &cam, phase, 8)?;
    e.render_config.options.direct = DirectMode::Mega;
    capture(&mut e, &cam, phase, 16)?;
    for id in ids {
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
    assert!((first[0] - unblocked[0]).abs() < 30.);
    assert!(
        (0..3).all(|i| (after[i] - unblocked[i]).abs() < 6. && (removed[i] - dark[i]).abs() < 3.)
    );
    Ok(())
}
