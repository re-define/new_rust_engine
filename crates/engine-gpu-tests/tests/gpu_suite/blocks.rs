//! Real indirect draws, visibility decoding and original/aggregate agreement.
use super::*;
use engine_assets::{MaterialAsset, MeshFlags, primitives};
use engine_core::EntityTags as T;
use engine_render_core::{
    CameraSnapshot, DirectMode, IndirectMode, ParticleMode, PcgMode, RenderOptions, ShadowMode,
    layout::{MAX_LIGHTS, VIS_DIRECT_PRIM_BITS, VIS_INDEXED_PRIM_BITS},
};
use engine_runtime::{EngineConfig, EngineRuntime};
use engine_world::{
    ChunkBlueprint, EntitySpawnDesc, LightComponent, RepresentationConfig, StreamingConfig,
    static_scene,
};
use glam::{DVec3, Vec3};

fn fixture(
    [width, height]: [u32; 2],
) -> Result<(
    EngineRuntime,
    CameraSnapshot,
    engine_runtime::ResourceValidation,
)> {
    let validation = engine_runtime::ResourceValidation::capture();
    let mut engine = EngineRuntime::new(
        EngineConfig {
            validation: validation.clone(),
            width,
            height,
            streaming: StreamingConfig {
                representation: Some(RepresentationConfig {
                    leaf_m: 32.,
                    levels: 2,
                    aggregate_m: 80.,
                    hysteresis_m: 12.,
                    prewarm_m: 32.,
                    max_error_px: 1.5,
                    warmup_frames: 5,
                }),
                ..Default::default()
            },
            render: RenderOptions {
                shadow: ShadowMode::Vsm,
                particles: ParticleMode::Off,
                pcg: PcgMode::Off,
                indirect: IndirectMode::Ibl,
                ..Default::default()
            },
            ..Default::default()
        },
        None,
    )?;
    engine.render_config.capture_visibility = true;
    engine.render_config.enable_taa = false;
    let cam = standalone_camera(
        [width, height],
        DVec3::Z * 5.,
        DVec3::ZERO,
        12.,
        Vec3::new(0.3, 0.8, 0.5),
    );
    Ok((engine, cam, validation))
}

/// A deterministic 128 x 72 grid puts every direct draw on screen. Checking
/// distinct GPUScene IDs catches aliases even when the submission count is correct.
#[test]
#[ignore = "requires a Vulkan device"]
fn direct_indexed_hits_survive_the_legacy_8192_visibility_limit() -> Result<()> {
    const COLS: usize = 128;
    const ROWS: usize = 72;
    let (mut engine, cam, validation) = fixture([960, 540])?;
    let mesh = engine
        .assets
        .insert_named("crowd/cube", primitives::unit_cube());
    let material = engine
        .assets
        .insert_named("crowd/matte", MaterialAsset::default());
    for row in 0..ROWS {
        for col in 0..COLS {
            engine.world.spawn(EntitySpawnDesc {
                world_position: DVec3::new(
                    col as f64 - (COLS - 1) as f64 * 0.5,
                    row as f64 - (ROWS - 1) as f64 * 0.5,
                    0.,
                ) * 0.06,
                scale: Vec3::splat(0.04),
                bounds_radius: 0.04,
                tags: T::VISIBLE | T::PERSISTENT | T::TRADITIONAL_MESH,
                mesh: mesh.id,
                material: material.id,
                ..Default::default()
            })?;
        }
    }
    let frame = engine.step_frame(cam, FrameInput::WARMUP, true, None, "Noon")?;
    assert_eq!(
        frame.metrics.gpu_stream.gpu_scene_instances as usize,
        COLS * ROWS,
        "the entire crowd must reach GPUScene before testing visibility"
    );
    let ids = frame
        .metrics
        .visibility
        .unwrap()
        .iter()
        .map(|&v| v as u32)
        .filter(|&id| id >> 30 == 3)
        .map(|id| (id & ((1 << 30) - 1)) >> VIS_DIRECT_PRIM_BITS)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(
        ids.len(),
        COLS * ROWS,
        "direct indexed hits missing or aliased"
    );
    engine.flush_gpu()?;
    drop(engine);
    validation.finish()
}

