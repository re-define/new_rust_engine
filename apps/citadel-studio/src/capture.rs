use crate::packages::StudioScene;
use crate::video;
use crate::{
    camera::{jitter, make_camera},
    packages,
};
use anyhow::Result;
use std::path::Path;
use std::time::Instant;

pub(super) fn run_flicker_audit(
    scene: StudioScene,
    assets_root: &Path,
    out_dir: &Path,
    run: packages::StudioRun,
) -> Result<()> {
    let [width, height] = run.size;
    std::fs::create_dir_all(out_dir)?;
    let (mut engine, mut light_rig) = packages::load_offscreen(&scene, assets_root, run)?;
    engine.synchronous_streaming = true;
    light_rig.cycle_seconds = 323.0;
    let dt = 1.0 / 30.0;

    // Match the first shot without advancing the simulation. The first
    // control measures sampling noise alone, the second adds camera jitter.
    let controls = light_rig
        .audit_shots
        .first()
        .into_iter()
        .flat_map(|&(_, progress, _)| {
            [
                ("held_no_jitter", progress, false, true, false),
                ("held_jitter", progress, false, true, true),
            ]
        });
    for (label, progress, moving_sun, held, add_jitter) in light_rig
        .audit_shots
        .iter()
        .map(|&(name, t, moving)| (name, t, moving, false, true))
        .chain(controls)
    {
        let dt = if held { 0.0 } else { dt };
        engine.day_cycle_enabled = moving_sun;
        let (eye, target) = scene.sample_camera(progress);
        let _ = engine.world.update_streaming(eye)?;
        for _ in 0..if held { 32 } else { 8 } {
            let cel = light_rig.update_day_night(
                &mut engine.world,
                engine.hour_override,
                engine.day_cycle_enabled,
                if moving_sun { dt } else { 0.0 },
            );
            let cam = make_camera(
                scene.camera(),
                (eye, target),
                [width, height],
                [width, height],
                engine.elapsed_s,
                &cel,
                [0.0, 0.0],
            );
            let _ = engine.step_frame(cam, dt, false, None, cel.phase)?;
        }

        let mut frames: Vec<Vec<u8>> = Vec::new();
        for f in 0..16u32 {
            let cel = light_rig.update_day_night(
                &mut engine.world,
                engine.hour_override,
                engine.day_cycle_enabled,
                if moving_sun { dt } else { 0.0 },
            );
            let offset = if add_jitter {
                jitter(f, width, height)
            } else {
                [0.; 2]
            };
            let cam = make_camera(
                scene.camera(),
                (eye, target),
                [width, height],
                [width, height],
                engine.elapsed_s,
                &cel,
                offset,
            );
            let out = engine.step_frame(cam, dt, true, None, cel.phase)?;
            let gs = out.metrics.gpu_stream;
            if f == 5 || f == 10 || f == 15 {
                let cands_est =
                    gs.tri_clusters_pass1 + gs.tri_clusters_hiz_culled + gs.voxel_clusters_visible;
                println!(
                    "[{label}] f={f:2} | hour={:.4} | VSM req={} hit={} dirty={} pool={} | BVH={} Grp={} Cand~={} SWBr={} HWBr={} ShBr={}",
                    cel.hour,
                    gs.vsm_pages_requested,
                    gs.vsm_cache_hits,
                    gs.vsm_dirty_updates,
                    gs.vsm_pool_used,
                    gs.bvh_nodes_visited,
                    gs.dag_groups_selected,
                    cands_est,
                    gs.soft_bricks_rendered,
                    gs.voxel_bricks_rendered,
                    gs.shadow_bricks,
                );
            }
            frames.push(out.rgba8.unwrap());
        }

        let npix = (width * height) as usize;
        let mut heat = vec![0u8; npix * 4];
        let mut max_osc_pix = 0usize;
        let mut severe_osc_pix = 0usize;
        let mut max_jump = 0.0f32;
        for p in 0..npix {
            let mut osc_peak = 0.0f32;
            let mut prev_l = 0.0f32;
            let mut prev_dl = 0.0f32;
            for (fi, fr) in frames.iter().enumerate() {
                let i4 = p * 4;
                let l = 0.2126 * fr[i4] as f32
                    + 0.7152 * fr[i4 + 1] as f32
                    + 0.0722 * fr[i4 + 2] as f32;
                if fi >= 1 {
                    let dl = l - prev_l;
                    if fi >= 2 && dl * prev_dl < 0.0 {
                        let amp = dl.abs().min(prev_dl.abs());
                        osc_peak = osc_peak.max(amp);
                    }
                    prev_dl = dl;
                }
                prev_l = l;
            }
            if osc_peak > 8.0 {
                max_osc_pix += 1;
            }
            if osc_peak > 22.0 {
                severe_osc_pix += 1;
            }
            max_jump = max_jump.max(osc_peak);
            let i4 = p * 4;
            // Background dim grayscale of reference frame + bright RED/YELLOW overlay for oscillating pixels!
            let base = (prev_l * 0.25) as u8;
            if osc_peak > 6.0 {
                let amp = (osc_peak * 6.0).min(255.0) as u8;
                heat[i4] = 255;
                heat[i4 + 1] = amp.saturating_sub(80);
                heat[i4 + 2] = 0;
                heat[i4 + 3] = 255;
            } else {
                heat[i4] = base;
                heat[i4 + 1] = base;
                heat[i4 + 2] = base;
                heat[i4 + 3] = 255;
            }
        }
        println!(
            "==> [{label}] Oscillating >8/255: {:.2}% ({max_osc_pix} px) | Severe >22/255: {:.2}% ({severe_osc_pix} px) | Peak osc: {max_jump:.1}/255",
            max_osc_pix as f64 * 100.0 / npix as f64,
            severe_osc_pix as f64 * 100.0 / npix as f64,
        );
        image::RgbaImage::from_raw(width, height, heat)
            .unwrap()
            .save(out_dir.join(format!("heatmap_{label}.png")))?;
        image::RgbaImage::from_raw(width, height, frames[8].clone())
            .unwrap()
            .save(out_dir.join(format!("frame8_{label}.png")))?;
        image::RgbaImage::from_raw(width, height, frames[9].clone())
            .unwrap()
            .save(out_dir.join(format!("frame9_{label}.png")))?;
    }
    Ok(())
}

