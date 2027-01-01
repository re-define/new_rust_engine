//! VSM shadow queue isolation, recovery, and static cache residency invariants.
use super::*;

pub(super) fn check_vsm_retries_on(
    engine: &mut EngineRuntime,
    scene: &StudioScene,
    cel: &CelestialFrame,
    size: [u32; 2],
) -> Result<()> {
    let cam = make_camera(
        scene.camera(),
        scene.sample_camera(0.32),
        size,
        size,
        cel,
        [0.; 2],
    );
    let next = make_camera(
        scene.camera(),
        scene.sample_camera(0.57),
        size,
        size,
        cel,
        [0.; 2],
    );
    let mut step = |limit, away| -> Result<_> {
        let cam = if away { &next } else { &cam };
        engine.render_config.page_budgets.shadow_job_limit = limit;
        Ok(engine
            .step_frame(cam.clone(), FrameInput::WARMUP, true, None, cel.phase)?
            .metrics
            .gpu_stream)
    };
    // Warm up the static depth cache. Measure the split instead of hardcoding
    // asset-dependent cluster counts. Feedback arrives after frame retirement.
    let mut stats = step(u32::MAX, false)?;
    let mut quiet = 0;
    for n in 2..=MAX_WARMUP {
        stats = step(u32::MAX, false)?;
        quiet = if settled(&stats) { quiet + 1 } else { 0 };
        if n >= 33 && quiet >= QUIET {
            break;
        }
    }
    assert!(quiet >= QUIET, "VSM geometry did not converge");
    assert!(!stats.shadow_retried && stats.vsm_cache_hits > 0);
    let capacity = stats.shadow_job_limits;
    // A fully cached stationary view can have no near work. Force a cold
    // redraw of both views before measuring the split, so the other queue
    // actually has a nonempty draw to protect during the isolated retry.
    for _ in 0..8 {
        stats = step(1, true)?;
    }
    let [nb, fb, nt, ft] = stats.shadow_jobs;
    assert!(nt > 0 && ft > 0 && stats.shadow_retried);
    let limit = nb.max(nt).midpoint(fb.max(ft));
    // The two queues have different physical capacities. A requested cap
    // above the brick budget is still meaningful for the triangle queue.
    let limits = capacity.map(|physical| limit.min(physical));
    let fits = |bricks, tris| bricks <= limits[0] && tris <= limits[1];
    let mut isolated = false;
    for _ in 0..12 {
        let s = step(limit, true)?;
        // Reject feedback belonging to the previous forced-overload frames.
        if s.shadow_job_limits != limits || !s.shadow_retried {
            continue;
        }
        let [nb, fb, nt, ft] = s.shadow_jobs;
        if fits(nb, nt) && !fits(fb, ft) && nt > 0 {
            assert_eq!(s.shadow_near_clusters, nt);
            assert_eq!(s.shadow_jobs_dropped[2], 0);
            isolated = true;
        }
        if fits(fb, ft) && !fits(nb, nt) && ft > 0 {
            assert_eq!(s.shadow_far_clusters, ft);
            assert_eq!(s.shadow_jobs_dropped[3], 0);
            isolated = true;
        }
    }
    assert!(
        isolated,
        "no isolated retry at limit {limit}, baseline {:?}",
        stats.shadow_jobs
    );
    for _ in 0..8 {
        stats = step(1, false)?;
    }
    assert_eq!(stats.shadow_job_limits, [1; 2]);
    assert!(stats.shadow_jobs_dropped[2] > 0 && stats.shadow_jobs_dropped[3] > 0);
    assert_eq!(
        (stats.shadow_near_clusters, stats.shadow_far_clusters),
        (0, 0)
    );
    // A static receiver can have a zero-length near queue once the
    // missing pages have been redrawn. Check the redraw and reuse separately.
    let mut rebuilt = false;
    for _ in 0..12 {
        stats = step(u32::MAX, false)?;
        if !stats.shadow_retried && stats.shadow_near_clusters > 0 && stats.shadow_far_clusters > 0
        {
            assert_eq!(stats.shadow_jobs[2], stats.shadow_near_clusters);
            assert_eq!(stats.shadow_jobs[3], stats.shadow_far_clusters);
            rebuilt = true;
        }
    }
    assert!(
        rebuilt,
        "no complete redraw after restoring shadow capacity"
    );
    assert!(!stats.shadow_retried);
    assert_eq!(stats.shadow_jobs_dropped, [0; 4]);
    assert!(stats.vsm_cache_hits > 0 && stats.shadow_far_clusters > 0);
    // Change the actual allocation, not only the dispatch limit. Feedback
    // must reach both capacities after the in-flight frames retire.
    let original = engine.render_config.page_budgets.hardware_brick_jobs;
    assert_eq!(capacity[0], original);
    for jobs in [1 << 21, original] {
        engine.render_config.page_budgets.hardware_brick_jobs = jobs;
        for _ in 0..8 {
            stats = engine
                .step_frame(cam.clone(), FrameInput::WARMUP, true, None, cel.phase)?
                .metrics
                .gpu_stream;
        }
        assert_eq!(stats.shadow_job_limits, [jobs, capacity[1]]);
        assert_eq!(stats.shadow_jobs_dropped, [0; 4]);
        assert!(!stats.shadow_retried);
    }
    Ok(())
}