#[test]
#[ignore = "requires a Vulkan device"]
fn indexed_render_blocks_recover_primitives_beyond_the_first_16_bit_segment() -> Result<()> {
    const SEGMENT_TRIS: usize = 1 << VIS_INDEXED_PRIM_BITS;
    let (mut engine, cam, validation) = fixture([320, 180])?;
    let assets = engine.assets.clone();
    let mut cube = primitives::unit_cube();
    // The page's explicit traditional policy must override asset eligibility.
    cube.flags = MeshFlags::DAG_ELIGIBLE;
    let source = assets.insert_named("wide/indexed", cube.clone());
    let mut rows = Vec::new();
    for (label, x, emissive) in [("red", -1., [5., 0., 0.]), ("blue", 1., [0., 0., 5.])] {
        let mat = assets.insert_named(
            label,
            MaterialAsset {
                emissive,
                ..Default::default()
            },
        );
        rows.push(EntitySpawnDesc {
            world_position: DVec3::X * x,
            scale: Vec3::splat(1.5),
            mesh: source.id,
            material: mat.id,
            tags: T::VISIBLE | T::SPATIALLY_LOADED | T::TRADITIONAL_MESH | T::CAST_SHADOW,
            ..Default::default()
        });
    }
    // A shared indexed draw with two transforms and different material slots.
    static_scene::install_cells(
        &mut engine.world,
        &assets,
        [ChunkBlueprint {
            shared_entities: rows,
            ..Default::default()
        }],
    )?;
    let capture = |engine: &mut EngineRuntime| -> Result<_> {
        for _ in 0..5 {
            engine.step_frame(cam.clone(), FrameInput::WARMUP, false, None, "Noon")?;
        }
        let out = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, "Noon")?;
        assert_eq!(out.metrics.gpu_stream.static_blocks.indexed_rows, 2);
        assert_eq!(out.metrics.gpu_stream.dag_instances_active, 0);
        let vis = out.metrics.visibility.unwrap();
        let rgba = out.rgba8.unwrap();
        Ok([121, 199].map(|x| {
            let px = 90 * 320 + x;
            (
                vis[px] as u32,
                [rgba[4 * px], rgba[4 * px + 1], rgba[4 * px + 2]],
            )
        }))
    };
    let reference = capture(&mut engine)?;
    assert!(reference.iter().all(|(id, _)| id >> 30 == 3));
    assert!(
        reference[0].1[0] > reference[0].1[2] && reference[1].1[2] > reference[1].1[0],
        "{reference:?}"
    );
    for segments in [1, 2] {
        let mut wide = cube.clone();
        // The first N segments are degenerate. Only the final segment has area.
        wide.indices = vec![0; segments * SEGMENT_TRIS * 3];
        wide.indices.extend_from_slice(&cube.indices);
        assets.insert_with_id(source.id, wide);
        let samples = capture(&mut engine)?;
        let mut slots =
            samples.map(|(id, _)| ((id & ((1 << 29) - 1)) >> VIS_INDEXED_PRIM_BITS) as usize);
        slots.sort_unstable();
        assert_eq!(slots, [segments, 2 * segments + 1], "{samples:?}");
        for (&(idx, color), (direct, expected)) in samples.iter().zip(reference) {
            assert_eq!(idx >> 30, 2);
            assert_eq!(
                idx & ((1 << VIS_INDEXED_PRIM_BITS) - 1),
                direct & ((1 << VIS_DIRECT_PRIM_BITS) - 1),
                "different cube triangle after adding {segments} degenerate segments"
            );
            assert!(
                color.iter().zip(expected).all(|(&c, e)| c.abs_diff(e) < 12),
                "{samples:?} vs {reference:?}"
            );
        }
    }
    engine.flush_gpu()?;
    drop(engine);
    validation.finish()
}

