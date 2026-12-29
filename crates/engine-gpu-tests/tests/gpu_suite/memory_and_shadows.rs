use super::*;

// Root and streaming banks are appended on demand. Every committed byte must
// correspond to the capacity reported by the same frame, including unused slots.
fn assert_geometry_pool(metrics: &engine_runtime::RenderThreadMetrics) {
    let pool = metrics
        .gpu_memory
        .allocations
        .usage(engine_runtime::MemoryClass::GeometryPool);
    let stream = &metrics.gpu_stream;
    assert_eq!(pool.bytes, stream.geom_pool_bytes());
    assert_eq!(pool.peak_bytes, pool.bytes);
    assert!(stream.geom_resident_vram_bytes <= pool.bytes);
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn memory_telemetry_tracks_frames_and_readback_without_affecting_residency() -> Result<()> {
    use engine_render_core::{RenderOptions, ShadowMode};
    use engine_runtime::{MemoryClass, MemoryPressure};
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        size: [641, 359],
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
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
    // Streaming may allocate a second template arena (two cursor readbacks) on
    // the second frame. Compare visibility with a resident, uncaptured frame.
    let steady = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, cel.phase)?;
    assert_eq!(steady.metrics.gpu_stream.feedback_frame_id, None);
    let baseline = steady.metrics.gpu_memory.allocations;
    let readback = baseline.usage(MemoryClass::Readback);
    assert_geometry_pool(&first.metrics);
    assert_geometry_pool(&steady.metrics);
    let pool = baseline.usage(MemoryClass::GeometryPool);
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
    assert_eq!(
        capture.metrics.gpu_stream.feedback_frame_id,
        Some(base.frame_id)
    );
    assert_eq!(tagged.heaps_frame_id, base.heaps_frame_id);
    assert_geometry_pool(&capture.metrics);
    assert_eq!(tagged.allocations.usage(MemoryClass::GeometryPool), pool);
    assert_eq!(extra.allocations, readback.allocations + 1);
    assert!(extra.bytes >= readback.bytes + 641 * 359 * 8);
    assert_eq!(
        capture.metrics.visibility.as_ref().unwrap().len(),
        641 * 359
    );
    engine.render_config.capture_visibility = false;
    inspect_streaming_under_pressure(
        &mut engine,
        &cam,
        cel.phase,
        base.frame_id,
        capture.metrics.gpu_stream.geom_total_pages_streamed,
    )?;
    engine.flush_gpu()?;
    let metrics = engine.render_thread.latest_metrics();
    assert_geometry_pool(metrics);
    assert!(metrics.rdg.gantt.is_empty());
    let latest = metrics.gpu_memory;
    assert_eq!(latest.frame_id, engine.frame_time().frame_id);
    assert_eq!(
        metrics.gpu_stream.feedback_frame_id,
        Some(latest.frame_id - 2)
    );
    assert_eq!(latest.heaps_frame_id, base.frame_id + 30);
    assert_eq!(latest.local_budget_bytes, 0);
    assert!(latest.staging_used_bytes <= latest.staging_capacity_bytes);
    let current = latest.allocations.usage(MemoryClass::Readback);
    assert_eq!(current.allocations, readback.allocations);
    assert_eq!(current.bytes, readback.bytes);
    assert!(current.peak_bytes >= extra.bytes);
    let inventory = engine.render_thread.allocation_report()?;
    assert_eq!(inventory.stats.allocation_failures, 0);
    assert_eq!(inventory.stats.release_failures, 0);
    assert_eq!(
        inventory.stats.usage(MemoryClass::GeometryPool),
        latest.allocations.usage(MemoryClass::GeometryPool)
    );
    assert_eq!(
        inventory.stats.usage(MemoryClass::Readback).bytes,
        readback.bytes
    );
    Ok(())
}

