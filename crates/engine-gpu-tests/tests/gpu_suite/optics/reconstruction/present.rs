//! Exercise the interactive blit without displaying or focusing a window.
use super::*;
use engine_runtime::{PreparedSurface, SwapchainConfig};
use raw_window_handle::{Win32WindowHandle, WindowsDisplayHandle};
use std::{io, num::NonZeroIsize, ptr, sync::mpsc, thread};
use windows_sys::Win32::{
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};

struct StopWindow(u32);
impl Drop for StopWindow {
    fn drop(&mut self) {
        // SAFETY: the owner has created its message queue before publishing the surface.
        if unsafe { PostThreadMessageW(self.0, WM_QUIT, 0, 0) } == 0 {
            eprintln!("stop test window: {}", io::Error::last_os_error());
        }
    }
}

/// Like the interactive hosts, construct the swapchain on the HWND owner.
/// Transfer only the prepared surface. No raw window handle crosses threads.
fn window_thread(config: EngineConfig, ready: mpsc::SyncSender<(PreparedSurface, StopWindow)>) {
    // SAFETY: the current thread owns this hidden window until after the
    // game's runtime and swapchain have been released.
    unsafe {
        let module = GetModuleHandleW(ptr::null());
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            windows_sys::w!("STATIC"),
            ptr::null(),
            WS_POPUP,
            0,
            0,
            DISPLAY[0] as i32,
            DISPLAY[1] as i32,
            ptr::null_mut(),
            ptr::null_mut(),
            module,
            ptr::null(),
        );
        let mut window = Win32WindowHandle::new(
            NonZeroIsize::new(hwnd as isize).expect("create hidden test window"),
        );
        window.hinstance = NonZeroIsize::new(module as isize);
        let surface = EngineRuntime::prepare_surface(
            &config,
            window.into(),
            WindowsDisplayHandle::new().into(),
            SwapchainConfig::default(),
        )
        .expect("prepare swapchain on window owner");
        if ready
            .send((surface, StopWindow(GetCurrentThreadId())))
            .is_ok()
        {
            let mut msg = MSG::default();
            loop {
                match GetMessageW(&mut msg, ptr::null_mut(), 0, 0) {
                    0 => break,
                    -1 => panic!("window message: {}", io::Error::last_os_error()),
                    _ => {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
        assert_ne!(DestroyWindow(hwnd), 0);
    }
}

#[test]
#[ignore = "requires Win32 WSI, RTX, NGX SDK and DLLs, Vulkan and Afterlight assets"]
fn swapchain_receives_the_full_resolved_image() -> Result<()> {
    thread::scope(|scope| {
        let mut validation = None;
        let mut stop = None;
        let request = ReconstructionRequest {
            mode: Mode::RayReconstruction,
            quality: Quality::Quality,
        };
        let (mut engine, mut cam, phase) = view_with(render_ngx::create, request, |cfg| {
            let (tx, rx) = mpsc::sync_channel(1);
            let config = cfg.clone();
            validation = Some(cfg.validation.clone());
            scope.spawn(move || window_thread(config, tx));
            let (surface, signal) = rx.recv()?;
            stop = Some(signal);
            EngineRuntime::new_with_prepared_surface(cfg, surface)
        })?;
        assert_eq!(engine.reconstruction.name(), Some("DlssRayReconstruction"));
        assert_ne!(engine.reconstruction.input, DISPLAY);
        engine.render_config.capture_graph = false;
        for i in 0..8 {
            cam.jitter_ndc = jitter(i, DISPLAY[0], DISPLAY[1]);
            let readback = i >= 4;
            let out = engine.step_frame(cam.clone(), FrameInput::WARMUP, readback, None, phase)?;
            if readback {
                assert_eq!(out.metrics.rhi.present_source, Some(DISPLAY));
                assert_eq!(
                    out.rgba8.unwrap().len(),
                    (DISPLAY[0] * DISPLAY[1] * 4) as usize
                );
            }
        }
        engine.flush_gpu()?;
        assert_eq!(engine.reconstruction.evaluations(), 8);
        drop(engine);
        drop(stop);
        validation.unwrap().finish()
    })
}
