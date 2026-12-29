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
    fixture_sized(options, hour, SIZE)
}

fn fixture_sized(
    options: RenderOptions,
    hour: f32,
    size: [u32; 2],
) -> Result<(EngineRuntime, CameraSnapshot, &'static str)> {
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        hour: Some(hour),
        validation: engine_runtime::ResourceValidation::capture(),
        size,
        render: RenderOptions {
            particles: ParticleMode::Off,
            ..options
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    // Scene installation supplies its own weather, particles and scatter. These
    // controlled measurements must start with the exact options under test.
    engine.render_config.options = run.render;
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = true;
    engine.render_config.enable_taa = false;
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
        false,
        FrameInput::WARMUP,
    );
    let center = DVec3::new(0., 340., 0.);
    let cam = make_camera(
        scene.camera(),
        (center, center + DVec3::Z),
        size,
        size,
        &cel,
        [0.; 2],
    );
    Ok((engine, cam, cel.phase))
}

mod daylight;
mod filtering;
mod gi;
mod hud;
mod lights;
mod market;
mod ray_fixture;
mod reconstruction;
mod reflections;
mod rvt;

fn image(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    frames: usize,
) -> Result<Vec<u8>> {
    for _ in 1..frames {
        e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?;
    }
    Ok(
        e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?
            .rgba8
            .unwrap(),
    )
}

fn center_pixels(radius: u32) -> impl Iterator<Item = usize> {
    (SIZE[1] / 2 - radius..SIZE[1] / 2 + radius).flat_map(move |y| {
        (SIZE[0] / 2 - radius..SIZE[0] / 2 + radius).map(move |x| ((x + y * SIZE[0]) * 4) as usize)
    })
}

fn center_mean(frame: &[u8], radius: u32) -> [f32; 3] {
    let mut result = [0.; 3];
    for i in center_pixels(radius) {
        for (c, sum) in result.iter_mut().enumerate() {
            *sum += f32::from(frame[i + c]);
        }
    }
    result.map(|v| v / (4 * radius * radius) as f32)
}

fn capture(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    frames: usize,
) -> Result<[f32; 3]> {
    Ok(center_mean(&image(e, cam, phase, frames)?, 20))
}

fn spawn_traditional(
    e: &mut EngineRuntime,
    desc: EntitySpawnDesc,
    cast_shadow: bool,
) -> Result<engine_core::EntityId> {
    let id = e.world.spawn(desc)?;
    assert!(e.world.insert_bundle(
        id,
        (
            ShadowComponent { cast: cast_shadow },
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                ..Default::default()
            },
        ),
    ));
    Ok(id)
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
    spawn_traditional(
        e,
        EntitySpawnDesc {
            world_position: cam.world_pos + DVec3::Z * z,
            mesh: mesh.id,
            material,
            scale: Vec3::new(width, width, 0.12),
            bounds_radius: width,
            ..Default::default()
        },
        false,
    )
}

fn spawn_light(
    e: &mut EngineRuntime,
    world_position: DVec3,
    light: engine_world::LightComponent,
) -> Result<engine_core::EntityId> {
    e.world.spawn(EntitySpawnDesc {
        tags: engine_core::EntityTags::PERSISTENT | engine_core::EntityTags::LIGHT,
        world_position,
        light: Some(light),
        ..Default::default()
    })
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
        TextureAsset::new("layer", 4, 4, false, [255, 0, 0, 255].repeat(16)),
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
    spawn_traditional(
        &mut e,
        EntitySpawnDesc {
            mesh: cube.id,
            material: mat.id,
            world_position: cam.world_pos + 3. * DVec3::Z,
            scale: Vec3::new(10., 10., 0.2),
            bounds_radius: 10.,
            ..Default::default()
        },
        false,
    )?;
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
    let gray = e.assets.insert_named(
        "exposure/gray",
        MaterialAsset {
            shading: engine_assets::ShadingModel::EMITTER,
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
        shading: engine_assets::ShadingModel::EMITTER,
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
    use engine_render_core::{CameraExposure, CloudMode, SecondaryRays};
    let (mut e, mut cam, phase) = fixture_at(
        RenderOptions {
            exposure: CameraExposure::Fixed { gain_ev: 0. },
            shadow: ShadowMode::Off,
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            transmission: SurfaceMode::Off,
            rays: SecondaryRays::Screen,
            clouds: CloudMode::Clear,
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
    Ok(())
}
