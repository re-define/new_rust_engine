//! Controlled optical tests use real Vulkan passes, not scene-specific switches.
use super::*;
use engine_assets::{MaterialAsset, primitives};
use engine_render_core::{
    CameraSnapshot, IndirectMode, ParticleMode, ReflectionMode, RenderOptions, ShadowMode,
};
use engine_runtime::EngineRuntime;
use engine_world::{ClusterGeometryComponent, EntitySpawnDesc, GeometryMode, ShadowComponent};
use glam::{DVec3, Vec3};

const SIZE: [u32; 2] = [320, 180];

fn fixture(options: RenderOptions) -> Result<(EngineRuntime, CameraSnapshot, &'static str)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/afterlight"))?;
    let run = packages::StudioRun {
        hour: Some(20.65),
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
        reflections: ReflectionMode::Off,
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