#[test]
#[ignore = "requires a Vulkan device"]
fn indexed_hlod_keeps_lighting_under_nonuniform_scale() -> Result<()> {
    let (mut engine, mut cam, validation) = fixture([320, 180])?;
    engine.render_config.enable_shadows = false;
    cam.world_pos = DVec3::new(4., 0., 8.);
    cam.target = DVec3::new(4., 0., 2.);
    let sun = Vec3::Z;
    cam.sun_toward_sky = sun;
    cam.moon_toward_sky = -sun;
    engine.world.spawn(EntitySpawnDesc {
        light: Some(LightComponent::directional([1.; 3], 4., 0.25, 0.)),
        rotation: glam::Quat::from_rotation_arc(Vec3::NEG_Z, -sun),
        ..Default::default()
    })?;
    let mut surface = primitives::unit_cube();
    // An oblique authored normal distinguishes M*n from inverse-transpose(M)*n.
    surface
        .normals
        .fill(Vec3::new(1., 0.5, 1.).normalize().to_array());
    let mesh = engine.assets.insert_named("normal/test", surface).id;
    let material = engine
        .assets
        .insert_named(
            "normal/pbr",
            MaterialAsset {
                roughness: 0.85,
                ..Default::default()
            },
        )
        .id;
    static_scene::install_cells(
        &mut engine.sim.world,
        &engine.sim.assets,
        [ChunkBlueprint {
            shared_entities: [(2., 1.5, 0.), (4., 1.5, 0.47), (6., -1.5, -0.2)]
                .map(|(x, scale_x, yaw)| EntitySpawnDesc {
                    mesh,
                    material,
                    world_position: DVec3::new(x, 0., 2.),
                    scale: Vec3::new(scale_x, 2., 0.35),
                    rotation: glam::Quat::from_rotation_y(yaw),
                    tags: T::VISIBLE | T::SPATIALLY_LOADED | T::TRADITIONAL_MESH,
                    ..Default::default()
                })
                .to_vec(),
            ..Default::default()
        }],
    )?;
    let mut grid = engine.world.config().representation.unwrap();
    grid.hysteresis_m = 0.;
    let nodes = engine
        .world
        .representation_index()
        .unwrap()
        .nodes()
        .to_vec();
    let pages = engine
        .world
        .resource::<static_scene::StaticScene>()
        .unwrap()
        .pages()
        .len();
    let mut coverage: Option<Vec<bool>> = None;
    let mut sample =
        |threshold: f32, expected_indexed: u32, expected_dag: u32| -> Result<Vec<u8>> {
            grid.aggregate_m = threshold;
            engine
                .world
                .install_representations(engine_world::RepresentationIndex::new(
                    grid,
                    nodes.clone(),
                    pages as u32,
                )?)?;
            let total = expected_indexed + expected_dag;
            for _ in 0..8 {
                let step =
                    engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, "Noon")?;
                if let Some(reference) = &coverage {
                    let stats = step.metrics.gpu_stream.static_blocks;
                    assert_eq!(stats.transition_rows, 4 - total);
                    assert_eq!(stats.skipped_transitions, 0);
                    let pixels = step.metrics.visibility.unwrap();
                    let changed = reference
                        .iter()
                        .zip(pixels.iter())
                        .filter(|(a, b)| **a != (**b != 0))
                        .count();
                    assert_eq!(changed, 0, "transition left uncovered pixels");
                }
            }
            let frame = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, "Noon")?;
            assert_eq!(
                frame.metrics.gpu_stream.static_blocks.indexed_rows,
                expected_indexed
            );
            assert_eq!(frame.metrics.gpu_stream.dag_instances_active, expected_dag);
            let rgba = frame.rgba8.unwrap();
            let vis = frame.metrics.visibility.unwrap();
            coverage = Some(vis.iter().map(|v| *v != 0).collect());
            let expected_vis_kind = if expected_dag > 0 { 0 } else { 3 };
            let mut samples = vec![];
            for x in [105, 160, 215] {
                let i = 90 * 320 + x;
                assert_eq!((vis[i] as u32) >> 30, expected_vis_kind);
                samples.extend_from_slice(&rgba[4 * i..4 * i + 3]);
            }
            Ok(samples)
        };
    let before = sample(80., 3, 0)?;
    let merged = sample(1., 0, 1)?;
    let again = sample(80., 3, 0)?;
    println!("Scaled indexed surface {before:?} -> {merged:?} -> {again:?}");
    for other in [merged, again] {
        assert!(
            before.iter().zip(&other).all(|(a, b)| a.abs_diff(*b) <= 3),
            "{before:?} -> {other:?}"
        );
    }
    engine.flush_gpu()?;
    drop(engine);
    validation.finish()
}

