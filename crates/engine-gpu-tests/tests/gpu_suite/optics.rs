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
mod hud;
mod lights;
mod market;
mod ray_fixture;
mod reconstruction;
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

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn offscreen_emitter_tints_receiver_without_casting_a_shadow() -> Result<()> {
    check_emissive_bounce(IndirectMode::Gi12)
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn offscreen_motion_shortens_only_moving_gather_history() -> Result<()> {
    use engine_core::EntityTags;
    use engine_render_core::{RadianceMode, SecondaryRays};
    let (mut e, mut cam, phase) = fixture(RenderOptions {
        rays: SecondaryRays::Hardware,
        radiance_cache: RadianceMode::Off,
        reflections: SurfaceMode::Off,
        ..Default::default()
    })?;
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
    panel(&mut e, &cam, matte.id, 3., 12.)?;
    let wall = panel(&mut e, &cam, glow.id, -2., 40.)?;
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
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn irradiance_field_reuses_overlap_after_travel_and_clears_on_explicit_cut() -> Result<()> {
    use engine_render_core::RadianceMode;
    let (mut e, mut cam, phase) = fixture_sized(
        RenderOptions {
            indirect: IndirectMode::Irradiance,
            radiance_cache: RadianceMode::Off,
            reflections: SurfaceMode::Off,
            ..Default::default()
        },
        20.65,
        [323, 185],
    )?;
    let surface = e
        .assets
        .insert_named("field/receiver", MaterialAsset::default());
    panel(&mut e, &cam, surface.id, 35., 110.)?;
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
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn irradiance_field_tracks_an_offscreen_emissive_edit() -> Result<()> {
    check_emissive_bounce(IndirectMode::Irradiance)
}

fn check_emissive_bounce(indirect: IndirectMode) -> Result<()> {
    let (mut engine, cam, phase) = fixture(RenderOptions {
        indirect,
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
        let wall = panel(&mut engine, &cam, black.id, -0.75, 48.)?;
        let inserted = capture(&mut engine, &cam, phase, 1)?;
        let blocked = capture(&mut engine, &cam, phase, 18)?;
        engine.world.despawn(wall);
        let reopened = capture(&mut engine, &cam, phase, 10)?;
        println!(
            "Field blue {blue:?} inserted {inserted:?} blocked {blocked:?} reopened {reopened:?}"
        );
        assert!(blocked[2] < blue[2] * 0.25 && inserted[2] < blue[2] * 0.5);
        assert!((reopened[2] - blue[2]).abs() < 20.);
    }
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
    let stats = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream;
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
        cold,
        rc_screen,
        rc_world,
        rc_sky,
        far,
        _,
    ] = stats.directional;
    let [candidates, pixels, gaps] = stats.probe_coverage;
    use engine_render_core::layout::draw_flags::{
        RC_BUDGET, RC_MAX_UPDATES, RC_PAGES, RC_RES, RC_TILE, WC_CAPACITY,
    };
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
    assert!(
        marked >= ready
            && ready > 0
            && traced <= marked
            && traced <= RC_MAX_UPDATES
            && cold <= traced
    );
    let [coarse, fine, stalls, live] = stats.radiance_pages;
    // A coarse direction covers exactly four texels. A refined tile
    // replaces the parent and consumes four times as many real rays.
    assert_eq!(coarse * 4 + fine, traced * RC_RES * RC_RES);
    // Cold coverage may spill into the temporary atlas, but it can only
    // buy the minimum rate and it cannot displace any full-rate work.
    assert!(coarse + fine <= (4 * RC_BUDGET).max(cold) * (RC_RES / 2).pow(2));
    if cold > 4 * RC_BUDGET {
        assert_eq!(traced, cold);
        assert_eq!(fine, 0);
    }
    assert_eq!(coarse % (RC_TILE * RC_TILE), 0);
    assert_eq!(fine % (4 * RC_TILE * RC_TILE), 0);
    assert!(traced > 0 && rc_screen + rc_world + rc_sky <= coarse + fine);
    assert!(stalls == 0 && live >= ready && live <= RC_PAGES);
    assert!(stats.probe_recovery.iter().sum::<u32>() <= gaps);
    assert!(far > 0);
    assert!(stats.radiance_merged > 0 && stored + stats.radiance_merged + full <= offers);
    assert!(
        main > 0 && offers >= main && stored > 0 && stored < offers,
        "{counts:?}"
    );
    e.render_config.options.radiance_cache = engine_render_core::RadianceMode::World;
    let world = capture(&mut e, &cam, phase, 32)?;
    let world_stats = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream;
    assert!(world_stats.world_cache[1] > 0);
    assert_eq!(world_stats.directional, [0; 9]);
    e.render_config.options.radiance_cache = engine_render_core::RadianceMode::Off;
    let uncached = capture(&mut e, &cam, phase, 32)?;
    let disabled = e
        .step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?
        .metrics
        .gpu_stream;
    assert_eq!(disabled.radiance[2..], [0; 4]);
    assert_eq!(disabled.world_cache[0..11], [0; 11]);
    assert_eq!(disabled.directional, [0; 9]);
    e.render_config.options.radiance_cache = engine_render_core::RadianceMode::Auto;
    e.render_config.options.indirect = IndirectMode::Ibl;
    let control = capture(&mut e, &cam, phase, 10)?;
    e.render_config.options.indirect = IndirectMode::Gi12;
    let _ = capture(&mut e, &cam, phase, 32)?;
    e.world.despawn(lamp);
    let unlit = capture(&mut e, &cam, phase, 12)?;
    // Splitting an unshadowed lamp into many coincident emitters with the
    // same total flux cannot make the secondary surface go dark.
    for _ in 0..96 {
        e.world.spawn(EntitySpawnDesc {
            tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
            world_position: cam.world_pos - DVec3::Z * 4.2,
            light: Some(LightComponent::point([1., 0., 0.], 200. / 96., 4., 0.1)),
            ..Default::default()
        })?;
    }
    let split = capture(&mut e, &cam, phase, 54)?;
    check_near_occlusion(&mut e, &cam, phase, dark[0])?;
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
    Ok(())
}

fn check_near_occlusion(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    dark: f32,
) -> Result<()> {
    use engine_render_core::RadianceMode;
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
    let with_aa = capture(&mut e, &jittered(PRE), phase, 1)?;
    assert!(with_aa[0] > miss[0] + 90.);
    e.world.set_world_transform(
        id,
        cam.world_pos + DVec3::new(32., 0., -3.),
        glam::Quat::IDENTITY,
        None,
    );
    let aa_after = capture(&mut e, &jittered(PRE + 1), phase, 1)?;
    e.world.set_world_transform(
        id,
        cam.world_pos - DVec3::Z * 3.,
        glam::Quat::IDENTITY,
        None,
    );
    let aa_restored = capture(&mut e, &jittered(PRE + 2), phase, 1)?;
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
    let hybrid = capture(&mut e, &cam, phase, 10)?;
    e.render_config.options.reflections = SurfaceMode::Screen;
    let ssr = capture(&mut e, &cam, phase, 10)?;
    println!("Black dielectric, offscreen red emitter: auto {hybrid:?}, screen {ssr:?}");
    assert!(
        hybrid[0] > ssr[0] + 60.,
        "black dielectric {hybrid:?} vs {ssr:?}"
    );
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

fn check_leaf_reflection(backend: engine_render_core::RayAccelBackend) -> Result<()> {
    use engine_core::EntityTags as T;
    use engine_render_core::{RayAccelBackend, RayWind, SecondaryRays};
    let (mut e, mut cam, validation) = ray_fixture::isolated(RenderOptions {
        ray_backend: backend,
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
    let eye = cam.world_pos;
    let row = e.world.spawn(EntitySpawnDesc {
        tags: T::PERSISTENT | T::VISIBLE | T::WIND_ANIMATED | T::CLUSTER_LOD,
        world_position: eye - DVec3::Z * 10.,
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
        // Standard KHR builds plant BLASes from the original triangle stream.
        assert!(rest.distance(moved) < 1.);
    } else {
        assert!(rest.distance(moved) > 2.);
    }
    assert!(rest.distance(fixed) < 1. && rest.distance(restored) < 1.);
    // Beyond the deformation cutoff the emitter must remain in the TLAS at rest.
    let far = eye - DVec3::Z * 26.;
    e.world
        .set_world_transform(row, far, glam::Quat::IDENTITY, None);
    let distant = measure(&mut e, RayWind::Near, 3., 0)?;
    assert!(rest.distance(distant) < 1.);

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
    e.flush_gpu()?;
    drop(e);
    validation.finish()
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
