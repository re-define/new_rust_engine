use crate::{
    camera::{jitter, make_camera},
    packages::{self, StudioScene},
    studio_session::StudioSession,
};
use anyhow::Result;
use engine_runtime::{
    EngineRuntime, FrameInput, InputEvent, PreparedSurface, SceneSwitchError, SwapchainConfig,
    camera::CameraController,
    scene::SceneClock,
    telemetry::{create_ui_bridge, input_keys},
};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

fn init_scene_runtime_recoverable(
    scene: &StudioScene,
    assets_root: &Path,
    run: &packages::StudioRun,
    surface: PreparedSurface,
    size: [u32; 2],
    npcs: usize,
) -> std::result::Result<(EngineRuntime, SceneClock, CameraController), SceneSwitchError> {
    let mut cfg = packages::config(assets_root, run);
    cfg.width = size[0].max(16);
    cfg.height = size[1].max(16);
    let (mut engine, clock) =
        engine_runtime::load_scene_with_surface(scene, cfg, surface, assets_root, npcs)?;
    run.set_clock(&mut engine);
    engine.studio.viewport_extent = size;
    let (init_eye, init_target) = scene.sample_camera(0.0);
    if let Err(error) =
        crate::camera::prime_view(&mut engine.world, scene.camera(), (init_eye, init_target), size)
    {
        let surface = engine.into_prepared_surface().ok().map(Box::new);
        return Err(SceneSwitchError { error, surface });
    }
    println!(
        "[Studio] Interactive Vulkan 1.3 Swapchain active | GPU: {} | Scene: {} | Entities: {} | NPCs: {} (F: Camera | P: Pause | N: Step | 1-8/V: Debug View [{}])",
        engine.render_thread.device_name,
        scene.label(),
        engine.world.last_streaming_stats.total_entities,
        engine.agent_ids().len(),
        engine.render_config.debug_view.label(),
    );
    let controller = CameraController::new((init_eye, init_target), scene.camera().fly_speed);
    Ok((engine, clock, controller))
}

fn init_scene_runtime(
    scene: &StudioScene,
    assets_root: &Path,
    run: &packages::StudioRun,
    surface: PreparedSurface,
    size: [u32; 2],
    npcs: usize,
) -> Result<(EngineRuntime, SceneClock, CameraController)> {
    init_scene_runtime_recoverable(scene, assets_root, run, surface, size, npcs)
        .map_err(|err| err.error)
}