/// Exercise both stochastic MegaLights (full MAX_LIGHTS froxel, last vs first slot)
/// and Clustered direct lighting (sweeping from MAX_LIGHTS to 1 across packed lane boundaries).
#[test]
#[ignore = "requires a Vulkan device"]
fn clustered_and_mega_froxel_preserve_the_last_light_at_capacity() -> Result<()> {
    let (mut engine, cam, validation) = fixture([320, 180])?;
    check_mega_froxel_max_lights(&mut engine, &cam)?;
    check_clustered_froxel_sweep(&mut engine, &cam)?;
    engine.flush_gpu()?;
    drop(engine);
    validation.finish()
}

fn check_mega_froxel_max_lights(engine: &mut EngineRuntime, cam: &CameraSnapshot) -> Result<()> {
    // Phase 1: Full MAX_LIGHTS froxel under stochastic MegaLights (last slot vs first slot).
    engine.render_config.options.direct = DirectMode::Mega;
    let probe_mesh = engine
        .assets
        .insert_named("light/probe", primitives::unit_cube());
    let probe_mat = engine
        .assets
        .insert_named("light/white", MaterialAsset::default());
    let probe = engine.world.spawn(EntitySpawnDesc {
        mesh: probe_mesh.id,
        material: probe_mat.id,
        tags: T::VISIBLE | T::PERSISTENT | T::TRADITIONAL_MESH,
        scale: Vec3::splat(1.5),
        ..Default::default()
    })?;
    let lamp = |power| LightComponent::point([1., 0., 0.], power, 6., 0.1);
    let mut lights = Vec::new();
    for _ in 0..MAX_LIGHTS {
        lights.push(engine.world.spawn(EntitySpawnDesc {
            world_position: DVec3::Z * 2.,
            light: Some(lamp(0.)),
            tags: T::LIGHT | T::PERSISTENT,
            ..Default::default()
        })?);
    }
    let capture = |engine: &mut EngineRuntime| -> Result<Vec<u8>> {
        let cut = FrameInput::WARMUP.with_camera_cut();
        engine.step_frame(cam.clone(), cut, false, None, "Noon")?;
        let out = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, "Noon")?;
        assert_eq!(
            out.metrics.gpu_stream.lights,
            [MAX_LIGHTS, MAX_LIGHTS, 0],
            "including unlit lamps, the full light list must reach the GPU"
        );
        let i = 4 * (90 * 320 + 160);
        Ok(out.rgba8.unwrap()[i..i + 3].to_vec())
    };
    let dark = capture(engine)?;
    let last = *lights.last().unwrap();
    engine.world.insert_component(last, lamp(36.));
    let end = capture(engine)?;
    engine.world.insert_component(last, lamp(0.));
    engine.world.insert_component(lights[0], lamp(36.));
    let first = capture(engine)?;
    assert!(end[0].saturating_sub(dark[0]) > 36, "{dark:?} vs {end:?}");
    assert!(
        first.iter().zip(&end).all(|(a, b)| a.abs_diff(*b) < 5),
        "{first:?} vs {end:?}"
    );
    engine.world.despawn(probe);
    despawn_all(&mut engine.world, &mut lights);
    Ok(())
}

