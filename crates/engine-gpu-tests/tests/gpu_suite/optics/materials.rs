//! Exposure modes, interpreted material programs, and optical transmission layer checks.
use super::*;
use engine_assets::{
    MaterialGraph, OpticalLayers, TextureAsset,
    material_graph::{Input, Node},
};
use engine_render_core::CameraExposure::{Auto, Fixed, Physical};

fn display(x: f32) -> f32 {
    255. * ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).powf(1. / 2.2)
}

/// Phase 1 (cold auto-exposure): display exposure is applied once and metering restarts after manual.
pub(super) fn check_exposure_modes(
    e: &mut EngineRuntime,
    base_cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    let mut cam = base_cam.clone();
    let gray = e.assets.insert_named(
        "exposure/gray",
        MaterialAsset {
            shading: engine_assets::ShadingModel::EMITTER,
            emissive: [0.18; 3],
            base_color: [0., 0., 0., 1.],
            ..Default::default()
        },
    );
    let id = panel(e, &cam, gray.id, 2., 32.)?;
    let mut measure = |mode, scene| -> Result<f32> {
        cam.exposure_ev = scene;
        e.render_config.options.exposure = mode;
        Ok(capture(e, &cam, phase, 1)?[0])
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
    Ok(vec![id])
}

/// Phase 2: material program matches baked value and respects visibility slice.
pub(super) fn check_material_program_slice(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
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
    let id = spawn_traditional(
        e,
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
    let shader = capture(e, cam, phase, 16)?;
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
    let reference = capture(e, cam, phase, 8)?;
    let mut cut = wall;
    cut.parameter[3] = 0.;
    assets.insert_with_id(mat.id, cut);
    let hidden = capture(e, cam, phase, 8)?;
    println!("Baked {compiled:?} GPU {shader:?} reference {reference:?} hidden {hidden:?}");
    assert!(shader[2] > shader[0]);
    assert!((0..3).all(|i| (shader[i] - reference[i]).abs() < 3.));
    assert!((0..3).any(|i| (shader[i] - hidden[i]).abs() > 50.));
    Ok(vec![id])
}

/// Phase 3: transmission separates sheets, closed solids and occluded backgrounds.
pub(super) fn check_transmission_layers(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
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
    let pane = panel(e, cam, sheet.id, 2., 8.)?;
    let source = panel(e, cam, back.id, 6., 4.)?;
    let red = capture(e, cam, phase, 4)?;
    assets.insert_with_id(back.id, emitter([0., 0., 0.45]));
    let blue = capture(e, cam, phase, 2)?;
    e.render_config.options.transmission = SurfaceMode::Screen;
    let screen = capture(e, cam, phase, 2)?;
    assets.insert_with_id(back.id, emitter([0.45, 0., 0.]));
    let hidden = capture(e, cam, phase, 2)?;
    e.render_config.options.transmission = SurfaceMode::Off;
    let off = capture(e, cam, phase, 2)?;
    e.render_config.options.transmission = SurfaceMode::Hybrid;
    assets.insert_with_id(back.id, emitter([0.45; 3]));
    assets.insert_with_id(sheet.id, window(true, [0., 25., 180.]));
    let thin = capture(e, cam, phase, 2)?;
    let second = panel(e, cam, sheet.id, 3.5, 8.)?;
    let stacked = capture(e, cam, phase, 2)?;
    e.world.despawn(second);
    assets.insert_with_id(sheet.id, window(false, [0., 25., 180.]));
    let solid = capture(e, cam, phase, 2)?;
    e.render_config.enable_taa = true;
    assets.insert_with_id(sheet.id, window(true, [0.; 3]));
    let lit = capture(e, cam, phase, 10)?;
    e.world.set_world_transform(
        source,
        cam.world_pos + DVec3::new(35., 0., 6.),
        glam::Quat::IDENTITY,
        None,
    );
    let gone = capture(e, cam, phase, 1)?;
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
    Ok(vec![pane, source])
}
