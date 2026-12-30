//! Synthetic isolated-geometry NDAG checks: wide meshlets, alpha coverage, Morton occlusion, and mixed skin bounds.
use super::super::{FrameInput, Result, probe_actor, standalone_camera};
use super::{SIZE, capture, compare, ndag_render_options, single_level, vis_depth};
use engine_assets::{MaterialAsset, primitives};
use engine_core::{AssetId, EntityId};
use engine_render_core::{CameraSnapshot, GeometryTuning};
use engine_runtime::{AgentPolicy, EngineConfig, EngineRuntime};
use engine_uaf::UafInstance;
use engine_world::{ClusterGeometryComponent, EntitySpawnDesc, GeometryMode, SkinComponent};
use glam::{DVec3, Mat4, Vec3};

const CENTER: DVec3 = DVec3::new(4., 310., 4.);
const DIRECTION: DVec3 = DVec3::new(0., 0.8, 0.6);
const PHASE: &str = "Night";

/// Look into an empty region. Only the test objects can write depth here.
pub(super) fn fixture() -> Result<(EngineRuntime, CameraSnapshot)> {
    let mut engine = EngineRuntime::new(
        EngineConfig {
            width: SIZE[0],
            height: SIZE[1],
            render: ndag_render_options(),
            ..Default::default()
        },
        None,
    )?;
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = true;
    engine.render_config.enable_taa = false;
    engine.render_config.capture_visibility = true;
    let mut view = standalone_camera(
        SIZE,
        CENTER - 12. * DIRECTION,
        CENTER,
        20.65,
        Vec3::new(0.3, -0.8, 0.5),
    );
    view.fov_y_rad = 60_f32.to_radians();
    view.near = 0.065;
    Ok((engine, view))
}

fn spawn_cluster_entity(
    engine: &mut EngineRuntime,
    mesh: AssetId,
    material: AssetId,
    world_position: DVec3,
    scale: Vec3,
    bounds_radius: f32,
    mode: GeometryMode,
) -> Result<EntityId> {
    let id = engine.world.spawn(EntitySpawnDesc {
        mesh,
        material,
        world_position,
        scale,
        bounds_radius,
        ..Default::default()
    })?;
    assert!(engine.world.insert_component(
        id,
        ClusterGeometryComponent {
            mode,
            ..Default::default()
        }
    ));
    Ok(id)
}

pub(super) fn check_wide_meshlet_hw_sw(
    engine: &mut EngineRuntime,
    view: &CameraSnapshot,
) -> Result<Vec<EntityId>> {
    // Unroll the sphere's UV grid into a single, front-facing 8x8 patch.
    // Its projected diameter is about 34 pixels. Every triangle covers a
    // pixel, including the last seven-bit ID and the second vertex batch.
    let mut grid = primitives::uv_sphere(8, 8);
    grid.name = "wide-grid".into();
    let vertical = Vec3::X.cross(DIRECTION.as_vec3());
    for (pos, &[u, v]) in grid.positions.iter_mut().zip(&grid.uvs) {
        *pos = ((u - 0.5) * Vec3::X + (v - 0.5) * vertical).to_array();
    }
    grid.normals.fill((-DIRECTION.as_vec3()).to_array());
    grid.compute_bounds();
    let mesh = engine.assets.insert_named("depth/grid", grid);
    let material = engine
        .assets
        .insert_named("depth/grid-material", MaterialAsset::default());
    let width = 23.5 * 12. * 2. * (0.5 * view.fov_y_rad).tan() / SIZE[1] as f32;
    let id = spawn_cluster_entity(
        engine,
        mesh.id,
        material.id,
        CENTER,
        Vec3::splat(width),
        width,
        GeometryMode::ClusterLod,
    )?;
    let reference = single_level();
    let mut frame = |limit| {
        capture(
            engine,
            view,
            PHASE,
            GeometryTuning {
                software_triangle_px: limit,
                raster_audit: true,
                ..reference
            },
            8,
            FrameInput::WARMUP,
        )
    };
    let (hw, fixed) = frame(0.)?;
    let (sw, compute) = frame(GeometryTuning::MAX_TRIANGLE_PX)?;
    assert_eq!(fixed.raster_work[0], 0);
    assert_eq!(compute.raster_work[0], 128);
    let mut seen = [false; 128];
    for (&a, &b) in hw.iter().zip(sw.iter()) {
        assert_eq!(vis_depth(a) > 0., vis_depth(b) > 0.);
        if vis_depth(a) > 0. {
            assert!((vis_depth(a) - vis_depth(b)).abs() <= vis_depth(a) * 1e-5);
            assert_eq!(a & 127, b & 127);
            seen[(b & 127) as usize] = true;
        }
    }
    assert!(seen.into_iter().all(|hit| hit));
    Ok(vec![id])
}

