use crate::{
    packages::{self, StudioScene},
    studio_session::StudioSession,
};
use anyhow::{Context, Result};
use engine_runtime::camera::{jitter, make_camera, prime_view, scene_view};
use engine_runtime::{
    EngineRuntime, FrameInput, PreparedSurface, SceneSwitchError, SwapchainConfig,
    camera::CameraController,
    scene::SceneClock,
    telemetry::{EngineBridgeEnd, create_ui_bridge},
};
mod audio;
mod controls;
use audio::SceneAudio;
use controls::ViewportControls;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

struct LiveScene {
    audio: SceneAudio,
    engine: EngineRuntime,
    clock: SceneClock,
    controller: CameraController,
    npcs: usize,
    paused: bool,
    previous: Option<Instant>,
}

impl LiveScene {
    fn open(
        scene: &StudioScene,
        assets_root: &Path,
        run: &packages::StudioRun,
        surface: PreparedSurface,
        size: [u32; 2],
        npcs: usize,
    ) -> Result<Self, SceneSwitchError> {
        let mut cfg = packages::config(assets_root, run);
        cfg.width = size[0].max(16);
        cfg.height = size[1].max(16);
        let (mut engine, clock) =
            engine_runtime::load_scene_with_surface(scene, cfg, surface, assets_root, npcs)?;
        run.set_clock(&mut engine);
        engine.studio.viewport_extent = size;
        let (init_eye, init_target) = scene.sample_camera(0.0);
        if let Err(error) = prime_view(
            &mut engine.world,
            scene.camera(),
            (init_eye, init_target),
            size,
        ) {
            return Err(engine.recover_scene_switch(error));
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

        Ok(Self {
            audio: SceneAudio::open(&engine.world),
            engine,
            clock,
            controller,
            npcs,
            paused: false,
            previous: None,
        })
    }

    fn extent(&self, run: &packages::StudioRun) -> [u32; 2] {
        let extent = self.engine.studio.viewport_extent;
        if extent.contains(&0) {
            run.size
        } else {
            extent
        }
    }

    /// Consume the current runtime exactly once. The returned state owns either
    /// the new runtime or a reconstruction of the old scene on the recovered surface.
    fn switch(
        self,
        scene: StudioScene,
        session: &mut StudioSession,
        assets: &Path,
        run: &packages::StudioRun,
    ) -> Result<Self> {
        let size = self.extent(run);
        let panel = self.engine.studio.panel;
        let hud = self.engine.studio.hud;
        let console_reply = self.engine.studio.console_reply.clone();
        drop(self.audio);
        let surface = self
            .engine
            .into_prepared_surface()
            .context("recover swapchain for scene switch")?;
        let label = scene.label().to_owned();
        let mut live = match Self::open(&scene, assets, run, surface, size, scene.default_npcs()) {
            Ok(mut next) => {
                session.set_active_scene(
                    scene,
                    &mut next.engine,
                    format!("Loaded scene '{label}'"),
                );
                Ok(next)
            }
            Err(SceneSwitchError {
                error,
                surface: Some(surface),
            }) => {
                let reason = format!("Scene '{label}' failed to load: {error:#}");
                eprintln!(
                    "[Studio] {reason}. Reloading '{}'",
                    session.active_scene.label()
                );
                let mut previous = Self::open(
                    &session.active_scene,
                    assets,
                    run,
                    *surface,
                    size,
                    self.npcs,
                )
                .map_err(|rollback| rollback.error)
                .with_context(|| format!("{reason}. Rollback also failed"))?;
                previous.paused = self.paused;
                session.set_error(reason, &mut previous.engine);
                Ok(previous)
            }
            Err(SceneSwitchError {
                error,
                surface: None,
            }) => Err(error.context(format!("unrecoverable switch to '{label}'"))),
        }?;
        live.engine.studio.panel = panel;
        live.engine.studio.hud = hud;
        live.engine.studio.console_reply = console_reply;
        Ok(live)
    }

    fn frame(
        &mut self,
        scene_ref: &StudioScene,
        run: &packages::StudioRun,
        bridge: &mut EngineBridgeEnd,
        controls: &mut ViewportControls,
    ) -> Result<()> {
        let live_size = self.extent(run);
        let Self {
            engine,
            clock,
            controller,
            previous,
            paused,
            ..
        } = self;
        let now = Instant::now();
        let elapsed = previous
            .replace(now)
            .map_or(FrameInput::BENCHMARK.game_s(), |last| {
                now.duration_since(last).as_secs_f64()
            });
        let input = controls.frame(elapsed, paused, controller, engine)?;
        let view = controller.step(input.view_dt(), scene_ref.camera().tour_seconds, |t| {
            scene_view(scene_ref, engine, t)
        });
        engine.studio.tour_enabled = controller.touring();
        engine.studio.use_scene_camera = controller.following_scene();

        let mut cel = clock.publish_daylight(
            &mut engine.sim.world,
            engine.studio.hour_override,
            engine.studio.day_cycle_enabled,
            input,
        );
        if let Some(wind) = engine.studio.wind_override {
            cel.wind_strength = wind;
        }
        let offset = jitter(
            engine.frame_time().frame_id as u32,
            live_size[0],
            live_size[1],
        );
        let cam = make_camera(scene_ref.camera(), view, live_size, live_size, &cel, offset);

        engine.step_frame(cam, input, false, Some(bridge), cel.phase)?;
        self.audio.publish(&engine.world, *paused);
        Ok(())
    }
}

struct StudioChannels {
    bridge: EngineBridgeEnd,
    controls: ViewportControls,
    stopping: crossbeam_channel::Receiver<()>,
}

fn game_loop(
    initial_scene: StudioScene,
    scenes_root: PathBuf,
    assets_root: PathBuf,
    run: packages::StudioRun,
    surface: PreparedSurface,
    channels: &mut StudioChannels,
) -> Result<()> {
    let StudioChannels {
        bridge,
        controls,
        stopping,
    } = channels;
    let mut live = LiveScene::open(
        &initial_scene,
        &assets_root,
        &run,
        surface,
        run.size,
        run.npcs,
    )
    .map_err(|err| err.error)
    .context("initialize scene")?;
    let mut session = StudioSession::new(
        initial_scene,
        scenes_root,
        assets_root.clone(),
        live.engine.assets.clone(),
    )
    .context("initialize Studio session")?;
    session.refresh_snapshot(&mut live.engine);
    let result = loop {
        if stopping.try_recv().is_ok() {
            break Ok(());
        }
        let mut pending = None;
        let keep_running = live.engine.drain_ui_commands_with(bridge, |engine, cmd| {
            match cmd.downcast::<engine_runtime::telemetry::commands::Audio>() {
                Ok(command) => live.audio.command(engine, command),
                Err(cmd) => {
                    if let Err(cmd) = controls.enqueue(cmd)
                        && let Some(scene) = session.handle_command(cmd, engine)
                    {
                        pending = Some(scene);
                    }
                }
            }
        });
        if !keep_running {
            break Ok(());
        }
        if let Some(scene) = pending {
            if let Err(error) = controls.reset_for_switch() {
                break Err(error.context("reset viewport input before scene switch"));
            }
            live = live.switch(scene, &mut session, &assets_root, &run)?;
            session.preview.set_context(live.engine.assets.clone());
            // The UI thread still receives native events while loading or restoring the scene.
            if let Err(error) = controls.reset_for_switch() {
                break Err(error.context("reset viewport input after scene switch"));
            }
        }
        if let Err(error) = session.preview.publish(bridge) {
            break Err(error);
        }
        if let Err(error) = live.frame(&session.active_scene, &run, bridge, controls) {
            break Err(error.context("render interactive frame"));
        }
    };
    match (result, live.engine.flush_gpu()) {
        (Ok(()), flush) => flush.context("flush GPU before Studio shutdown"),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(flush)) => Err(error.context(format!("GPU flush also failed: {flush:#}"))),
    }
}