fn inspect_streaming_under_pressure(
    engine: &mut engine_runtime::EngineRuntime,
    cam: &engine_render_core::CameraSnapshot,
    phase: &str,
    first_frame: u64,
    streamed_at_capture: u64,
) -> Result<()> {
    use engine_runtime::{MemoryPressure, UiCommand};
    let (mut ui, mut bridge) = engine_runtime::telemetry::create_ui_bridge();
    let mut previous = None;
    let mut shared = false;
    let coord = [-2, 5];
    let subscribe = |panel| UiCommand::new(engine_runtime::telemetry::commands::SetPanel(panel));
    ui.cmd_tx.send(subscribe(Some("chunks")))?;
    for i in 0..29 {
        match i {
            0 => ui.cmd_tx.send(UiCommand::inspect_persistent_layer())?,
            1 => ui.cmd_tx.send(UiCommand::inspect_chunk(Some(coord)))?,
            2 => ui.cmd_tx.send(UiCommand::inspect_chunk(None))?,
            26 => ui.cmd_tx.send(subscribe(Some("timeline")))?,
            28 => {
                // Keep diagnostic pressure high throughout streaming. This last
                // submission delivers the previous frame before dropping the budget.
                engine.render_config.gpu_memory_budget_bytes = 0;
                ui.cmd_tx.send(subscribe(None))?;
            }
            _ => {}
        }
        assert!(engine.drain_ui_commands(&mut bridge));
        let held_frame = ui.telemetry_rx.current().time.frame_id;
        let out = engine.step_frame(
            cam.clone(),
            FrameInput::WARMUP,
            false,
            Some(&mut bridge),
            phase,
        )?;
        assert_eq!(out.metrics.gpu_memory.frame_id + 1, out.time.frame_id);
        assert_eq!(out.metrics.gpu_memory.pressure, MemoryPressure::Critical);
        assert_geometry_pool(&out.metrics);
        if i == 28 {
            let stream = &out.metrics.gpu_stream;
            assert!(stream.geom_total_pages_streamed > streamed_at_capture);
            assert!(stream.geom_stream_pages_resident > 0);
            assert_eq!(out.metrics.gpu_memory.heaps_frame_id, first_frame + 30);
        } else {
            assert_eq!(out.metrics.gpu_memory.heaps_frame_id, first_frame);
        }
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
        let timeline = view
            .sections
            .get::<engine_runtime::telemetry::FrameTimelineHistory>();
        assert_eq!(timeline.is_some(), (26..=27).contains(&i));
        // The async renderer delivers the preceding submission's allocation bars.
        assert_eq!(out.metrics.rdg.gantt.is_empty(), i < 27);
        if let Some(history) = timeline {
            assert_eq!(history.samples.len(), i + 1);
            assert_eq!(history.rdg.gantt.len(), out.metrics.rdg.gantt.len());
            assert_eq!(
                history.rdg.executed_passes,
                out.metrics.rdg.executed_passes as u32
            );
        }
        if i >= 26 {
            assert!(view.chunks.is_empty());
            assert!(view.selected_details.is_empty());
            continue;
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
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and the afterlight scene assets"]
fn gi_history_reduces_stationary_noise_without_taa() -> Result<()> {
    use engine_render_core::{DenoiseMode, DirectMode, ParticleMode, RenderOptions, SurfaceMode};
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        size: [642, 362], // include partially covered probe tiles
        render: RenderOptions {
            particles: ParticleMode::Off,
            direct: DirectMode::Clustered,
            reflections: SurfaceMode::Off,
            denoise: DenoiseMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    engine.render_config.enable_taa = false;
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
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
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(previous.as_chunks::<4>().0)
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
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        size: [641, 359],
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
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
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        validation: engine_runtime::ResourceValidation::capture(),
        size: [480, 270],
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    engine.render_config.enable_taa = false;
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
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
    let image = |value, size| {
        TextureAsset::new(
            "swap",
            size,
            size,
            true,
            [value, value, value, 255].repeat((size * size) as usize),
        )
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
