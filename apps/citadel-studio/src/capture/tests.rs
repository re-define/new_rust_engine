use super::*;

mod blocks;
mod continuity;
mod dispatch;
mod ndag;
mod optics;

/// Keep simulation and skinning probes independent of the active art package.
fn probe_actor(engine: &mut engine_runtime::EngineRuntime) -> Result<engine_core::EntityId> {
    use engine_runtime::runtime::{AgentBehavior, AgentMotion, AgentUpdate};
    struct Rest;
    impl AgentBehavior for Rest {
        fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
            Default::default()
        }
    }
    let p = glam::DVec3::ZERO;
    let q = glam::Quat::IDENTITY;
    let entity = engine.world.spawn(engine_world::EntitySpawnDesc {
        tags: engine_core::EntityTags::PERSISTENT | engine_core::EntityTags::MOVABLE,
        ..Default::default()
    })?;
    assert!(engine.add_agent(engine_runtime::NpcAgent {
        entity,
        mover: engine_mover::MoverComponent::new(entity, p, q),
        uaf: engine_uaf::UafInstance::new(entity, 1, 0., false),
        mesh_root_rot: q,
        behavior: Box::new(Rest),
        warp_targets: vec![]
    }));
    Ok(entity)
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn memory_telemetry_tracks_frames_and_readback_without_affecting_residency() -> Result<()> {
    use engine_render_core::{RenderOptions, ShadowMode};
    use engine_runtime::{MemoryClass, MemoryPressure};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/afterlight"))?;
    let run = packages::StudioRun {
        hour: None,
        trace: Default::default(),
        validation: Default::default(),
        size: [641, 359],
        npcs: 0,
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
    engine.synchronous_streaming = true;
    let cel = clock.publish_daylight(
        &mut engine.world,
        engine.hour_override,
        false,
        FrameInput::WARMUP,
    );
    let cam = make_camera(
        scene.camera(),
        scene.sample_camera(0.),
        run.size,
        run.size,
        &cel,
        [0.; 2],
    );
    let first = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, cel.phase)?;
    let base = first.metrics.gpu_memory;
    assert_eq!(base.frame_id, first.time.frame_id);
    assert_eq!(first.metrics.frame_id, base.frame_id);
    assert_eq!(first.metrics.rhi.frame_index, base.frame_id);
    assert_eq!(first.metrics.gpu_stream.feedback_frame_id, None);
    assert_eq!(base.heaps_frame_id, base.frame_id);
    assert!(base.heaps.heap_bytes > 0);
    let readback = base.allocations.usage(MemoryClass::Readback);
    let pool = base.allocations.usage(MemoryClass::GeometryPool);
    assert!(pool.bytes > 0 && readback.bytes > 0);
    assert!(base.allocations.usage(MemoryClass::Transient).bytes > 0);
    assert!(first.metrics.rdg.transient_heap_saved_bytes > 0);

    // A deliberately tiny target must only change the diagnostic state.
    engine.render_config.gpu_memory_budget_bytes = 1;
    engine.render_config.capture_visibility = true;
    let capture = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, cel.phase)?;
    let tagged = capture.metrics.gpu_memory;
    let extra = tagged.allocations.usage(MemoryClass::Readback);
    assert_eq!(tagged.pressure, MemoryPressure::Critical);
    assert_eq!(capture.metrics.gpu_stream.feedback_frame_id, None);
    assert_eq!(tagged.heaps_frame_id, base.heaps_frame_id);
    assert_eq!(tagged.allocations.usage(MemoryClass::GeometryPool), pool);
    assert_eq!(extra.allocations, readback.allocations + 1);
    assert!(extra.bytes >= readback.bytes + 641 * 359 * 8);
    assert_eq!(
        capture.metrics.visibility.as_ref().unwrap().len(),
        641 * 359
    );
    engine.render_config.capture_visibility = false;
    engine.render_config.gpu_memory_budget_bytes = 0;
    let (mut ui, mut bridge) = engine_runtime::telemetry::create_ui_bridge();
    let mut previous = None;
    let mut shared = false;
    use engine_runtime::UiCommand;
    let coord = [-2, 5];
    for i in 0..29 {
        match i {
            0 => ui.cmd_tx.send(UiCommand::inspect_persistent_layer())?,
            1 => ui.cmd_tx.send(UiCommand::inspect_chunk(Some(coord)))?,
            2 => ui.cmd_tx.send(UiCommand::inspect_chunk(None))?,
            _ => {}
        }
        assert!(engine.drain_ui_commands(&mut bridge));
        let held_frame = ui.telemetry_rx.current().time.frame_id;
        let out = engine.step_frame(
            cam.clone(),
            FrameInput::WARMUP,
            false,
            Some(&mut bridge),
            cel.phase,
        )?;
        assert_eq!(out.metrics.gpu_memory.frame_id + 1, out.time.frame_id);
        assert_eq!(ui.telemetry_rx.current().time.frame_id, held_frame);
        let view = ui.telemetry_rx.latest();
        assert_eq!(view.time.frame_id, out.time.frame_id);
        assert_eq!(view.gpu_memory.frame_id, out.metrics.gpu_memory.frame_id);
        match (i, &view.inspected_chunk) {
            (0, Some(item)) => assert!(item.is_persistent),
            (1, Some(item)) => assert!(!item.is_persistent && item.coord == coord),
            (2.., None) => {}
            _ => panic!("inspector disagrees with the requested layer at step {i}"),
        }
        assert!(!view.chunks.is_empty());
        assert!(
            view.chunks
                .is_sorted_by_key(|chunk| (chunk.coord[1], chunk.coord[0]))
        );
        if let Some(old) = previous.replace(view.chunks.clone()) {
            shared |= std::sync::Arc::ptr_eq(&old, &view.chunks);
        }
    }
    assert!(shared, "a stationary inspector should reuse its chunk grid");
    engine.flush_gpu()?;
    let latest = engine.render_thread.latest_metrics().gpu_memory;
    assert_eq!(latest.frame_id, engine.frame_time().frame_id);
    assert_eq!(
        engine
            .render_thread
            .latest_metrics()
            .gpu_stream
            .feedback_frame_id,
        Some(latest.frame_id - 2)
    );
    assert_eq!(latest.heaps_frame_id, base.frame_id + 30);
    assert_eq!(latest.local_budget_bytes, 0);
    assert!(latest.staging_used_bytes <= latest.staging_capacity_bytes);
    let current = latest.allocations.usage(MemoryClass::Readback);
    assert_eq!(current.bytes, readback.bytes);
    assert!(current.peak_bytes >= extra.bytes);
    assert_eq!(latest.allocations.usage(MemoryClass::GeometryPool), pool);
    let inventory = engine.render_thread.allocation_report()?;
    assert_eq!(inventory.stats.allocation_failures, 0);
    assert_eq!(inventory.stats.release_failures, 0);
    assert_eq!(
        inventory.stats.usage(MemoryClass::Readback).bytes,
        readback.bytes
    );
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and the afterlight scene assets"]
fn gi_history_reduces_stationary_noise_without_taa() -> Result<()> {
    use engine_render_core::{DenoiseMode, DirectMode, ParticleMode, RenderOptions, SurfaceMode};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/afterlight"))?;
    let run = packages::StudioRun {
        hour: None,
        trace: Default::default(),
        validation: Default::default(),
        size: [642, 362], // include partially covered probe tiles
        npcs: 0,
        render: RenderOptions {
            particles: ParticleMode::Off,
            direct: DirectMode::Clustered,
            reflections: SurfaceMode::Off,
            denoise: DenoiseMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
    engine.synchronous_streaming = true;
    engine.render_config.enable_taa = false;
    let cel = clock.publish_daylight(
        &mut engine.world,
        engine.hour_override,
        false,
        FrameInput::WARMUP,
    );
    let cam = make_camera(
        scene.camera(),
        scene.sample_camera(0.),
        run.size,
        run.size,
        &cel,
        [0.; 2],
    );

    // No TAA, glossy filter or stochastic direct lighting. Keep GI enabled
    // and compare repeated cuts to a continuous camera on the same renderer.
    let mut measure = |cut: bool| -> Result<f64> {
        let mut history = [0u64; 2];
        let mut previous = Vec::<u8>::new();
        let mut delta = 0u64;
        for frame in 0..32 {
            let out = engine.step_frame(
                cam.clone(),
                if cut || frame == 0 {
                    FrameInput::WARMUP.with_camera_cut()
                } else {
                    FrameInput::WARMUP
                },
                frame >= 16,
                None,
                cel.phase,
            )?;
            if let Some(pixels) = out.rgba8 {
                let [fresh, reused, ..] = out.metrics.gpu_stream.gather_history;
                history[0] += u64::from(fresh);
                history[1] += u64::from(reused);
                delta += pixels
                    .chunks_exact(4)
                    .zip(previous.chunks_exact(4))
                    .map(|(a, b)| (0..3).map(|c| u64::from(a[c].abs_diff(b[c]))).sum::<u64>())
                    .sum::<u64>();
                previous = pixels;
            }
        }
        let [fresh, reused] = history;
        assert!(fresh > 0);
        if cut {
            assert_eq!(reused, 0);
        } else {
            assert!(reused * 2 > fresh);
        }
        assert_eq!(previous.len(), (run.size[0] * run.size[1] * 4) as usize);
        Ok(delta as f64 / (15. * 3. * f64::from(run.size[0] * run.size[1])))
    };
    let reset = measure(true)?;
    let continuous = measure(false)?;
    let repeat = measure(true)?;
    let restored = measure(false)?;
    println!(
        "Mean absolute RGB delta (8-bit) cuts {reset:.4}/{repeat:.4}, continuous {continuous:.4}/{restored:.4}"
    );
    assert!(continuous.max(restored) < reset.min(repeat));
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn vsm_retries_only_the_overloaded_view_and_recovers() -> Result<()> {
    use engine_render_core::{RenderOptions, ShadowMode};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/afterlight"))?;
    let run = packages::StudioRun {
        hour: None,
        trace: Default::default(),
        validation: Default::default(),
        size: [641, 359],
        npcs: 0,
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
    engine.synchronous_streaming = true;
    let cel = clock.publish_daylight(
        &mut engine.world,
        engine.hour_override,
        false,
        FrameInput::WARMUP,
    );
    let cam = make_camera(
        scene.camera(),
        scene.sample_camera(0.32),
        run.size,
        run.size,
        &cel,
        [0.; 2],
    );
    let next = make_camera(
        scene.camera(),
        scene.sample_camera(0.57),
        run.size,
        run.size,
        &cel,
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
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn render_ecs_swaps_shared_surfaces_and_cluster_policy_in_flight() -> Result<()> {
    use engine_assets::{
        MaterialAsset, MaterialParameters, TextureAsset, TextureBinding, TextureSet, primitives,
    };
    use engine_runtime::EngineRuntime;
    use engine_world::{
        ClusterGeometryComponent, EntitySpawnDesc, GeometryMode, MaterialInstanceComponent,
        TextureOverrideComponent,
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/afterlight"))?;
    let run = packages::StudioRun {
        hour: None,
        trace: Default::default(),
        validation: engine_runtime::ResourceValidation::capture(),
        size: [480, 270],
        npcs: 0,
        render: Default::default(),
        ..Default::default()
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
    engine.synchronous_streaming = true;
    engine.render_config.enable_taa = false;
    let cel = clock.publish_daylight(
        &mut engine.world,
        engine.hour_override,
        false,
        FrameInput::WARMUP,
    );
    let cam = make_camera(
        scene.camera(),
        scene.sample_camera(0.),
        run.size,
        run.size,
        &cel,
        [0.; 2],
    );
    let capture = |e: &mut EngineRuntime| -> Result<_> {
        for _ in 0..4 {
            e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, cel.phase)?;
        }
        let out = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, cel.phase)?;
        let rgba = out.rgba8.unwrap();
        let center = (run.size[0] * (run.size[1] / 2) + run.size[0] / 2) as usize * 4;
        Ok((
            out.metrics.gpu_stream,
            [rgba[center], rgba[center + 1], rgba[center + 2]],
        ))
    };
    capture(&mut engine)?;
    engine.render_config.page_budgets.geometry_idle_frames = 3;
    let (before, _) = capture(&mut engine)?;
    let assets = engine.assets.clone();
    let mesh = assets.insert_named("swap_test/sphere", primitives::uv_sphere(32, 16));
    let base = assets.insert_named(
        "swap_test/base",
        MaterialAsset {
            base_color: [0.02, 0.02, 0.02, 1.],
            ..Default::default()
        },
    );
    let params = |color| MaterialParameters {
        emissive: Some(color),
        ..Default::default()
    };
    let param = assets.insert_named("swap_test/glow", params([8., 0., 0.]));
    let image = |value, size| TextureAsset {
        name: "swap".into(),
        width: size,
        height: size,
        srgb: true,
        rgba8: [value, value, value, 255].repeat((size * size) as usize),
    };
    let tex = assets.insert_named("swap_test/texture", image(255, 4));
    let set = assets.insert_named(
        "swap_test/set",
        TextureSet {
            albedo: TextureBinding::Bind(tex),
            ..Default::default()
        },
    );
    let id = engine.world.spawn(EntitySpawnDesc {
        world_position: cam.world_pos + (cam.target - cam.world_pos).normalize() * 3.,
        mesh: mesh.id,
        material: base.id,
        ..Default::default()
    })?;
    engine.world.insert_bundle(
        id,
        (
            engine_world::ShadowComponent { cast: true },
            MaterialInstanceComponent(param.id),
            TextureOverrideComponent(set.id),
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                ..Default::default()
            },
        ),
    );
    let (red, first) = capture(&mut engine)?;
    assert_eq!(red.pooled_materials, before.pooled_materials + 1);
    assert_eq!(
        red.virtual_textures_registered,
        before.virtual_textures_registered + 1
    );
    assets.insert_with_id(param.id, params([0., 0., 8.]));
    assets.insert_with_id(tex.id, image(180, 256));
    engine
        .world
        .component_mut::<ClusterGeometryComponent>(id)
        .unwrap()
        .mode = GeometryMode::ClusterLod;
    let (blue, second) = capture(&mut engine)?;
    println!(
        "Shared material center {first:?} -> {second:?} | bindings {} -> {} | DAG {} -> {}",
        red.pooled_materials,
        blue.pooled_materials,
        red.dag_instances_active,
        blue.dag_instances_active
    );
    assert!(first[0] > first[2] && second[2] > second[0]);
    assert_eq!(blue.pooled_materials, red.pooled_materials);
    assert_eq!(
        blue.virtual_textures_registered,
        red.virtual_textures_registered
    );
    if blue.mesh_shader_active {
        assert_eq!(blue.dag_instances_active, red.dag_instances_active + 1);
    }
    assets.insert_with_id(mesh.id, primitives::unit_cube());
    let (cube, _) = capture(&mut engine)?;
    assert_eq!(cube.dag_instances_active, red.dag_instances_active);
    assert_eq!(cube.pooled_meshes, before.pooled_meshes + 1);
    for i in 0..24 {
        let variant = assets.insert_named(&format!("swap_test/{i}"), params([0., 6., 0.]));
        engine
            .world
            .insert_component(id, MaterialInstanceComponent(variant.id));
        assets.insert_with_id(tex.id, image(i + 10, 4));
        engine.step_frame(cam.clone(), FrameInput::WARMUP, false, None, cel.phase)?;
    }
    let (green, third) = capture(&mut engine)?;
    assert_eq!(green.pooled_materials, red.pooled_materials);
    assert_eq!(
        green.virtual_textures_registered,
        red.virtual_textures_registered
    );
    assert!(third[1] > third[0] && third[1] > third[2]);
    engine.world.despawn(id);
    let (after, _) = capture(&mut engine)?;
    assert_eq!(before.pooled_materials, after.pooled_materials);
    assert_eq!(before.pooled_meshes, after.pooled_meshes);
    assert_eq!(
        before.geom_root_pages_resident,
        after.geom_root_pages_resident
    );
    assert_eq!(
        before.virtual_textures_registered,
        after.virtual_textures_registered
    );
    engine.flush_gpu()?;
    drop(engine);
    assert!(run.validation.stats().checked_references > 0);
    run.validation.finish()
}

#[test]
#[ignore = "requires a Vulkan device"]
fn vsm_cache_tracks_the_caster_across_dense_slot_reuse_and_mesh_reload() -> Result<()> {
    use engine_assets::primitives;
    use engine_render_core::{
        CameraSnapshot, IndirectMode, ParticleMode, PcgMode, RenderOptions, ShadowMode,
    };
    use engine_runtime::{EngineConfig, EngineRuntime};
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
    let sun = Vec3::new(0.3, 0.8, 0.5).normalize();
    let cam = CameraSnapshot {
        world_pos: DVec3::new(5., 4., 12.),
        target: DVec3::new(5., 1., 5.),
        fov_y_rad: 1.,
        near: 0.1,
        aspect: 320. / 180.,
        width: 320,
        height: 180,
        hour_of_day: 12.,
        sun_toward_sky: sun,
        moon_toward_sky: -sun,
        wind_strength: 0.,
        exposure_ev: 0.,
        jitter_ndc: [0.; 2],
    };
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

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_climb_streams_tree_blocks_without_growing_the_simulation() -> Result<()> {
    use engine_render_core::static_scene::StaticScene;
    use engine_render_core::{RenderOptions, ShadowMode};
    use std::collections::BTreeSet;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let package = packages::catalog()?.open(root.join("scenes/afterlight"))?;
    let run = packages::StudioRun {
        hour: None,
        trace: Default::default(),
        validation: Default::default(),
        size: [640, 360],
        npcs: package.default_npcs(),
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = packages::load_offscreen(&package, &root.join("assets"), &run)?;
    let train = engine
        .world
        .query::<engine_world::LightComponent>()
        .find(|(_, l)| matches!(l.kind, engine_world::LightKind::Spot { .. }))
        .expect("headlight")
        .0;
    let (base, focus) = package.sample_camera(0.);
    let cel = clock.publish_daylight(&mut engine.world, None, false, FrameInput::WARMUP);
    let low =
        crate::camera::prime_view(&mut engine.world, package.camera(), (base, focus), run.size)?;
    let cfg = engine.world.config();
    let mut layers = Vec::new();
    let mut counts = Vec::new();
    let mut saw_mixed = false;
    let mut saw_hlod = false;
    let mut warm = false;
    let mut reused = 0;
    let mut start = None;
    let mut end = None;
    let mut dormant = Vec::new();
    let rise = glam::DVec3::Y * 152.;
    // Isolate elevation from pitch. Only the near-vertical view should
    // widen the detail sector. Simulation coverage stays constant for both.
    for (leg, view) in [
        (base, focus),
        (base + rise, focus + rise),
        (base + rise, focus),
        (base, focus),
    ]
    .into_iter()
    .enumerate()
    {
        let cam = make_camera(package.camera(), view, run.size, run.size, &cel, [0.; 2]);
        for _ in 0..48 {
            let out =
                engine.step_frame(cam.clone(), FrameInput::BENCHMARK, false, None, cel.phase)?;
            let stats = engine.world.last_streaming_stats;
            assert!(stats.committed_entities as usize <= cfg.max_spawns_per_frame);
            assert_eq!(stats.active_chunks, low.active_chunks);
            if leg <= 1 {
                assert_eq!(stats.dormant_chunks, low.dormant_chunks);
            }
            let b = out.metrics.gpu_stream.static_blocks;
            saw_mixed |= b.indexed_rows > 0 && b.rows > b.indexed_rows;
            saw_hlod |= b.aggregated_pages > 0;
            warm |= b.warmed_pages > 0;
            reused = reused.max(b.reused_rows);
            assert!(b.reused_rows + b.patched_rows <= b.rows);
            assert_eq!(
                (
                    stats.physics_chunks,
                    stats.animation_chunks,
                    stats.mover_chunks,
                    stats.ai_chunks
                ),
                (
                    low.physics_chunks,
                    low.animation_chunks,
                    low.mover_chunks,
                    low.ai_chunks
                )
            );
            assert_eq!(out.metrics.gpu_stream.shadow_jobs_dropped, [0; 4]);
            let pos = engine.world.world_position(train).unwrap();
            start.get_or_insert(pos);
            end = Some(pos);
        }
        let stats = engine.world.last_streaming_stats;
        assert_eq!(stats.deferred_transitions, 0);
        assert_eq!(engine.agent_ids().len(), run.npcs);
        let scene = engine.world.resource::<StaticScene>().unwrap();
        let selection = engine.world.representation_selection().unwrap();
        let mut original = BTreeSet::new();
        let mut trees = BTreeSet::new();
        let mut rows = 0;
        for &id in &selection.visible {
            let page = scene.page(id);
            if page.wind && page.horizon {
                assert!(!page.is_aggregate());
                assert!(trees.insert(id));
                rows += page.rows.len();
            }
            if page.is_aggregate() {
                for &leaf in &page.sources {
                    assert!(original.insert(leaf), "overlap on leaf {leaf}");
                }
            } else {
                assert!(original.insert(id), "duplicate original {id}");
            }
        }
        assert!(
            selection
                .prewarm
                .iter()
                .all(|id| !selection.visible.contains(id))
        );
        dormant.push(stats.dormant_chunks);
        counts.push((trees.len(), rows));
        layers.push(trees);
    }
    assert!(saw_mixed && saw_hlod && warm && reused > 0);
    assert!(
        counts[0].1 > 0 && counts[1].1 > counts[0].1 && counts[3].1 < counts[1].1,
        "{counts:?}"
    );
    assert_eq!(layers[1], layers[2], "maximum horizon already reached");
    assert!(layers[0].is_subset(&layers[3]) && layers[3].is_subset(&layers[1]));
    assert!(
        dormant[2] > dormant[1] && dormant[3] < dormant[2],
        "{dormant:?}"
    );
    assert!(start.unwrap().distance(end.unwrap()) > 2.);
    println!(
        "Afterlight tree (blocks,rows) {counts:?} active={} dormant={dormant:?} agents={} peak reused={reused}",
        low.active_chunks, run.npcs
    );
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_dense_district_exceeds_legacy_visibility_slots() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let package = packages::catalog()?.open(root.join("scenes/afterlight"))?;
    let run = packages::StudioRun {
        hour: None,
        trace: Default::default(),
        validation: Default::default(),
        size: [960, 540],
        npcs: 0,
        render: Default::default(),
        ..Default::default()
    };
    let (mut engine, mut clock) = packages::load_offscreen(&package, &root.join("assets"), &run)?;
    let cel = clock.publish_daylight(&mut engine.world, None, false, FrameInput::WARMUP);
    let mut peak = 0;
    // Stream the skyline. The conventional route includes windows, rails and signs.
    for i in 0..72 {
        let cam = make_camera(
            package.camera(),
            (glam::DVec3::new(0., 198., 190.), glam::DVec3::ZERO),
            run.size,
            run.size,
            &cel,
            [0.; 2],
        );
        let out = engine.step_frame(cam, FrameInput::BENCHMARK, i == 71, None, cel.phase)?;
        let gs = out.metrics.gpu_stream;
        peak = peak.max(gs.gpu_scene_instances - gs.dag_instances_active);
        if i == 71 {
            assert_eq!(
                out.rgba8.unwrap().len(),
                (run.size[0] * run.size[1] * 4) as usize
            );
        }
    }
    assert!(peak > 8192, "only {peak} traditional instances");
    println!("Afterlight peak traditional instances {peak}");
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_shared_clock_covers_pause_offline_and_single_step() -> Result<()> {
    use engine_world::Phase;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/afterlight"))?;
    let run = packages::StudioRun {
        hour: None,
        trace: Default::default(),
        validation: Default::default(),
        size: [320, 180],
        npcs: 0,
        render: Default::default(),
        ..Default::default()
    };
    let (mut engine, mut sky) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
    engine.synchronous_streaming = true;
    let actor = probe_actor(&mut engine)?;
    let eye = scene.sample_camera(0.);
    engine.world.update_streaming(eye.0)?;
    engine.world.insert_resource(Vec::<u64>::new());
    let probe = engine.systems.add_resource_mut::<Vec<u64>>(|ids, ctx, _| {
        assert_eq!(ctx.dt(), 1. / 60.);
        let id = ctx.step_id.unwrap();
        assert!(ctx.time.steps.ids().contains(&id));
        ids.push(id);
    });
    engine.systems.set_phase(probe, Phase::FixedSimulation);
    let mut expected = 0;
    let mut previous = None;
    let inputs = [
        (FrameInput::WARMUP, 0),
        (FrameInput::BENCHMARK, 1),
        (FrameInput::offline(120)?, 0),
        (FrameInput::interactive(0.1, 1.), 3),
        (FrameInput::offline(10)?, 6),
        (FrameInput::interactive(1., 0.), 0),
        (FrameInput::SINGLE_STEP, 1),
        (FrameInput::interactive(1., 0.), 0),
        (FrameInput::offline(120)?.with_camera_cut(), 1),
        (FrameInput::offline(24)?, 2),
        (FrameInput::offline(24)?, 3),
        (FrameInput::WARMUP, 0),
    ];
    for (index, (input, steps)) in inputs.into_iter().enumerate() {
        let before = engine.agent(actor).unwrap().mover.state.position;
        let old_hour = sky.hour;
        let cel = sky.publish_daylight(&mut engine.world, None, true, input);
        let camera = make_camera(scene.camera(), eye, run.size, run.size, &cel, [0.; 2]);
        let out = engine.step_frame(camera, input, false, None, cel.phase)?;
        let time = out.time;
        expected += steps;
        assert_eq!(time.frame_id, index as u64 + 1);
        assert_eq!(time.steps.count, u32::try_from(steps)?);
        assert_eq!(time.steps.last_step, expected);
        if expected > 0 {
            assert_eq!(
                engine.agent(actor).unwrap().mover.last_step_id(),
                Some(expected)
            );
        }
        assert_eq!(time.resets_history(), index == 0 || index == 8);
        assert_eq!(
            engine.world.resource::<Vec<u64>>().unwrap().as_slice(),
            (1..=expected).collect::<Vec<_>>()
        );
        let stamp = out.simulation_stamp.map(|s| (s.submission_frame, s.steps));
        assert_eq!(
            out.query_stamp.map(|s| (s.frame_id, s.steps)),
            Some((time.frame_id, time.steps))
        );
        let current = Some((time.frame_id, time.steps));
        let single = input.mode() == engine_runtime::TimeMode::SingleStep;
        assert_eq!(stamp, if single { current } else { previous });
        previous = current;
        if input.dt() == 0. {
            assert_eq!(old_hour, sky.hour);
            assert_eq!(before, engine.agent(actor).unwrap().mover.state.position);
            if index > 0 {
                assert_eq!(engine.evaluated_poses, 0);
            }
        }
    }
    engine.flush_gpu()?;
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_cooked_cells_retire_and_recreate_the_same_street_lights() -> Result<()> {
    use engine_render_core::layout::MAX_LIGHTS;
    use engine_world::{LightComponent, LightKind};
    use glam::DVec3;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let assets = root.join("assets");
    let registry = packages::catalog()?;
    let source = registry.open(root.join("scenes/afterlight"))?;
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path().join("cooked");
    let run = packages::StudioRun {
        hour: None,
        trace: Default::default(),
        validation: Default::default(),
        size: [480, 270],
        npcs: 0,
        render: Default::default(),
        ..Default::default()
    };
    {
        let (engine, _) = packages::load_offscreen(&source, &assets, &run)?;
        let info = *engine
            .world
            .resource::<scene_afterlight::Inventory>()
            .unwrap();
        assert!(info.cells > 2000 && info.unique_triangles > 1_000_000);
        assert!(info.instanced_triangles > 500_000_000 && info.lamps > 10000);
        let cells = source.cook_cells(&engine, &folder, 0)?;
        // Geometry-only tiles are packed in static.rpack and need no ECS file.
        assert_eq!(cells, engine.world.blueprints().len());
        assert!(cells > 2000 && cells <= info.cells);
    }
    let scene = registry.open(&folder)?;
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &assets, &run)?;
    assert!(!engine.synchronous_streaming);
    assert!(
        engine
            .world
            .resource::<scene_afterlight::Inventory>()
            .is_none()
    );
    let cel = clock.publish_daylight(&mut engine.world, None, false, FrameInput::WARMUP);
    let (eye, focus) = scene.sample_camera(0.);
    let mut retired = Vec::new();
    let mut original = Vec::new();
    let mut totals = [0, 0];
    for (segment, offset) in [DVec3::ZERO, DVec3::X * 864., DVec3::ZERO]
        .into_iter()
        .enumerate()
    {
        let camera = make_camera(
            scene.camera(),
            (eye + offset, focus + offset),
            run.size,
            run.size,
            &cel,
            [0.; 2],
        );
        let mut stable = 0;
        for frame in 0..120 {
            let input = if frame == 0 {
                FrameInput::BENCHMARK.with_camera_cut()
            } else {
                FrameInput::BENCHMARK
            };
            let out = engine.step_frame(camera.clone(), input, false, None, cel.phase)?;
            let stats = engine.world.last_streaming_stats;
            totals[0] += stats.chunks_loaded_this_frame;
            totals[1] += stats.chunks_unloaded_this_frame;
            let gpu = out.metrics.gpu_stream;
            assert!(gpu.lights[1] <= MAX_LIGHTS && gpu.lights[0] >= gpu.lights[1] + gpu.lights[2]);
            if stats.pending_reads
                + stats.pending_builds
                + stats.deferred_transitions
                + stats.staged_entities
                == 0
            {
                stable += 1;
            } else {
                stable = 0;
            }
            if stable >= 10 && frame >= 36 {
                assert!(
                    gpu.geom_root_pages_resident > 512
                        && gpu.geom_root_pages_resident <= gpu.geom_root_pages_capacity
                );
                assert!(
                    gpu.lights[1] > 20
                        && gpu.static_blocks.indexed_rows > 0
                        && gpu.dag_instances_active > 0
                );
                break;
            }
        }
        assert!(stable >= 10, "did not settle in segment {segment}");
        if segment != 0 {
            assert!(retired.iter().all(|id| !engine.world.is_alive(*id)));
        }
        let mut locations = Vec::new();
        for (id, light) in engine.world.query::<LightComponent>() {
            let p = engine.world.world_position(id).unwrap();
            if p.length() < 32. && matches!(light.kind, LightKind::TubeArea { .. }) {
                locations.push(p.to_array().map(f64::to_bits));
                if segment == 0 {
                    retired.push(id);
                }
            }
        }
        locations.sort_unstable();
        match segment {
            0 => {
                assert!(!locations.is_empty());
                original = locations;
            }
            1 => assert!(locations.is_empty()),
            _ => assert_eq!(locations, original),
        }
    }
    assert!(totals[0] > 0 && totals[1] > 0);
    Ok(())
}
