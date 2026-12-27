use crate::{
    camera::{jitter, make_camera},
    packages::{self, StudioScene},
};
use anyhow::Result;
use engine_runtime::{
    EngineRuntime, FrameInput, InputEvent, PreparedSurface, SwapchainConfig,
    camera::CameraController,
    telemetry::{create_ui_bridge, input_keys},
};
use std::{path::PathBuf, time::Instant};

pub(super) fn run_interactive_studio(
    scene: StudioScene,
    assets_root: PathBuf,
    run: packages::StudioRun,
) -> Result<()> {
    let ui_options = engine_ui::StudioLaunchOptions {
        auto_close_after_frames: run.ui.auto_close_after_frames,
        initial_tab: match run.ui.initial_tab {
            "controls" => engine_ui::PanelId::CONTROLS,
            "environment" => engine_ui::PanelId::ENVIRONMENT,
            "gpu" => engine_ui::PanelId::GPU,
            "timeline" => engine_ui::PanelId::TIMELINE,
            _ => engine_ui::PanelId::CHUNKS,
        },
    };
    let npcs = run.npcs;
    let (ui_bridge, mut engine_bridge) = create_ui_bridge();
    let (surf_tx, surf_rx) = crossbeam_channel::bounded::<Result<PreparedSurface>>(1);
    let surface_cfg = packages::config(&assets_root, &run);

    // Spawn Game Thread waiting for the UI thread to create the platform Vulkan surface & swapchain safely, then presenting live!
    let (stop, stopping) = crossbeam_channel::bounded::<()>(1);
    let game=std::thread::Builder::new()
        .name("engine-game-thread".into())
        .spawn(move || {
            let Ok(prepared) = (crossbeam_channel::select!{
                recv(surf_rx)->h=>h,
                recv(stopping)->_=>return,
            }) else {return};
            let surface = match prepared {
                Ok(surface) => surface,
                Err(e) => {
                    eprintln!("Surface initialization failed: {e:#}");
                    return;
                }
            };
            let (mut engine, mut clock) = match engine_runtime::load_scene(
                &scene,
                packages::config(&assets_root, &run),
                &assets_root,
                npcs,
                |cfg| EngineRuntime::new_with_prepared_surface(cfg, surface),
            ) {
                Ok(result) => result,
                Err(e) => {
                    eprintln!("Scene initialization failed: {e:#}");
                    return;
                }
            };
            run.set_clock(&mut engine);
            let (init_eye, init_target) = scene.sample_camera(0.0);
            if let Err(e) = crate::camera::prime_view(&mut engine.world, scene.camera(), (init_eye, init_target), run.size) {
                eprintln!("Initial world streaming failed: {e:#}");
                return;
            }
            println!(
                "[Studio] Interactive Vulkan 1.3 Swapchain active | GPU: {} | Scene: {} | Entities: {} | NPCs: {} (F: Camera | P: Pause | N: Step | 1-8/V: Debug View [{}])",
                engine.render_thread.device_name,
                scene.label(),
                engine.world.last_streaming_stats.total_entities,
                engine.agent_ids().len(),
                engine.render_config.debug_view.label(),
            );
            let mut controller = CameraController::new((init_eye, init_target), scene.camera().fly_speed);
            let mut paused = false;
            let mut previous = None;
            while stopping.try_recv().is_err() && engine.drain_ui_commands(&mut engine_bridge) {
                let now = Instant::now();
                let elapsed = previous.replace(now)
                    .map_or(FrameInput::BENCHMARK.game_s(), |last| now.duration_since(last).as_secs_f64());
                let mut single_step = false;
                for event in engine_bridge.input_rx.try_iter() {
                    match event {
                        InputEvent::KeyState { code: input_keys::KEY_PAUSE, pressed: true } => paused = !paused,
                        InputEvent::KeyState { code: input_keys::KEY_STEP, pressed: true } => {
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
                let view = controller.step(input.view_dt(), scene.camera().tour_seconds, |t| {
                    engine_harness::camera::scene_view(&scene, &engine, t)
                });
                engine.studio.tour_enabled = controller.touring();
                engine.studio.use_scene_camera = controller.following_scene();
                engine.studio.camera_fly_speed = controller.speed();

                let mut cel = clock.publish_daylight(
                    &mut engine.sim.world, engine.studio.hour_override, engine.studio.day_cycle_enabled, input,
                );
                if let Some(wind) = engine.studio.wind_override {
                    cel.wind_strength = wind;
                }
                let live_size = if engine.studio.viewport_extent[0] > 0 && engine.studio.viewport_extent[1] > 0 {
                    engine.studio.viewport_extent
                } else {
                    run.size
                };
                let offset = jitter(engine.frame_time().frame_id as u32, live_size[0], live_size[1]);
                let cam = make_camera(
                    scene.camera(), view, live_size, live_size, &cel, offset,
                );
                if let Err(e) = engine.step_frame(cam, input, false, Some(&mut engine_bridge), cel.phase) {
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