pub(super) fn run_video_capture(
    scene: StudioScene,
    assets_root: &Path,
    out_mp4: &Path,
    keyframes_dir: Option<&Path>,
    run: packages::StudioRun,
    timing: crate::cli::Timing,
) -> Result<()> {
    let [width, height] = run.size;
    let npcs = run.npcs;
    let crate::cli::Timing { fps, seconds } = timing;
    let t_boot = Instant::now();
    println!("=== NewRustEngine Video Recorder ({}) ===", scene.label());
    println!("Assets:  {}", assets_root.display());
    println!(
        "Output:  {} ({width}x{height} @ {fps} fps, {seconds:.1}s, {npcs} UAF NPCs)",
        out_mp4.display()
    );

    let (mut engine, mut light_rig) = packages::load_offscreen(&scene, assets_root, run)?;
    let _ = engine.world.update_streaming(scene.sample_camera(0.0).0)?;
    engine.synchronous_streaming = true;
    light_rig.apply_video_duration(seconds);
    println!(
        "Built {} in {:.2}s | GPU: {} | Entities: {} | 64KiB Blocks: {}/{}",
        scene.label(),
        t_boot.elapsed().as_secs_f32(),
        engine.render_thread.device_name,
        engine.world.last_streaming_stats.total_entities,
        engine.world.arena().used_blocks_count(),
        engine.world.arena().total_blocks(),
    );

    if let Some(dir) = keyframes_dir {
        std::fs::create_dir_all(dir)?;
    }

    let total_frames = ((seconds * fps as f32).round() as u32).max(1);
    let dt = 1.0 / (fps as f32);
    let mut recorder = video::Mp4VideoRecorder::new(width, height, fps, 22_000_000)?;

    // Streaming-convergence warm-up (UE Movie Render Queue "warm-up frames + flush streaming"):
    // hold the first shot until TAA history settles AND both on-demand pipelines (NDAG v10 geometry
    // pages + BC7/BC5 SVT tiles) stop making progress, so recorded frame 0 never shows cold-cache
    // coarse root clusters. Bounded by `MAX_WARMUP_FRAMES` for working sets larger than the pools.
    const MIN_WARMUP_FRAMES: u32 = 4;
    const MAX_WARMUP_FRAMES: u32 = 300;
    const QUIESCENT_FRAMES: u32 = 3;
    let t_warm = Instant::now();
    let mut quiescent = 0u32;
    let mut warm_frames = 0u32;
    while warm_frames < MAX_WARMUP_FRAMES {
        let cel = light_rig.update_day_night(
            &mut engine.world,
            engine.hour_override,
            engine.day_cycle_enabled,
            0.0,
        );
        let (eye, target) = scene.sample_camera(0.0);
        let cam = make_camera(
            scene.camera(),
            (eye, target),
            [width, height],
            [width, height],
            warm_frames as f32 * dt,
            &cel,
            [0.0, 0.0],
        );
        // Let uploads converge without consuming the first seconds of simulation.
        let outcome = engine.step_frame(cam, 0.0, false, None, cel.phase)?;
        warm_frames += 1;
        let gs = outcome.metrics.gpu_stream;
        let streaming_idle = gs.geom_pages_uploaded_this_frame == 0
            && gs.geom_io_pending == 0
            && gs.svt_tiles_uploaded_this_frame == 0;
        quiescent = if streaming_idle { quiescent + 1 } else { 0 };
        if warm_frames >= MIN_WARMUP_FRAMES && quiescent >= QUIESCENT_FRAMES {
            break;
        }
    }
    println!(
        "Streaming warm-up: {} frames in {:.2}s ({})",
        warm_frames,
        t_warm.elapsed().as_secs_f32(),
        if quiescent >= QUIESCENT_FRAMES {
            "converged"
        } else {
            "pool-bound, capped"
        },
    );

    let mut total_gt = 0.0f32;
    let mut total_rt = 0.0f32;
    let mut total_rhi = 0.0f32;
    let mut total_tris = 0u64;
    let mut total_migrations = 0u64;
    let mut total_chunks_loaded = 0u64;
    let mut total_chunks_unloaded = 0u64;
    let mut total_contacts = 0u64;
    let mut prev_luma: Option<f64> = None;
    let mut prev_shadow_band: Option<f64> = None;
    let mut max_luma_jump = 0.0f64;
    let mut max_luma_jump_frame = 0u32;
    let mut max_dark_jump = 0.0f64;
    let mut max_dark_jump_frame = 0u32;
    let mut luma_spikes = 0u32;
    let mut sum_luma_delta = 0.0f64;
    let t_rec = Instant::now();

    for f in 0..total_frames {
        let progress = f as f32 / (total_frames.saturating_sub(1).max(1) as f32);
        let cel = light_rig.update_day_night(
            &mut engine.world,
            engine.hour_override,
            engine.day_cycle_enabled,
            dt,
        );
        let (eye, target) = scene.sample_camera(progress);
        let offset = jitter(f, width, height);

        let cam = make_camera(
            scene.camera(),
            (eye, target),
            [width, height],
            [width, height],
            engine.elapsed_s,
            &cel,
            offset,
        );
        let outcome = engine.step_frame(cam, dt, true, None, cel.phase)?;

        total_gt += outcome.gt_ms;
        total_rt += outcome.metrics.rt_ms;
        total_rhi += outcome.metrics.rhi.last_submit_ms;
        total_tris += outcome.metrics.triangles_drawn;
        total_contacts += outcome.contacts_this_frame as u64;
        total_migrations += engine.world.last_streaming_stats.migrations_this_frame as u64;
        total_chunks_loaded += engine.world.last_streaming_stats.chunks_loaded_this_frame as u64;
        total_chunks_unloaded +=
            engine.world.last_streaming_stats.chunks_unloaded_this_frame as u64;

        let rgba = outcome.rgba8.expect("readback RGBA8 frame");

        // Measure frame-to-frame temporal lighting & shadow stability directly on rendered RGBA8 pixels!
        let mut luma_sum = 0.0f64;
        let mut dark_count = 0u64;
        let mut samples = 0u64;
        for px in rgba.chunks_exact(4).step_by(17) {
            let y = 0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64;
            luma_sum += y;
            if y < 64.0 {
                dark_count += 1;
            }
            samples += 1;
        }
        let mean_luma = luma_sum / samples.max(1) as f64;
        let dark_frac = (dark_count as f64 * 100.0) / samples.max(1) as f64;
        if let (Some(pl), Some(pd)) = (prev_luma, prev_shadow_band) {
            let dl = (mean_luma - pl).abs();
            let dd = (dark_frac - pd).abs();
            sum_luma_delta += dl;
            if dl > max_luma_jump {
                max_luma_jump = dl;
                max_luma_jump_frame = f;
            }
            if dd > max_dark_jump {
                max_dark_jump = dd;
                max_dark_jump_frame = f;
            }
            if dl > 2.5 || dd > 1.8 {
                luma_spikes += 1;
                println!(
                    "  [TEMPORAL WARN] Frame {:4}: dLuma={:.2} ({:.1}->{:.1}), dShadowFrac={:.2}% ({:.1}%->{:.1}%)",
                    f, dl, pl, mean_luma, dd, pd, dark_frac
                );
            }
        }
        prev_luma = Some(mean_luma);
        prev_shadow_band = Some(dark_frac);

        recorder.push_rgba8_frame(&rgba)?;

        // Save 7 representative keyframe PNGs across the tour for visual QA
        if let Some(dir) = keyframes_dir {
            let shot_step = (total_frames / 6).max(1);
            if f % shot_step == 0 || f + 1 == total_frames {
                let img =
                    image::RgbaImage::from_raw(width, height, rgba).expect("valid RGBA image");
                img.save(dir.join(format!("shot_{:04}.png", f)))?;
            }
        }

        if f % 45 == 0 || f + 1 == total_frames {
            let st = engine.world.last_streaming_stats;
            println!(
                "Frame {:4}/{:4} ({:5.1}%) | {:05.2}h ({:<12}) | GT {:4.1} RT {:4.1} RHI {:4.1}ms | {:.2}M tris | Chunks A:{} D:{} P:{} U:{} | Ent {} (Skel:{} Vox:{})",
                f + 1,
                total_frames,
                progress * 100.0,
                cel.hour,
                cel.phase,
                outcome.gt_ms,
                outcome.metrics.rt_ms,
                outcome.metrics.rhi.last_submit_ms,
                outcome.metrics.triangles_drawn as f64 / 1e6,
                st.active_chunks,
                st.dormant_chunks,
                st.proxy_chunks,
                st.unloaded_blueprints,
                st.total_entities,
                outcome.metrics.skeletal_foliage_entities,
                outcome.metrics.voxel_foliage_entities,
            );
        }
    }

    let (encoded_frames, mp4_bytes) = recorder.finish(out_mp4)?;
    let wall_s = t_rec.elapsed().as_secs_f32();
    let n = total_frames as f32;
    println!("=== Capture Complete ===");
    println!(
        "Saved {} ({:.2} MiB, {} frames @ {} fps) in {:.2}s",
        out_mp4.display(),
        mp4_bytes as f64 / (1024.0 * 1024.0),
        encoded_frames,
        fps,
        wall_s
    );
    println!(
        "Avg Timings: GT {:.2} ms | RT {:.2} ms | RHI {:.2} ms | Avg {:.2}M tris/frame",
        total_gt / n,
        total_rt / n,
        total_rhi / n,
        (total_tris as f64 / n as f64) / 1e6
    );
    println!(
        "Live World Activity: {} Cross-Chunk Migrations | {} Chunk Upgrades / {} Downgrades | {} Physics Contacts",
        total_migrations, total_chunks_loaded, total_chunks_unloaded, total_contacts
    );
    println!(
        "Temporal Stability : Avg dLuma {:.3}/255 | Max dLuma {:.2}/255 (f={}) | Max dShadowFrac {:.2}% (f={}) | Spikes: {}",
        sum_luma_delta / (total_frames.saturating_sub(1).max(1) as f64),
        max_luma_jump,
        max_luma_jump_frame,
        max_dark_jump,
        max_dark_jump_frame,
        luma_spikes
    );
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and the highpass scene assets"]
fn gi_history_reduces_stationary_noise_without_taa() -> Result<()> {
    use engine_render_core::{
        DenoiseMode,
        modules::{ParticleMode, RenderOptions},
    };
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
    let (mut engine, mut lights) = packages::load_offscreen(&scene, &root.join("assets"), run)?;
    engine.synchronous_streaming = true;
    engine.render_config.enable_taa = false;
    let cel = lights.update_day_night(&mut engine.world, engine.hour_override, false, 0.);
    let cam = make_camera(
        scene.camera(),
        scene.sample_camera(0.),
        run.size,
        run.size,
        0.,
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
            let out = engine.step_frame(cam.clone(), 0., frame >= 16, None, cel.phase)?;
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
    let (mut engine, mut lights) = packages::load_offscreen(&scene, &root.join("assets"), run)?;
    let cel = lights.update_day_night(&mut engine.world, engine.hour_override, false, 0.);
    let cam = make_camera(
        scene.camera(),
        scene.sample_camera(0.),
        run.size,
        run.size,
        0.,
        &cel,
        [0.; 2],
    );
    let world_graph = engine.world_system_graph()?;
    assert!(world_graph.nodes.iter().any(|n| n.name == "PendulumCables"));
    let actor = engine.npcs()[0].entity;
    let mut events = [0usize; 6];
    let mut max_joints = 0;
    let mut refits = 0;
    for i in 0..365 {
        let out = engine.step_frame(cam.clone(), 1. / 30., i == 364, None, cel.phase)?;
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
        engine.step_frame(cam.clone(), 1. / 30., false, None, cel.phase)?;
    }
    let blocked: Vec<_> = engine
        .npcs()
        .iter()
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
            engine.step_frame(view.clone(), 1. / 60., false, None, cel.phase)?;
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
        assert_eq!(engine.npcs().len(), 36);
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
        engine.step_frame(cam.clone(), 1. / 60., false, None, cel.phase)?;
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
    use engine_render_core::modules::{RenderOptions, ShadowMode};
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
    let (mut engine, mut lights) = packages::load_offscreen(&scene, &root.join("assets"), run)?;
    engine.synchronous_streaming = true;
    let cel = lights.update_day_night(&mut engine.world, engine.hour_override, false, 0.);
    let cam = make_camera(
        scene.camera(),
        scene.sample_camera(0.32),
        run.size,
        run.size,
        0.,
        &cel,
        [0.; 2],
    );
    let mut step = |limit| -> Result<_> {
        engine.render_config.page_budgets.shadow_job_limit = limit;
        Ok(engine
            .step_frame(cam.clone(), 0., true, None, cel.phase)?
            .metrics
            .gpu_stream)
    };
    // Warm up the static depth cache. Measure the split instead of hardcoding
    // asset-dependent cluster counts. Feedback arrives after frame retirement.
    let mut stats = step(u32::MAX)?;
    for _ in 0..32 {
        stats = step(u32::MAX)?;
    }
    let [nb, fb, nt, ft] = stats.shadow_jobs;
    let limit = nb.max(nt).midpoint(fb.max(ft));
    let mut isolated = false;
    for _ in 0..12 {
        let s = step(limit)?;
        if !s.shadow_retried {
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
        stats = step(1)?;
    }
    assert!(stats.shadow_jobs_dropped[2] > 0 && stats.shadow_jobs_dropped[3] > 0);
    assert_eq!(
        (stats.shadow_near_clusters, stats.shadow_far_clusters),
        (0, 0)
    );
    // A static receiver can have a zero-length near queue once the
    // missing pages have been redrawn. Check the redraw and reuse separately.
    let mut rebuilt = false;
    for _ in 0..12 {
        stats = step(u32::MAX)?;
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