pub(super) fn check_coverage_and_opaque(
    engine: &mut EngineRuntime,
    view: &CameraSnapshot,
) -> Result<Vec<EntityId>> {
    let assets = engine.assets.clone();
    let settings = GeometryTuning {
        software_triangle_px: 0.,
        raster_audit: true,
        ..single_level()
    };
    let frame = |e: &mut EngineRuntime| capture(e, view, PHASE, settings, 8, FrameInput::WARMUP);
    let mesh = assets.insert_named("depth/mesh", primitives::uv_sphere(32, 24));
    let back = assets.insert_named("depth/opaque", MaterialAsset::default());
    let front = assets.insert_named("depth/coverage", MaterialAsset::default());
    let mut spawned = vec![spawn_cluster_entity(
        engine,
        mesh.id,
        back.id,
        CENTER,
        Vec3::splat(1.6),
        2.,
        GeometryMode::ClusterLod,
    )?];
    let (background, _) = frame(engine)?;
    spawned.push(spawn_cluster_entity(
        engine,
        mesh.id,
        front.id,
        CENTER - 5. * DIRECTION,
        Vec3::splat(1.6),
        2.,
        GeometryMode::ClusterLod,
    )?);
    let (opaque, _) = frame(engine)?;
    let center = (SIZE[0] / 2 + SIZE[0] * (SIZE[1] / 2)) as usize;
    assert!(opaque[center] >> 32 > background[center] >> 32 && background[center] >> 32 > 0);
    for alpha in [0., 1.] {
        assets.insert_with_id(
            front.id,
            MaterialAsset {
                base_color: [1., 1., 1., alpha],
                alpha_cutoff: 0.5,
                ..Default::default()
            },
        );
        let (seen, s) = frame(engine)?;
        let [_, _, _, _, samples, clipped, ..] = s.raster_work;
        assert!(
            samples > 0
                && if alpha == 0. {
                    clipped == samples
                } else {
                    clipped == 0
                }
        );
        compare(&seen, if alpha == 0. { &background } else { &opaque });
    }
    Ok(spawned)
}