#[test]
#[ignore = "requires a Vulkan device"]
fn vsm_cache_tracks_the_caster_across_dense_slot_reuse_and_mesh_reload() -> Result<()> {
    use engine_assets::primitives;
    use engine_render_core::{IndirectMode, ParticleMode, PcgMode, RenderOptions, ShadowMode};
    use engine_runtime::EngineConfig;
    use engine_world::{
        ClusterGeometryComponent, EntitySpawnDesc, GeometryMode, LightComponent, ShadowComponent,
    };
    use glam::{DVec3, Quat, Vec3};

    let validation = engine_runtime::ResourceValidation::capture();
    let mut engine = EngineRuntime::new(
        EngineConfig {
            validation: validation.clone(),
            width: 320,
            height: 180,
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
    let cam = standalone_camera(
        [320, 180],
        DVec3::new(5., 4., 12.),
        DVec3::new(5., 1., 5.),
        12.,
        Vec3::new(0.3, 0.8, 0.5),
    );
    let sun = cam.sun_toward_sky;
    let mut light = LightComponent::directional([1.; 3], 5., 0.25, 0.);
    light.casts_shadows = true;
    engine.world.spawn(EntitySpawnDesc {
        light: Some(light),
        rotation: Quat::from_rotation_arc(Vec3::NEG_Z, -sun),
        ..Default::default()
    })?;
    let cube = engine
        .assets
        .insert_named("occluder", primitives::unit_cube());
    let receiver = engine
        .assets
        .insert_named("receiver", primitives::unit_cube());
    // The first row contributes no pixels and casts no shadow. Retiring it
    // will move the last (visible) caster from slot two to slot zero.
    let spare = engine.world.spawn(EntitySpawnDesc {
        world_position: DVec3::new(24., 1., 5.),
        mesh: receiver.id,
        ..Default::default()
    })?;
    engine.world.spawn(EntitySpawnDesc {
        world_position: DVec3::new(5., 0., 5.),
        mesh: receiver.id,
        scale: Vec3::new(15., 0.1, 15.),
        ..Default::default()
    })?;
    let caster = engine.world.spawn(EntitySpawnDesc {
        world_position: DVec3::new(5., 1., 5.),
        mesh: cube.id,
        scale: Vec3::splat(2.),
        ..Default::default()
    })?;
    engine.world.insert_bundle(
        caster,
        (
            ShadowComponent { cast: true },
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                ..Default::default()
            },
        ),
    );
    let step = |engine: &mut EngineRuntime| -> Result<_> {
        Ok(engine
            .step_frame(cam.clone(), FrameInput::WARMUP, true, None, "Noon")?
            .metrics
            .gpu_stream)
    };
    for _ in 0..16 {
        step(&mut engine)?;
    }
    let before = step(&mut engine)?;
    assert_eq!(before.gpu_scene_instances, 3);
    assert!(before.vsm_cache_hits > 0);
    assert_eq!(before.vsm_dirty_updates, 0);
    engine.world.despawn(spare);
    for _ in 0..8 {
        let s = step(&mut engine)?;
        assert_eq!(s.gpu_scene_instances, 2);
        assert_eq!(
            s.vsm_dirty_updates, 0,
            "moving a GPU slot changed static caster membership"
        );
    }
    // A shape replacement reuses the asset ID, table position, and entity.
    // Feedback lags the recording by the number of frames in flight.
    engine
        .assets
        .insert_with_id(cube.id, primitives::uv_sphere(16, 8));
    let mut updates = 0;
    for _ in 0..8 {
        updates += step(&mut engine)?.vsm_dirty_updates;
    }
    assert!(
        updates > 0,
        "replacing a caster left the old shadow in the cache"
    );
    assert_eq!(step(&mut engine)?.vsm_dirty_updates, 0);
    println!(
        "VSM warm hits {} | compacted 3 to 2 slots, no dirty pages | replacement updated {updates}",
        before.vsm_cache_hits
    );
    engine.flush_gpu()?;
    drop(engine);
    validation.finish()
}
