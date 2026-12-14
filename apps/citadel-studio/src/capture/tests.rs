use super::*;

#[test]
#[ignore = "requires Vulkan and the highpass scene assets"]
fn gi_history_reduces_stationary_noise_without_taa() -> Result<()> {
    use engine_render_core::{DenoiseMode, ParticleMode, RenderOptions};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scene = packages::catalog()?.open(root.join("scenes/highpass"))?;
    let run = packages::StudioRun {
        size: [642, 362], // include partially covered probe tiles
        npcs: 1,
        render: RenderOptions {
            particles: ParticleMode::Off,
            ..Default::default()
        },
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), run)?;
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
        size: [480, 270],
        npcs: 36,
        render: Default::default(),
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), run)?;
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
    let mut refits = 0;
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
        assert_eq!(q.source_frame(), (i > 0).then_some(i as u64));
        assert_eq!(q.spatial().is_some(), i > 0);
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
        refits += usize::from(engine.physics_output().refitted_colliders.is_some());
        if i == 364 {
            let image = out.rgba8.unwrap();
            assert!(image.chunks_exact(4).any(|px| px[0] > 40));
        }
    }
    println!(
        "Highpass movement, contacts and migrations {events:?} joints {max_joints} refits {refits} position {:?}",
        engine.agent(actor).unwrap().mover.state.position
    );
    assert!(events.iter().all(|n| *n > 0));
    let position = engine.agent(actor).unwrap().mover.state.position;
    assert!(
        position.z > 20. && position.y.abs() < 0.2,
        "agent failed to clear the final obstacle: {position:?}"
    );
    assert_eq!(max_joints, 3);
    assert!(refits > 0);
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
                .active,
            active
        );
        assert_eq!(
            engine.physics_output().joint_count,
            if active { 3 } else { 2 }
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
        size: [641, 359],
        npcs: 36,
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), run)?;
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
        size: [480, 270],
        npcs: 4,
        render: Default::default(),
    };
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), run)?;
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
    Ok(())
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

    let mut engine = EngineRuntime::new(
        EngineConfig {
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
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Greenreach assets"]
fn greenreach_climb_streams_tree_proxies_without_growing_the_simulation() -> Result<()> {
    use engine_render_core::{RenderOptions, ShadowMode};
    use engine_runtime::AgentActivity;
    use engine_world::ChunkResidency;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let package = packages::catalog()?.open(root.join("scenes/greenreach"))?;
    let run = packages::StudioRun {
        size: [640, 360],
        npcs: package.default_npcs(),
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
    };
    let (mut engine, mut clock) = packages::load_offscreen(&package, &root.join("assets"), run)?;
    let (base, focus) = package.sample_camera(0.);
    let cel = clock.publish_daylight(&mut engine.world, None, false, FrameInput::WARMUP);
    let low = engine.world.update_streaming(base)?;
    let cfg = engine.world.config();
    let mut proxy_counts = vec![];
    let mut proxy_layers = Vec::new();
    let mut peak = 0;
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
            peak = peak.max(stats.deferred_transitions);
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
                .filter(|(_, a)| a.active)
                .count(),
            run.npcs
        );
        let summary = engine.world.chunk_grid_summary();
        let layer: Vec<_> = summary
            .into_iter()
            .filter(|(_, state, _, _)| *state == ChunkResidency::ProxyOnly)
            .map(|(coord, _, rows, _)| (coord, rows))
            .collect();
        let proxy_rows: u32 = layer.iter().map(|e| e.1).sum();
        proxy_counts.push((stats.proxy_chunks, proxy_rows));
        proxy_layers.push(layer);
    }
    assert!(peak > 0);
    assert!(proxy_counts[1].0 > proxy_counts[0].0 * 2);
    assert!(proxy_counts[2].0 < proxy_counts[1].0 / 2);
    // Density varies across a forest. Check every retained cell and its row
    // count against the high view, including the exit hysteresis on descent.
    for (idx, extra) in [(0, 0.), (2, cfg.ring_hysteresis_m)] {
        let expected: Vec<_> = proxy_layers[1]
            .iter()
            .copied()
            .filter(|(c, _)| {
                let x = (f64::from(c.x) + 0.5) * f64::from(cfg.chunk_size_m) - base.x;
                let z = (f64::from(c.z) + 0.5) * f64::from(cfg.chunk_size_m) - base.z;
                x.hypot(z) <= f64::from(cfg.proxy_radius_m + extra)
            })
            .collect();
        assert_eq!(proxy_layers[idx], expected);
    }
    assert!(start.unwrap().distance(end.unwrap()) > 2.);
    println!(
        "Greenreach proxy (cells,rows) {proxy_counts:?} active={} dormant={} agents={} peak backlog={peak}",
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
        size: [960, 540],
        // The shared forest DAG no longer contributes traditional slots.
        // Keep the wide visibility test above 8192 with actor meshes.
        npcs: 1800,
        render: Default::default(),
    };
    let (mut engine, mut clock) = packages::load_offscreen(&package, &root.join("assets"), run)?;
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
        size: [320, 180],
        npcs: 1,
        render: Default::default(),
    };
    let (mut engine, mut sky) = packages::load_offscreen(&scene, &root.join("assets"), run)?;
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
        let stamp = out.query_stamp.map(|s| (s.submission_frame, s.steps));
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
