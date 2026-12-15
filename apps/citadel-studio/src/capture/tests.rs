use super::*;

mod ndag;

#[test]
#[ignore = "requires Vulkan and Highpass assets"]
fn memory_telemetry_tracks_frames_and_readback_without_affecting_residency() -> Result<()> {
    use engine_render_core::{RenderOptions, ShadowMode};
    use engine_runtime::{MemoryClass, MemoryPressure};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/highpass"))?;
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size: [641, 359],
        npcs: 4,
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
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
    for _ in 0..29 {
        let out = engine.step_frame(cam.clone(), FrameInput::WARMUP, false, None, cel.phase)?;
        assert_eq!(out.metrics.gpu_memory.frame_id + 1, out.time.frame_id);
    }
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
#[ignore = "requires Vulkan and the highpass scene assets"]
fn gi_history_reduces_stationary_noise_without_taa() -> Result<()> {
    use engine_render_core::{DenoiseMode, ParticleMode, RenderOptions};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/highpass"))?;
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size: [642, 362], // include partially covered probe tiles
        npcs: 1,
        render: RenderOptions {
            particles: ParticleMode::Off,
            ..Default::default()
        },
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

    // Freeze transforms and jitter, vary only the stochastic samples. Switch
    // denoising on an existing renderer so stale resources cannot seed the run.
    let mut measure = |mode| -> Result<f64> {
        engine.render_config.denoise_mode = mode;
        let mut previous = Vec::<u8>::new();
        let mut delta = 0u64;
        for frame in 0..32 {
            let out = engine.step_frame(
                cam.clone(),
                FrameInput::WARMUP,
                frame >= 16,
                None,
                cel.phase,
            )?;
            if let Some(pixels) = out.rgba8 {
                delta += pixels
                    .chunks_exact(4)
                    .zip(previous.chunks_exact(4))
                    .map(|(a, b)| (0..3).map(|c| u64::from(a[c].abs_diff(b[c]))).sum::<u64>())
                    .sum::<u64>();
                previous = pixels;
            }
        }
        assert_eq!(previous.len(), (run.size[0] * run.size[1] * 4) as usize);
        Ok(delta as f64 / (15. * 3. * f64::from(run.size[0] * run.size[1])))
    };
    let raw = measure(DenoiseMode::Off)?;
    let filtered = measure(DenoiseMode::RelaxAtrous)?;
    let bypass = measure(DenoiseMode::Off)?;
    let restored = measure(DenoiseMode::RelaxAtrous)?;
    println!(
        "Mean absolute RGB delta (8-bit) {raw:.4} -> {filtered:.4} -> {bypass:.4} -> {restored:.4}"
    );
    assert!(filtered.max(restored) < raw.min(bypass));
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Highpass assets"]
fn highpass_streaming_round_trip() -> Result<()> {
    use engine_runtime::{AgentActivity, BoneCollider};
    use glam::DVec3;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/highpass"))?;
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size: [480, 270],
        npcs: 36,
        render: Default::default(),
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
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
    let world_graph = engine.world_system_graph()?;
    assert!(world_graph.nodes.iter().any(|n| n.name == "PendulumCables"));
    let actor = engine.agent_ids()[0];
    let mut events = [0usize; 6];
    let mut max_joints = 0;
    let mut contacts = [0u32; 2];
    for i in 0..365 {
        let out = engine.step_frame(
            cam.clone(),
            FrameInput::offline(30)?,
            i == 364,
            None,
            cel.phase,
        )?;
        let q = engine
            .world
            .resource::<engine_runtime::SceneQueries>()
            .unwrap();
        assert_eq!(q.source_frame(), Some(i as u64 + 1));
        assert!(q.collider_count() > 0);
        let batch = engine
            .world
            .resource::<engine_runtime::AnimationEvents>()
            .unwrap();
        assert_eq!(batch.frame_id, i as u64 + 1);
        assert!(batch.entries.windows(2).all(|pair| {
            let ((a, x), (b, y)) = (&pair[0], &pair[1]);
            if a == b {
                x.fraction <= y.fraction
            } else {
                (a.index, a.generation) < (b.index, b.generation)
            }
        }));
        for (id, notify) in &batch.entries {
            assert!((0.0..=1.0).contains(&notify.fraction));
            assert!(engine.agent(*id).is_some());
            match notify.name.as_ref() {
                "foot_r" => contacts[0] += 1,
                "foot_l" => contacts[1] += 1,
                _ => {}
            }
        }
        assert_eq!(
            out.simulation_stamp.map(|s| s.submission_frame),
            (i > 0).then_some(i as u64)
        );
        let state = engine.agent(actor).unwrap();
        assert!(state.mover.state.position.is_finite());
        let e = &state.mover.events;
        for (n, hit) in [e.jump == 1, e.jump == 2, e.vault_started, e.landed]
            .into_iter()
            .enumerate()
        {
            events[n] += usize::from(hit);
        }
        events[4] += out.contacts_this_frame;
        events[5] += engine.world.last_streaming_stats.migrations_this_frame as usize;
        max_joints = max_joints.max(engine.physics_output().joint_count);
        if i == 364 {
            let image = out.rgba8.unwrap();
            assert!(image.chunks_exact(4).any(|px| px[0] > 40));
        }
    }
    println!(
        "Highpass movement, contacts and migrations {events:?} joints {max_joints} position {:?}",
        engine.agent(actor).unwrap().mover.state.position
    );
    assert!(events.iter().all(|n| *n > 0));
    println!("Highpass right/left foot events {contacts:?}");
    assert!(contacts.iter().all(|n| *n > 0));
    let history = &engine.agent(actor).unwrap().uaf.history;
    assert_eq!(history.len(), engine_uaf::PoseHistory::CAPACITY);
    assert!(history.foot_features(false).is_some());
    let position = engine.agent(actor).unwrap().mover.state.position;
    assert!(
        position.z > 20. && position.y.abs() < 0.2,
        "agent failed to clear the final obstacle: {position:?}"
    );
    assert_eq!(max_joints, 3);
    // Every courier that started before the three obstacles must get through,
    // even if a predecessor or a rolling body prevented a vault.
    for _ in 0..175 {
        engine.step_frame(
            cam.clone(),
            FrameInput::offline(30)?,
            false,
            None,
            cel.phase,
        )?;
    }
    let blocked: Vec<_> = engine
        .npcs()
        .enumerate()
        .filter_map(|(index, npc)| {
            let p = npc.mover.state.position;
            (p.z <= 18.).then_some((index, p))
        })
        .collect();
    assert!(blocked.is_empty(), "blocked couriers {blocked:?}");
    let mut far = cam.clone();
    far.world_pos = DVec3::Z * 370.;
    for (view, extra, active) in [
        (&far, false, false),
        (&far, true, true),
        (&far, false, false),
        (&cam, false, true),
    ] {
        let centers = if extra { vec![DVec3::ZERO] } else { vec![] };
        engine.world.set_simulation_origins(&centers)?;
        for _ in 0..20 {
            engine.step_frame(view.clone(), FrameInput::BENCHMARK, false, None, cel.phase)?;
        }
        assert_eq!(
            engine
                .world
                .component::<AgentActivity>(actor)
                .unwrap()
                .systems
                .physics,
            active
        );
        // The two lamps stay in the ECS even when their rigid bodies and
        // joints are outside every physics source. A return restores all links.
        let mut lamps = 0;
        engine.world.for_each_entity(|_, _, _, row| {
            if engine.world.name(row.id) == Some("Pendulum") {
                lamps += 1;
                assert_eq!(
                    engine.world.location(row.id).unwrap().activity.physics,
                    active
                );
            }
        });
        assert_eq!(lamps, 2);
        assert_eq!(
            engine.physics_output().joint_count,
            if active { 3 } else { 0 }
        );
        assert_eq!(engine.world.query::<BoneCollider>().count(), 2);
        assert_eq!(engine.agent_ids().len(), 36);
        assert!(
            engine
                .agent(actor)
                .unwrap()
                .uaf
                .palette
                .iter()
                .all(|m| m.is_finite())
        );
    }
    let parts: Vec<_> = engine.world.children(actor).collect();
    assert_eq!(parts.len(), 3);
    engine.world.despawn(actor);
    for _ in 0..3 {
        engine.step_frame(cam.clone(), FrameInput::BENCHMARK, false, None, cel.phase)?;
    }
    assert!(engine.agent(actor).is_none());
    assert!(parts.iter().all(|id| !engine.world.is_alive(*id)));
    assert_eq!(engine.world.query::<BoneCollider>().count(), 0);
    assert_eq!(engine.physics_output().joint_count, 2);
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Highpass assets"]
fn vsm_retries_only_the_overloaded_view_and_recovers() -> Result<()> {
    use engine_render_core::{RenderOptions, ShadowMode};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/highpass"))?;
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size: [641, 359],
        npcs: 36,
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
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
    for _ in 0..32 {
        stats = step(u32::MAX, false)?;
    }
    assert!(!stats.shadow_retried && stats.vsm_cache_hits > 0);
    // A fully cached stationary view can have no near work. Force a cold
    // redraw of both views before measuring the split, so the other queue
    // actually has a nonempty draw to protect during the isolated retry.
    for _ in 0..8 {
        stats = step(1, true)?;
    }
    let [nb, fb, nt, ft] = stats.shadow_jobs;
    assert!(nt > 0 && ft > 0 && stats.shadow_retried);
    let limit = nb.max(nt).midpoint(fb.max(ft));
    let mut isolated = false;
    for _ in 0..12 {
        let s = step(limit, true)?;
        // Reject feedback belonging to the previous forced-overload frames.
        if s.shadow_job_limits != [limit; 2] || !s.shadow_retried {
            continue;
        }
        let [nb, fb, nt, ft] = s.shadow_jobs;
        if nb.max(nt) <= limit && fb.max(ft) > limit && nt > 0 {
            assert_eq!(s.shadow_near_clusters, nt);
            assert_eq!(s.shadow_jobs_dropped[2], 0);
            isolated = true;
        }
        if fb.max(ft) <= limit && nb.max(nt) > limit && ft > 0 {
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
#[ignore = "requires Vulkan and Highpass assets"]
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
    let scene = packages::catalog()?.open(root.join("scenes/highpass"))?;
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: engine_runtime::ResourceValidation::capture(),
        size: [480, 270],
        npcs: 4,
        render: Default::default(),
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
fn indexed_render_blocks_recover_primitives_beyond_the_first_16_bit_segment() -> Result<()> {
    use engine_assets::{MaterialAsset, MeshFlags, primitives};
    use engine_core::EntityTags as T;
    use engine_render_core::{
        CameraSnapshot, IndirectMode, ParticleMode, PcgMode, RenderOptions, ShadowMode,
        static_scene,
    };
    use engine_runtime::{EngineConfig, EngineRuntime};
    use engine_world::{ChunkBlueprint, EntitySpawnDesc, RepresentationConfig, StreamingConfig};
    use glam::{DVec3, Vec3};
    let validation = engine_runtime::ResourceValidation::capture();
    let mut engine = EngineRuntime::new(
        EngineConfig {
            validation: validation.clone(),
            width: 320,
            height: 180,
            streaming: StreamingConfig {
                representation: Some(RepresentationConfig {
                    leaf_m: 32.,
                    levels: 2,
                    aggregate_m: 80.,
                    hysteresis_m: 12.,
                    prewarm_m: 32.,
                    max_error_px: 1.5,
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
    let sun = Vec3::new(0.3, 0.8, 0.5).normalize();
    let cam = CameraSnapshot {
        world_pos: DVec3::Z * 5.,
        target: DVec3::ZERO,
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
    let assets = engine.assets.clone();
    let mut cube = primitives::unit_cube();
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
        wide.indices = vec![0; segments * 65536 * 3];
        wide.indices.extend_from_slice(&cube.indices);
        assets.insert_with_id(source.id, wide);
        let samples = capture(&mut engine)?;
        let mut slots = samples.map(|(id, _)| ((id >> 16) & 8191) as usize);
        slots.sort_unstable();
        assert_eq!(slots, [segments, 2 * segments + 1], "{samples:?}");
        for ((idx, color), (_, expected)) in samples.iter().zip(reference) {
            assert_eq!(idx >> 30, 2);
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
#[ignore = "requires Vulkan and Greenreach assets"]
fn greenreach_climb_streams_tree_blocks_without_growing_the_simulation() -> Result<()> {
    use engine_render_core::static_scene::StaticScene;
    use engine_render_core::{RenderOptions, ShadowMode};
    use engine_runtime::AgentActivity;
    use std::collections::BTreeSet;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let package = packages::catalog()?.open(root.join("scenes/greenreach"))?;
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size: [640, 360],
        npcs: package.default_npcs(),
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
    };
    let (mut engine, mut clock) = packages::load_offscreen(&package, &root.join("assets"), &run)?;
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
    for eye in [base, base + glam::DVec3::Y * 152., base] {
        let cam = make_camera(
            package.camera(),
            (eye, focus),
            run.size,
            run.size,
            &cel,
            [0.; 2],
        );
        for _ in 0..48 {
            let out =
                engine.step_frame(cam.clone(), FrameInput::BENCHMARK, false, None, cel.phase)?;
            let stats = engine.world.last_streaming_stats;
            assert!(stats.committed_entities as usize <= cfg.max_spawns_per_frame);
            assert_eq!(stats.active_chunks, low.active_chunks);
            assert_eq!(stats.dormant_chunks, low.dormant_chunks);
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
            assert!(engine.npcs().all(|a| a.mover.state.position.y.abs() < 0.2));
            let pos = engine.npcs().next().unwrap().mover.state.position;
            start.get_or_insert(pos);
            end = Some(pos);
        }
        let stats = engine.world.last_streaming_stats;
        assert_eq!(stats.deferred_transitions, 0);
        assert_eq!(
            engine
                .world
                .query::<AgentActivity>()
                .filter(|(_, a)| a.systems.mover)
                .count(),
            run.npcs
        );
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
        counts.push((trees.len(), rows));
        layers.push(trees);
    }
    assert!(saw_mixed && saw_hlod && warm && reused > 0);
    assert!(
        counts[0].1 > 0 && counts[1].1 > counts[0].1 && counts[2].1 < counts[1].1,
        "{counts:?}"
    );
    assert!(layers[0].is_subset(&layers[2]) && layers[2].is_subset(&layers[1]));
    assert!(start.unwrap().distance(end.unwrap()) > 2.);
    println!(
        "Greenreach tree (blocks,rows) {counts:?} active={} dormant={} agents={} peak reused={reused}",
        low.active_chunks, low.dormant_chunks, run.npcs
    );
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Greenreach assets"]
fn greenreach_dense_forest_and_crowd_exceed_legacy_visibility_slots() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let package = packages::catalog()?.open(root.join("scenes/greenreach"))?;
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size: [960, 540],
        // The shared forest DAG no longer contributes traditional slots.
        // Keep the wide visibility test above 8192 with actor meshes.
        npcs: 2112,
        render: Default::default(),
    };
    let (mut engine, mut clock) = packages::load_offscreen(&package, &root.join("assets"), &run)?;
    let cel = clock.publish_daylight(&mut engine.world, None, false, FrameInput::WARMUP);
    let mut peak = 0;
    // Fly over the bridge as the proxy horizon fills. Slots include culled
    // members of earlier batches, even when the view contains few actors.
    for i in 0..72 {
        let cam = make_camera(
            package.camera(),
            package.sample_camera(0.51 + i as f32 / 600.),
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
    println!("Greenreach peak traditional instances {peak}");
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Highpass assets"]
fn highpass_shared_clock_covers_pause_offline_and_single_step() -> Result<()> {
    use engine_world::Phase;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/highpass"))?;
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size: [320, 180],
        npcs: 1,
        render: Default::default(),
    };
    let (mut engine, mut sky) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
    engine.synchronous_streaming = true;
    let actor = engine.agent_ids()[0];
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
#[ignore = "requires Vulkan and the Traversal course"]
fn traversal_course_uses_current_collision_and_distinct_actions() -> Result<()> {
    use engine_physics::PhysicsSceneQuery;
    use engine_runtime::{InputEvent, SceneControls, SceneQueries, telemetry::input_keys::*};
    use engine_uaf::AnimState::{self, *};
    use glam::DVec3;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/traversal"))?;
    let shots = std::env::var_os("CITADEL_TRAVERSAL_FRAMES").map(std::path::PathBuf::from);
    if let Some(dir) = &shots {
        std::fs::create_dir_all(dir)?;
    }
    let size = if shots.is_some() {
        [960, 540]
    } else {
        [480, 270]
    };
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size,
        npcs: 1,
        render: Default::default(),
    };
    let (mut engine, mut sky) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
    engine.world.update_streaming(glam::DVec3::ZERO)?;
    let actor = engine.agent_ids()[0];
    let time = FrameInput::offline(30)?;
    let mut seen = Vec::new();
    let mut previous = None;
    let mut peak = 0_f64;
    let mut step = |engine: &mut engine_runtime::EngineRuntime,
                    i: u32,
                    capture: bool|
     -> Result<_> {
        let cel = sky.publish_daylight(&mut engine.world, None, false, time);
        let cam = make_camera(
            scene.camera(),
            packages::scene_view(&scene, engine, 0.),
            size,
            size,
            &cel,
            jitter(i, size[0], size[1]),
        );
        let out = engine.step_frame(cam, time, capture, None, cel.phase)?;
        let queries = engine.world.resource::<SceneQueries>().unwrap();
        assert_eq!(queries.source_frame(), Some(out.time.frame_id));
        let agent = engine.agent(actor).unwrap();
        let pos = agent.mover.state.position;
        let mode = agent.uaf.graph.state;
        // Gameplay and the newly published capsule agree, including the short slide shape.
        let mut hits = vec![];
        let probe = |h: f64| pos + DVec3::Y * h;
        queries
            .spatial()
            .overlap_sphere(probe(0.49), 0.01, None, &mut hits);
        assert!(
            hits.contains(&actor),
            "missing character at {pos:?} in {mode:?}"
        );
        queries
            .spatial()
            .overlap_sphere(probe(1.38), 0.01, None, &mut hits);
        assert_eq!(
            hits.contains(&actor),
            !agent.mover.sliding(),
            "stale stance at {pos:?}"
        );
        assert!(!agent.uaf.palette.is_empty() && agent.uaf.palette.iter().all(|v| v.is_finite()));
        if let (Some(dir), Some(pixels)) = (&shots, out.rgba8) {
            image::RgbaImage::from_raw(size[0], size[1], pixels)
                .unwrap()
                .save(dir.join(format!("{i:03}-{mode:?}.png")))?;
        }
        Ok((mode, pos))
    };
    for i in 0..430 {
        let (anim, pos) = step(&mut engine, i, shots.is_some() && i % 4 == 0)?;
        if previous != Some(anim) {
            println!("frame {i:3} {anim:?} y={:.2} z={:.2}", pos.y, pos.z);
            previous = Some(anim);
        }
        if !seen.contains(&anim) {
            seen.push(anim);
        }
        if (11.25..13.9).contains(&pos.z) && engine.agent(actor).unwrap().mover.state.grounded {
            assert!((pos.y - 1.17).abs() < 0.02, "failed to stand on the deck");
        }
        if (20.1..22.3).contains(&pos.z) {
            assert_eq!(anim, Slide);
        }
        peak = peak.max(pos.z);
        assert!(pos.z < 38.8, "crossed the stop wall");
        if peak > 38.4 {
            break;
        }
    }
    println!("course actions {seen:?}, furthest z={peak:.3}");
    for required in [
        Idle, Walk, Run, Vault, Mantle, Slide, Jump, DoubleJump, Fall, Land, Dash,
    ] {
        assert!(
            seen.contains(&required),
            "missing {required:?} from {seen:?}"
        );
    }
    assert!(peak > 38.4);
    let key = |engine: &mut engine_runtime::EngineRuntime, code, pressed| {
        engine
            .world
            .resource_mut::<SceneControls>()
            .unwrap()
            .event(InputEvent::KeyState { code, pressed });
    };
    let tap = |engine: &mut engine_runtime::EngineRuntime, code| {
        key(engine, code, true);
        key(engine, code, false);
    };
    tap(&mut engine, KEY_R);
    step(&mut engine, 440, false)?;
    key(&mut engine, KEY_W, true);
    key(&mut engine, KEY_SHIFT, true);
    for i in 441..452 {
        step(&mut engine, i, false)?;
    }
    assert!(engine.agent(actor).unwrap().mover.state.velocity.length() > 4.);
    tap(&mut engine, KEY_SPACE);
    assert_eq!(step(&mut engine, 452, false)?.0, Jump);
    for i in 453..461 {
        step(&mut engine, i, false)?;
    }
    tap(&mut engine, KEY_SPACE);
    assert_eq!(step(&mut engine, 461, false)?.0, DoubleJump);
    tap(&mut engine, KEY_R);
    step(&mut engine, 462, false)?;
    tap(&mut engine, KEY_C);
    assert_eq!(step(&mut engine, 463, false)?.0, Slide);
    tap(&mut engine, KEY_R);
    step(&mut engine, 464, false)?;
    tap(&mut engine, KEY_X);
    assert_eq!(step(&mut engine, 465, false)?.0, AnimState::Dash);
    engine.flush_gpu()?;
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and the Traversal course"]
fn traversal_run_has_continuous_hips_and_same_frame_follow() -> Result<()> {
    use engine_runtime::{PhysicsFeedback, SceneControls};
    use engine_uaf::AnimState;
    use glam::DVec3;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/traversal"))?;
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size: [640, 360],
        npcs: 1,
        render: Default::default(),
    };
    for fps in [60, 120, 144] {
        let (mut engine, mut sky) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
        engine.use_scene_camera = true;
        engine.synchronous_streaming = true;
        engine.world.update_streaming(scene.sample_camera(0.).0)?;
        let id = engine.agent_ids()[0];
        let mut previous_hip = None::<glam::Vec3>;
        let mut previous_x = None::<f64>;
        let mut max_hip = 0_f32;
        let mut max_screen = [0_f64; 2];
        let mut samples = [0; 2];
        let mut contacts = 0;
        let mut hits = 0;
        let mut runs = 0;
        let mut landings = 0;
        let frames = (39.6_f32 * fps as f32).round() as u32;
        for i in 0..frames + 4 {
            let time = if i < 4 {
                FrameInput::WARMUP
            } else {
                FrameInput::offline(fps)?
            };
            let cel = sky.publish_daylight(&mut engine.world, None, false, time);
            let cam = make_camera(
                scene.camera(),
                packages::scene_view(&scene, &engine, 0.),
                run.size,
                run.size,
                &cel,
                jitter(i, run.size[0], run.size[1]),
            );
            let out = engine.step_frame(cam, time, false, None, cel.phase)?;
            if i < 4 {
                continue;
            }
            let frame = i - 4;
            let agent = engine.agent(id).unwrap();
            let hip = agent.uaf.current_pose.hip;
            assert!(hip.is_finite());
            if agent.uaf.graph.state == AnimState::Run {
                runs += 1;
                if let Some(last) = previous_hip {
                    max_hip = max_hip.max(hip.distance(last));
                }
            }
            previous_hip = Some(hip);
            contacts += out.contacts_this_frame;
            hits += usize::from(
                engine
                    .world
                    .resource::<PhysicsFeedback>()
                    .unwrap()
                    .impact(id)
                    > 0.,
            );
            landings += usize::from(agent.mover.events.landed);
            let (eye, target) = out.rendered_view;
            assert_eq!(
                out.rendered_view,
                engine.world.resource::<SceneControls>().unwrap().view
            );
            let feet = engine
                .extraction_cache
                .display
                .get(&id)
                .map_or(agent.mover.state.position, |p| p.0);
            // Before the turn the authored camera aims 80 cm ahead of the displayed feet.
            let t = frame as f64 / fps as f64;
            if t < 10. {
                assert!(
                    (target.z - feet.z - 0.8).abs() < 1e-5,
                    "{fps} fps frame {frame}"
                );
            }
            // Unjittered horizontal projection in 1080p pixels during steady run and dash.
            let forward = (target - eye).normalize();
            let relative = feet - eye;
            let focal = 540. / (0.5 * f64::from(scene.camera().fov_y_degrees).to_radians()).tan();
            let x =
                focal * relative.dot(forward.cross(DVec3::Y).normalize()) / relative.dot(forward);
            for (slot, window) in [(0, 0.92..1.67), (1, 9.85..9.95)] {
                if window.contains(&t) {
                    max_screen[slot] = max_screen[slot].max((x - previous_x.unwrap()).abs());
                    samples[slot] += 1;
                }
            }
            previous_x = Some(x);
        }
        engine.flush_gpu()?;
        println!(
            "{fps} fps, {frames} frames, {runs} run samples, max hip delta {max_hip:.5} m, run/dash {max_screen:.3?} px, {contacts} contacts, {hits} hits, {landings} landings"
        );
        assert!(runs > fps && landings > 0 && contacts > 0 && hits == 0);
        assert!(max_hip < 0.14);
        assert!(samples.iter().all(|&n| n > 0) && max_screen.iter().all(|&d| d < 2.));
    }
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and the Traversal course"]
fn traversal_streams_binary_cells_and_restores_the_start_on_return() -> Result<()> {
    use engine_physics::PhysicsSceneQuery;
    use engine_runtime::{InputEvent, SceneControls, SceneQueries, telemetry::input_keys::*};
    use engine_world::ChunkResidency;
    use glam::{DVec3, IVec3};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let assets = root.join("assets");
    let registry = packages::catalog()?;
    let source = registry.open(root.join("scenes/traversal"))?;
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path().join("course");
    let run = packages::StudioRun {
        trace: Default::default(),
        validation: Default::default(),
        size: [480, 270],
        npcs: 1,
        render: Default::default(),
    };
    let cells = {
        let (engine, _) = packages::load_offscreen(&source, &assets, &run)?;
        source.cook_cells(&engine, &folder, 1)?
    };
    assert!(cells >= 20);
    let scene = registry.open(&folder)?;
    let (mut engine, mut sky) = packages::load_offscreen(&scene, &assets, &run)?;
    let id = engine.agent_ids()[0];
    engine.world.update_streaming(DVec3::ZERO)?;
    assert!(!engine.synchronous_streaming);
    let mut first = None;
    let mut released = false;
    let mut returned = false;
    let mut peak = 0.0_f64;
    let mut previous = DVec3::ZERO;
    let mut actions = [0_u32; 2];
    let mut migrations = 0;
    let mut totals = [0; 3];
    let mut peak_layers = [0; 4];
    let mut start_history = vec![];
    let mut clips = vec![];
    let mut arm = engine
        .world
        .query::<engine_runtime::BoneCollider>()
        .filter(|(_, b)| b.owner == id)
        .map(|(id, b)| (b.joint, id))
        .collect::<Vec<_>>();
    arm.sort_by_key(|p| p.0);
    assert_eq!(arm.len(), 2);
    let mut max_arm_error = 0_f64;
    let mut min_camera = f64::INFINITY;
    let mut last_shoulder: Option<DVec3> = None;
    let mut locked = [0_u32; 4];
    let mut errors = [0_f32; 4];
    let mut original = [0_f32; 4];
    let time = FrameInput::offline(24)?;
    for frame in 0..(24 * 52) {
        let cel = sky.publish_daylight(&mut engine.world, None, false, time);
        let cam = make_camera(
            scene.camera(),
            packages::scene_view(&scene, &engine, 0.),
            run.size,
            run.size,
            &cel,
            [0.; 2],
        );
        let out = engine.step_frame(cam, time, false, None, cel.phase)?;
        let agent = engine.agent(id).unwrap();
        let pos = agent.mover.state.position;
        assert_eq!(
            agent.mover.last_step_id(),
            Some(out.time.steps.last_step),
            "movement stalled at {pos:?}"
        );
        assert!(
            pos.y > -0.02 && pos.distance(previous) < 0.8,
            "gap or teleport at {frame} {previous:?} -> {pos:?}"
        );
        previous = pos;
        peak = peak.max(pos.z);
        let a = engine.world.world_position(arm[0].1).unwrap();
        let b = engine.world.world_position(arm[1].1).unwrap();
        // Match the new dynamic elbow to the shoulder submitted with
        // that packet, rather than comparing two different input times.
        if let Some(parent) = last_shoulder {
            let error = (parent.distance(b) - 0.28).abs();
            max_arm_error = max_arm_error.max(error);
        }
        last_shoulder = Some(a);
        let (eye, look) = engine.world.resource::<SceneControls>().unwrap().view;
        min_camera = min_camera.min(eye.distance(look));
        assert!(
            eye.distance(look) > 1.4,
            "camera obstructed at frame {frame} {pos:?} {eye:?}"
        );
        actions[0] += u32::from(agent.mover.events.vault_started);
        actions[1] += u32::from(agent.mover.events.mantle_started);
        if let Some(path) = agent.mover.state.traversal {
            let accepted = agent.mover.events.traversal_root;
            let published = agent.uaf.last_root_motion;
            assert!(
                published
                    .translation
                    .abs_diff_eq(accepted.translation, 1e-5)
            );
            assert!((published.yaw_delta - accepted.yaw_delta).abs() < 1e-5);
            let graph = &engine.motion_bank.as_ref().unwrap().graph;
            let name = graph.traversal_name(path.clip_id).unwrap();
            if agent.mover.events.vault_started || agent.mover.events.mantle_started {
                println!(
                    "chose {name} for h={:.3}m depth={:.3}m speed={:.2}",
                    path.probe.height, path.probe.thickness, path.probe.entry_speed
                );
                clips.push(name.to_owned());
            }
            let report = agent.uaf.contacts;
            for i in 0..4 {
                if report.weights[i] >= 0.999 {
                    locked[i] += 1;
                    errors[i] = errors[i].max(report.after[i]);
                    original[i] = original[i].max(report.before[i]);
                    if report.after[i] > 0.015 {
                        println!(
                            "{name} {:.3} effector={i} residual {:.3}m",
                            agent.mover.state.mode_time / path.duration_s,
                            report.after[i]
                        );
                    }
                }
            }
        }
        let queries = engine.world.resource::<SceneQueries>().unwrap();
        let q = queries.spatial();
        // The empty strip runs along every slab. It must never be missing,
        // even when the controlled character is airborne over a cell seam.
        let floor = q
            .raycast_down(DVec3::new(-3.5, 1.9, pos.z), 3., Some(id))
            .unwrap_or_else(|| panic!("no streamed collision under player at {frame} {pos:?}"));
        assert!(floor.point.y.abs() < 0.01);
        let start = q
            .raycast_down(DVec3::new(-3.5, 1.9, 2.), 3., Some(id))
            .and_then(|h| h.hit_entity);
        let res = engine
            .world
            .chunk(IVec3::ZERO)
            .map_or(ChunkResidency::Unloaded, |c| c.residency);
        assert_eq!(start.is_some(), res == ChunkResidency::ActiveSim);
        if start_history.last() != Some(&res) {
            start_history.push(res);
        }
        if frame == 0 {
            first = start;
            assert!(first.is_some());
        }
        if res == ChunkResidency::Unloaded {
            assert!(!engine.world.is_alive(first.unwrap()));
            released = true;
        }
        let stats = engine.world.last_streaming_stats;
        migrations += stats.migrations_this_frame;
        totals[0] += stats.chunks_loaded_this_frame;
        totals[1] += stats.chunks_unloaded_this_frame;
        totals[2] += stats.prepared_chunks;
        for (peak, value) in peak_layers.iter_mut().zip([
            stats.active_chunks,
            stats.dormant_chunks,
            stats.proxy_chunks,
            stats.unloaded_blueprints,
        ]) {
            *peak = (*peak).max(value);
        }
        if frame % 120 == 0 {
            println!("frame {frame} at {pos:.2?} peak={peak:.2} layers {peak_layers:?}");
        }
        if released && peak > 97. && pos.z < 1. && pos.x.abs() < 0.55 {
            assert!(
                start.is_some() && start != first,
                "stale generation on return"
            );
            returned = true;
            break;
        }
    }
    println!(
        "{cells} binary cells, start {start_history:?}, phases {peak_layers:?}, loaded/unloaded/prepared {totals:?}, migrations {migrations}, vault/mantle {actions:?} peak z={peak:.2}, end {previous:.3?}"
    );
    println!(
        "contacts {locked:?} max deviation in metres before {original:.5?}, after {errors:.5?}"
    );
    println!(
        "peak physical arm length error {max_arm_error:.6}m, min camera range {min_camera:.3}m"
    );
    assert!(max_arm_error < 0.001);
    assert_eq!(clips, ["vault", "mantle", "vault_fast", "mantle_high"]);
    assert!(locked.iter().all(|n| *n > 0));
    assert!(errors.iter().all(|e| e.is_finite() && *e < 0.005));
    assert!(returned && released && peak > 97.);
    assert_eq!(actions, [2, 2]);
    assert!(peak_layers.iter().all(|n| *n > 0) && totals.iter().all(|n| *n > 0));
    assert!(migrations >= 12 && start_history.first() == start_history.last());
    assert!(start_history.contains(&ChunkResidency::LoadedDormant));
    assert!(start_history.contains(&ChunkResidency::ProxyOnly));

    // Six fixed ticks in one frame must still play both sets of clips.
    // Then restart manually while the start has no simulation or proxy.
    let key = |engine: &mut engine_runtime::EngineRuntime, code, pressed| {
        engine
            .world
            .resource_mut::<SceneControls>()
            .unwrap()
            .event(InputEvent::KeyState { code, pressed });
    };
    let mut step = |engine: &mut engine_runtime::EngineRuntime| -> Result<DVec3> {
        let time = FrameInput::offline(10)?;
        let cel = sky.publish_daylight(&mut engine.world, None, false, time);
        let cam = make_camera(
            scene.camera(),
            packages::scene_view(&scene, engine, 0.),
            run.size,
            run.size,
            &cel,
            [0.; 2],
        );
        let out = engine.step_frame(cam, time, false, None, cel.phase)?;
        assert_eq!(out.time.steps.count, 6);
        let agent = engine.agent(id).unwrap();
        let pos = agent.mover.state.position;
        assert!(pos.y > -0.02, "fell through streamed track at {pos:?}");
        assert!(
            agent
                .uaf
                .palette
                .iter()
                .all(|m| m.is_finite() && m.w_axis.truncate().length() < 5.)
        );
        Ok(pos)
    };
    key(&mut engine, KEY_T, true);
    key(&mut engine, KEY_T, false);
    let mut actions = [0; 2];
    let mut far = 0.;
    for _ in 0..290 {
        let pos = step(&mut engine)?;
        let m = engine.agent(id).unwrap().mover;
        actions[0] += u32::from(m.events.vault_started);
        actions[1] += u32::from(m.events.mantle_started);
        far = pos.z;
        if far > 90. {
            break;
        }
    }
    println!("10 Hz replay reached {far:.3}m, actions {actions:?}");
    assert!(far > 90.);
    assert_eq!(actions, [2, 2]);
    assert!(
        engine
            .world
            .chunk(IVec3::ZERO)
            .is_none_or(|c| c.residency == ChunkResidency::Unloaded)
    );
    key(&mut engine, KEY_R, true);
    key(&mut engine, KEY_R, false);
    assert!(step(&mut engine)?.length() < 0.001);
    key(&mut engine, KEY_W, true);
    let mut recovered = false;
    for i in 1..=32 {
        let pos = step(&mut engine)?;
        let m = engine.agent(id).unwrap().mover;
        if pos.z > 0.5 && m.state.grounded && m.state.support.is_some() {
            assert!(pos.x.abs() < 0.01);
            println!(
                "grounded after distant restart, z={:.3} at frame {i}",
                pos.z
            );
            recovered = true;
            break;
        }
    }
    assert!(recovered, "distant restart stalled");
    engine.flush_gpu()?;
    Ok(())
}