fn check_clustered_froxel_sweep(engine: &mut EngineRuntime, cam: &CameraSnapshot) -> Result<()> {
    // Phase 2: Clustered direct sweep across packed index lanes and group boundaries.
    engine.render_config.options.direct = DirectMode::Clustered;
    engine.render_config.options.reflections = engine_render_core::SurfaceMode::Off;
    engine.render_config.options.transmission = engine_render_core::SurfaceMode::Off;
    engine.render_config.enable_shadows = false;
    engine.render_config.options.denoise = engine_render_core::DenoiseMode::Off;
    let mesh = engine
        .assets
        .insert_named("receiver", primitives::unit_cube());
    let material = engine
        .assets
        .insert_named("matte", MaterialAsset::default());
    engine.world.spawn(EntitySpawnDesc {
        mesh: mesh.id,
        material: material.id,
        scale: Vec3::splat(2.),
        tags: T::VISIBLE | T::TRADITIONAL_MESH | T::PERSISTENT,
        ..Default::default()
    })?;
    let mut ids = Vec::new();
    for _ in 0..MAX_LIGHTS {
        ids.push(engine.world.spawn(EntitySpawnDesc {
            world_position: DVec3::Z * 3.,
            tags: T::PERSISTENT | T::LIGHT,
            light: Some(LightComponent::point([1., 0., 0.], 0., 8., 0.1)),
            ..Default::default()
        })?);
    }
    let sample = |engine: &mut EngineRuntime, count: u32| -> Result<[u8; 5]> {
        let mut red = [0; 5];
        for (f, pixel) in red.iter_mut().enumerate() {
            let out = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, "pack")?;
            if f == 4 {
                let gpu = out.metrics.gpu_stream;
                assert_eq!(gpu.lights, [count, count, 0]);
                assert_eq!(gpu.effective_indexed_tris_main, 12);
            }
            *pixel = out.rgba8.unwrap()[4 * (90 * 320 + 160)];
        }
        Ok(red)
    };
    let off = sample(engine, MAX_LIGHTS)?[4];
    let mut sweep = Vec::new();
    let capacity = MAX_LIGHTS as usize;
    for limit in [
        capacity,
        capacity - 1,
        1025,
        1024,
        1023,
        999,
        792,
        672,
        552,
        513,
        512,
        500,
        260,
        256,
        128,
        64,
        33,
        32,
        20,
        3,
        2,
        1,
    ] {
        while ids.len() > limit {
            engine.world.despawn(ids.pop().unwrap());
        }
        let last = *ids.last().unwrap();
        engine
            .world
            .component_mut::<LightComponent>(last)
            .unwrap()
            .intensity = 15.;
        sweep.push((limit, sample(engine, limit as u32)?));
        engine
            .world
            .component_mut::<LightComponent>(last)
            .unwrap()
            .intensity = 0.;
    }
    let solo = sweep.last().unwrap().1[4];
    println!(
        "Packed lamp red channel {off} unlit, {solo} solo, {} samples",
        sweep.len() * 5
    );
    assert!(solo > off.saturating_add(30));
    for (n, values) in sweep {
        assert!(
            values.iter().all(|value| value.abs_diff(solo) <= 2),
            "{n} lights: {values:?}, expected {solo}"
        );
    }
    Ok(())
}

/// One surface fills the viewport. At UHD a single shading model needs
/// 129,600 workgroups and the list must contain every visible pixel.
#[test]
#[ignore = "requires a Vulkan device and 4K render targets"]
fn uhd_one_material_covers_every_visible_pixel_across_dispatch_rows() -> Result<()> {
    let [w, h] = [3840, 2160];
    let (mut engine, cam, validation) = fixture([w, h])?;
    engine.render_config.options.direct = DirectMode::Clustered;
    engine.render_config.options.reflections = engine_render_core::SurfaceMode::Off;
    engine.render_config.options.transmission = engine_render_core::SurfaceMode::Off;
    engine.render_config.enable_shadows = false;
    engine.render_config.options.denoise = engine_render_core::DenoiseMode::Off;
    let mesh = engine.assets.insert_named("wall", primitives::unit_cube());
    let mat = engine.assets.insert_named(
        "panel",
        MaterialAsset {
            emissive: [8., 0., 0.],
            ..Default::default()
        },
    );
    engine.world.spawn(EntitySpawnDesc {
        mesh: mesh.id,
        material: mat.id,
        scale: Vec3::new(20., 20., 0.2),
        tags: T::VISIBLE | T::TRADITIONAL_MESH | T::PERSISTENT,
        ..Default::default()
    })?;
    for _ in 0..4 {
        engine.step_frame(cam.clone(), FrameInput::WARMUP, false, None, "panel")?;
    }
    let out = engine.step_frame(cam, FrameInput::WARMUP, true, None, "panel")?;
    let stats = out.metrics.gpu_stream;
    let visible = out
        .metrics
        .visibility
        .unwrap()
        .iter()
        .filter(|&&v| v != 0)
        .count();
    let red = out
        .rgba8
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > p[2].saturating_add(32))
        .count();
    println!(
        "UHD wall {visible} visible, {red} red, bins {:?}",
        stats.material_bin_pixels
    );
    assert_eq!(visible, (w * h) as usize);
    assert_eq!(stats.material_pixels_binned, w * h);
    assert_eq!(stats.material_bin_pixels.into_iter().max(), Some(w * h));
    assert_eq!(red, visible);
    drop(engine);
    validation.finish()
}