pub(super) fn run_interactive_studio(
    initial_scene: StudioScene,
    scenes_root: PathBuf,
    assets_root: PathBuf,
    run: packages::StudioRun,
) -> Result<()> {
    let console_focus = Arc::new(AtomicBool::new(false));
    let (host, receiver) = engine_input::channel(
        Arc::clone(&console_focus),
        engine_input::ButtonLayout::Viewport,
    );
    let initial_tab = run
        .ui
        .initial_tab
        .map(|name| engine_ui::PanelId::parse(name).context("unregistered Studio panel"))
        .transpose()?;
    let ui_options = engine_ui::StudioLaunchOptions {
        auto_close_after_frames: run.ui.auto_close_after_frames,
        initial_tab,
        console_focus,
    };
    let (ui_bridge, engine_bridge) = create_ui_bridge();
    let (surf_tx, surf_rx) = crossbeam_channel::bounded::<Result<PreparedSurface>>(1);
    let surface_cfg = packages::config(&assets_root, &run);
    let (stop, stopping) = crossbeam_channel::bounded::<()>(1);
    let game = std::thread::Builder::new()
        .name("engine-game-thread".into())
        .spawn(move || -> Result<()> {
            // If startup failed, report the surface error even when GPUI has already quit.
            let surface = crossbeam_channel::select_biased! {
                recv(surf_rx) -> h => h.context("viewport closed before creating a surface")?.context("initialize Vulkan surface")?,
                recv(stopping) -> _ => return Ok(()),
            };
            // The bridge disconnects only after game_loop releases its runtime and Vulkan surface.
            game_loop(initial_scene, scenes_root, assets_root, run, surface, &mut StudioChannels {
                bridge: engine_bridge,
                controls: ViewportControls::new(receiver),
                stopping,
            })
        })?;

    engine_ui::launch_gpui_studio_with_options(ui_bridge, ui_options, move |vp| {
        let prepared = vp.context("open GPUI Studio window").and_then(|vp| {
            match (vp.raw_window_handle(), vp.raw_display_handle()) {
                (Some(window), Some(display)) => host
                    .attach(window)
                    .context("attach native viewport input")
                    .and_then(|()| {
                        EngineRuntime::prepare_surface(
                            &surface_cfg,
                            window,
                            display,
                            SwapchainConfig::default(),
                        )
                    }),
                _ => Err(anyhow::anyhow!(
                    "platform window/display handle unavailable for Vulkan swapchain"
                )),
            }
        });
        if surf_tx.send(prepared).is_err() {
            eprintln!("[Studio] Game thread exited before receiving the Vulkan surface");
        }
    });
    // The game thread may have exited on an engine error or UI quit command.
    let _ = stop.try_send(());
    game.join()
        .map_err(|_| anyhow::anyhow!("game thread panicked"))?
}