pub(super) fn run_interactive_studio(
    initial_scene: StudioScene,
    scenes_root: PathBuf,
    assets_root: PathBuf,
    run: packages::StudioRun,
) -> Result<()> {
    let ui_options = engine_ui::StudioLaunchOptions {
        auto_close_after_frames: run.ui.auto_close_after_frames,
        initial_tab: match run.ui.initial_tab {
            "assets" => engine_ui::PanelId::ASSETS,
            "controls" => engine_ui::PanelId::CONTROLS,
            "environment" => engine_ui::PanelId::ENVIRONMENT,
            "gpu" => engine_ui::PanelId::GPU,
            "timeline" => engine_ui::PanelId::TIMELINE,
            _ => engine_ui::PanelId::CHUNKS,
        },
    };
    let initial_npcs = run.npcs;
    let (ui_bridge, mut engine_bridge) = create_ui_bridge();
    let (surf_tx, surf_rx) = crossbeam_channel::bounded::<Result<PreparedSurface>>(1);
    let surface_cfg = packages::config(&assets_root, &run);

    // Spawn Game Thread waiting for the UI thread to create the platform Vulkan surface & swapchain safely, then presenting live!
    let (stop, stopping) = crossbeam_channel::bounded::<()>(1);
    let game = std::thread::Builder::new()
        .name("engine-game-thread".into())
        .spawn(move || {
            let Ok(prepared) = (crossbeam_channel::select! {
                recv(surf_rx) -> h => h,
                recv(stopping) -> _ => return,
            }) else {
                return;
            };
            let surface = match prepared {
                Ok(surface) => surface,
                Err(e) => {
                    eprintln!("Surface initialization failed: {e:#}");
                    return;
                }
            };
            let (mut engine, mut clock, mut controller) = match init_scene_runtime(
                &initial_scene,
                &assets_root,
                &run,
                surface,
                run.size,
                initial_npcs,
            ) {
                Ok(result) => result,
                Err(e) => {
                    eprintln!("Scene initialization failed: {e:#}");
                    return;
                }
            };
            let mut session = match StudioSession::new(
                initial_scene,
                scenes_root,
                assets_root.clone(),
                std::sync::Arc::clone(&engine.assets),
            ) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("StudioSession initialization failed: {e:#}");
                    return;
                }
            };
            session.refresh_snapshot(&mut engine);

            let mut paused = false;
            let mut previous = None;
            let mut last_view = session.active_scene.sample_camera(0.0);

            loop {
                if stopping.try_recv().is_ok() {
                    break;
                }
                let mut pending_switch: Option<StudioScene> = None;
                let keep_running = engine.drain_ui_commands_with(&mut engine_bridge, |rt, cmd| {
                    if let Some(next_scene) = session.handle_command(
                        cmd,
                        rt,
                        last_view.0.to_array(),
                        last_view.1.to_array(),
                    ) {
                        pending_switch = Some(next_scene);
                    }
                });
                if !keep_running {
                    break;
                }

                // Publish any freshly completed sub-window preview frames without blocking.
                let mut latest_preview = None;
                while let Ok(frame) = session.preview.rx.try_recv() {
                    latest_preview = Some(frame);
                }
                if let Some(frame) = latest_preview {
                    *engine_bridge.preview_tx.write_slot_mut() = frame;
                    engine_bridge.preview_tx.publish();
                }

                // Transactional hot-switch to another scene project folder reusing the live Vulkan swapchain.
                // If loading the target scene fails (e.g. missing asset or invalid manifest), recover the
                // live swapchain, roll back to the previous scene, and surface the error in Studio UI.
                if let Some(next_scene) = pending_switch {
                    let live_size = if engine.studio.viewport_extent[0] > 0
                        && engine.studio.viewport_extent[1] > 0
                    {
                        engine.studio.viewport_extent
                    } else {
                        run.size
                    };
                    let next_label = next_scene.label().to_owned();
                    let next_npcs = next_scene.default_npcs();
                    match engine.into_prepared_surface() {
                        Ok(surface) => {
                            match init_scene_runtime_recoverable(
                                &next_scene,
                                &assets_root,
                                &run,
                                surface,
                                live_size,
                                next_npcs,
                            ) {
                                Ok((next_engine, next_clock, next_ctrl)) => {
                                    engine = next_engine;
                                    clock = next_clock;
                                    controller = next_ctrl;
                                    paused = false;
                                    previous = None;
                                    session.set_active_scene(
                                        next_scene,
                                        &mut engine,
                                        format!("Loaded scene '{next_label}'"),
                                    );
                                    *engine_bridge.preview_tx.write_slot_mut() = None;
                                    engine_bridge.preview_tx.publish();
                                }
                                Err(SceneSwitchError {
                                    error: switch_err,
                                    surface: Some(recovered_surface),
                                }) => {
                                    eprintln!(
                                        "[Studio] Scene switch to '{next_label}' failed; rolling back to '{}': {switch_err:#}",
                                        session.active_scene.label()
                                    );
                                    let prev_npcs = session.active_scene.default_npcs();
                                    match init_scene_runtime(
                                        &session.active_scene,
                                        &assets_root,
                                        &run,
                                        *recovered_surface,
                                        live_size,
                                        prev_npcs,
                                    ) {
                                        Ok((prev_engine, prev_clock, prev_ctrl)) => {
                                            engine = prev_engine;
                                            clock = prev_clock;
                                            controller = prev_ctrl;
                                            previous = None;
                                            session.preview.set_context(
                                                std::sync::Arc::clone(&engine.assets),
                                                Some(assets_root.join("baked_dag")),
                                            );
                                            session.set_error(
                                                format!("Scene '{next_label}' failed to load: {switch_err:#}"),
                                                &mut engine,
                                            );
                                            *engine_bridge.preview_tx.write_slot_mut() = None;
                                            engine_bridge.preview_tx.publish();
                                        }
                                        Err(rollback_err) => {
                                            eprintln!("Scene rollback also failed: {rollback_err:#}");
                                            return;
                                        }
                                    }
                                }
                                Err(SceneSwitchError {
                                    error: switch_err,
                                    surface: None,
                                }) => {
                                    eprintln!("Hot scene switch failed (surface unrecoverable): {switch_err:#}");
                                    return;
                                }
                            }
                        }
                        Err(e) => {
                            eprintln!("Swapchain recovery for scene switch failed: {e:#}");
                            return;
                        }
                    }
                }

                let now = Instant::now();
                let elapsed = previous
                    .replace(now)
                    .map_or(FrameInput::BENCHMARK.game_s(), |last| {
                        now.duration_since(last).as_secs_f64()
                    });
                let mut single_step = false;
                for event in engine_bridge.input_rx.try_iter() {
                    match event {
                        InputEvent::KeyState {
                            code: input_keys::KEY_PAUSE,
                            pressed: true,
                        } => paused = !paused,
                        InputEvent::KeyState {
                            code: input_keys::KEY_STEP,
                            pressed: true,
                        } => {
                            paused = true;
                            single_step = true;
                        }
                        other => controller.route_input(
                            other,
                            engine.world.resource_mut::<engine_runtime::SceneControls>(),
                        ),
                    }
                }
                let input = if single_step {
                    FrameInput::SINGLE_STEP
                } else {
                    FrameInput::interactive(elapsed, if paused { 0. } else { 1. })
                };
                let scene_ref = &session.active_scene;
                let view = controller.step(input.view_dt(), scene_ref.camera().tour_seconds, |t| {
                    engine_harness::camera::scene_view(scene_ref, &engine, t)
                });
                last_view = view;
                engine.studio.tour_enabled = controller.touring();
                engine.studio.use_scene_camera = controller.following_scene();
                engine.studio.camera_fly_speed = controller.speed();

                let mut cel = clock.publish_daylight(
                    &mut engine.sim.world,
                    engine.studio.hour_override,
                    engine.studio.day_cycle_enabled,
                    input,
                );
                if let Some(wind) = engine.studio.wind_override {
                    cel.wind_strength = wind;
                }
                let live_size = if engine.studio.viewport_extent[0] > 0
                    && engine.studio.viewport_extent[1] > 0
                {
                    engine.studio.viewport_extent
                } else {
                    run.size
                };
                let offset = jitter(engine.frame_time().frame_id as u32, live_size[0], live_size[1]);
                let cam = make_camera(
                    scene_ref.camera(),
                    view,
                    live_size,
                    live_size,
                    &cel,
                    offset,
                );
                if let Err(e) =
                    engine.step_frame(cam, input, false, Some(&mut engine_bridge), cel.phase)
                {
                    eprintln!("step_frame error: {e:#}");
                    break;
                }
            }
            let _ = engine.flush_gpu();
        })?;

    engine_ui::launch_gpui_studio_with_options(ui_bridge, ui_options, move |vp| {
        let prepared = match (vp.raw_window_handle(), vp.raw_display_handle()) {
            (Some(window), Some(display)) => EngineRuntime::prepare_surface(
                &surface_cfg,
                window,
                display,
                SwapchainConfig::default(),
            ),
            _ => Err(anyhow::anyhow!(
                "platform window/display handle unavailable for Vulkan swapchain"
            )),
        };
        let _ = surf_tx.send(prepared);
    });
    let _ = stop.try_send(());
    game.join()
        .map_err(|_| anyhow::anyhow!("game thread panicked"))?;
    Ok(())
}