pub(super) fn check_morton_cell_occlusion_recovery(
    engine: &mut EngineRuntime,
    view: &CameraSnapshot,
) -> Result<Vec<EntityId>> {
    let reference = single_level();
    let frame = |e: &mut EngineRuntime, setting, count| {
        capture(e, view, PHASE, setting, count, FrameInput::WARMUP)
    };
    let material = engine
        .assets
        .insert_named("occlusion/material", MaterialAsset::default());
    let sphere = engine
        .assets
        .insert_named("occlusion/sphere", primitives::uv_sphere(32, 16));
    let cube = engine
        .assets
        .insert_named("occlusion/wall", primitives::unit_cube());
    let mut spawned = Vec::with_capacity(96);
    for i in 0..96 {
        let offset = DVec3::X * (f64::from(i % 12) - 5.5)
            + DVec3::new(0., 0.6, -0.8) * (f64::from(i / 12) - 3.5);
        let scale = Vec3::splat(0.07);
        spawned.push(spawn_cluster_entity(
            engine,
            sphere.id,
            material.id,
            CENTER + offset * 0.16,
            scale,
            scale.length(),
            GeometryMode::ClusterLod,
        )?);
    }
    let wall_scale = Vec3::splat(4.5);
    let wall = spawn_cluster_entity(
        engine,
        cube.id,
        material.id,
        CENTER - 6. * DIRECTION,
        wall_scale,
        wall_scale.length(),
        GeometryMode::Traditional,
    )?;
    let (hidden, stats) = frame(engine, GeometryTuning::default(), 11)?;
    let stats = stats.traversal;
    println!("Occluded Morton cells {stats:?}");
    assert!(stats.cell_hiz >= 32 && stats.deferred >= 96);
    assert_eq!(stats.recovered, 0);
    engine.world.despawn(wall);
    let (exposed, _) = frame(engine, GeometryTuning::default(), 1)?;
    let (depth, _) = frame(engine, reference, 1)?;
    assert!(
        hidden
            .iter()
            .zip(exposed.iter())
            .any(|(x, y)| x >> 32 != y >> 32)
    );
    assert!(depth.iter().filter(|x| *x >> 32 != 0).count() > 100);
    compare(&depth, &exposed);
    let (_, stats) = frame(engine, reference, 1)?;
    println!("Revealed Morton cells {:?}", stats.traversal);
    assert!(stats.traversal.recovered >= 96);
    Ok(spawned)
}

pub(super) fn check_mixed_weight_skin_bounds(
    engine: &mut EngineRuntime,
    view: &CameraSnapshot,
) -> Result<()> {
    let reference = single_level();
    let frame = |e: &mut EngineRuntime, setting, count| {
        capture(e, view, PHASE, setting, count, FrameInput::WARMUP)
    };
    let pixels = |depth: &[u64]| depth.iter().filter(|x| *x >> 32 != 0).count();
    let (empty, _) = frame(engine, reference, 4)?;
    assert_eq!(pixels(&empty), 0);

    let source = probe_actor(engine)?;
    engine.world.insert_component(
        source,
        AgentPolicy {
            enabled: false,
            ..Default::default()
        },
    );
    let far = Mat4::from_translation(Vec3::X * 64.);
    engine
        .world
        .component_mut::<UafInstance>(source)
        .unwrap()
        .palette = vec![far];
    let mut model = primitives::uv_sphere(32, 16);
    model.joints = vec![[0; 4]; model.positions.len()];
    model.weights = vec![[1., 0., 0., 0.]; model.positions.len()];
    let handle = engine
        .assets
        .insert_named("occlusion/skinned", model.clone());
    let material = engine
        .assets
        .insert_named("occlusion/skin-material", MaterialAsset::default());
    let actor_mesh = engine.world.spawn(EntitySpawnDesc {
        mesh: handle.id,
        material: material.id,
        world_position: CENTER,
        ..Default::default()
    })?;
    engine.world.insert_bundle(
        actor_mesh,
        (
            SkinComponent {
                pose_source: source,
            },
            ClusterGeometryComponent {
                mode: GeometryMode::ClusterLod,
                ..Default::default()
            },
        ),
    );
    let (moved, _) = frame(engine, reference, 6)?;
    assert_eq!(engine.agent(source).unwrap().uaf.palette, [far]);
    assert_eq!(
        pixels(&moved),
        0,
        "fully weighted sphere must move out of view"
    );
    for (vertex, weights) in model.positions.iter().zip(&mut model.weights) {
        if vertex[0] <= 0. {
            *weights = [0.; 4];
        }
    }
    engine.assets.insert_with_id(handle.id, model);
    let (mixed, stats) = frame(engine, GeometryTuning::default(), 6)?;
    let stats = stats.traversal;
    println!(
        "Mixed-weight skin visible: {} pixels, {} complex nodes",
        pixels(&mixed),
        stats.complex
    );
    assert!(stats.complex > 0 && pixels(&mixed) > 100);
    let (unoccluded, _) = frame(engine, reference, 1)?;
    compare(&unoccluded, &mixed);
    Ok(())
}
