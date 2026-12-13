use crate::{
    camera::{jitter, make_camera},
    packages::{self, StudioScene},
};
use anyhow::Result;
use engine_runtime::{EngineRuntime, camera::CameraController, telemetry::create_ui_bridge};
use std::{path::PathBuf, time::Instant};

struct SendSurfaceHandles {
    window: raw_window_handle::RawWindowHandle,
    display: raw_window_handle::RawDisplayHandle,
}
// SAFETY: On Win32, RawWindowHandle/RawDisplayHandle hold plain HWND/HINSTANCE integer handles
// transferred once from the UI thread to the Game/RHI initialization path to create VkSurfaceKHR.
unsafe impl Send for SendSurfaceHandles {}

pub(super) fn run_interactive_studio(
    scene: StudioScene,
    assets_root: PathBuf,
    run: packages::StudioRun,
) -> Result<()> {
    let [width, height] = run.size;
    let npcs = run.npcs;
    let (ui_bridge, mut engine_bridge) = create_ui_bridge();
    let (surf_tx, surf_rx) = crossbeam_channel::bounded::<SendSurfaceHandles>(1);

    // Spawn Game Thread waiting for gpui's native owned-popup Vulkan ViewportSurface HWND, then presenting live!
    std::thread::Builder::new()
        .name("engine-game-thread".into())
        .spawn(move || {
            let Ok(handles) = surf_rx.recv() else {
                return;
            };
            let (mut engine, mut light_rig) = match scene.load(
                packages::config(&assets_root,run), &assets_root, npcs,
                |cfg| EngineRuntime::new_with_surface(cfg, handles.window, handles.display),
            ) {
                Ok(result) => result,
                Err(e) => {
                    eprintln!("Scene initialization failed: {e:#}");
                    return;
                }
            };
            let (init_eye, init_target) = scene.sample_camera(0.0);
            if let Err(e) = engine.world.update_streaming(init_eye) {
                eprintln!("Initial world streaming failed: {e:#}");
                return;
            }
            println!(
                "[Studio] Interactive Vulkan 1.3 Swapchain active | GPU: {} | Scene: {} | Entities: {} | NPCs: {} (WASD+Drag Free-Fly | F: Toggle Tour)",
                engine.render_thread.device_name,
                scene.label(),
                engine.world.last_streaming_stats.total_entities,
                engine.agent_ids().len(),
            );
            let mut controller = CameraController::new((init_eye, init_target), scene.camera().fly_speed);
            let mut frame_idx = 0u32;
            let mut previous = None;
            while engine.drain_ui_commands(&mut engine_bridge) {
                let now = Instant::now();
                let dt = previous.replace(now).map_or(1.0 / 60.0, |last| {
                    now.duration_since(last).as_secs_f32().clamp(0.0001, 0.05)
                });
                for event in engine_bridge.input_rx.try_iter() {
                    controller.input(event);
                }
                let (eye, target) = controller.step(dt, scene.camera().tour_seconds, |t| scene.sample_camera(t));
                engine.tour_enabled = controller.touring();
                engine.camera_fly_speed = controller.speed();

                let cel = light_rig.update_day_night(&mut engine.world, engine.hour_override, engine.day_cycle_enabled, dt);
                let offset = jitter(frame_idx,width,height);
                frame_idx = frame_idx.wrapping_add(1);
                let cam = make_camera(scene.camera(),(eye,target),[width,height],engine.viewport_extent,
                    engine.elapsed_s,
                    &cel,
                    offset,
                );
                if let Err(e) = engine.step_frame(cam, dt, false, Some(&mut engine_bridge), cel.phase) {
                    eprintln!("step_frame error: {e:#}");
                    break;
                }
            }
            let _ = engine.flush_gpu();
        })?;

    engine_ui::launch_gpui_studio(ui_bridge, move |vp| {
        if let (Some(window), Some(display)) = (vp.raw_window_handle(), vp.raw_display_handle()) {
            let _ = surf_tx.send(SendSurfaceHandles { window, display });
        }
    });
    Ok(())
}
