//! Exercise the interactive blit without displaying or focusing a window.
use super::*;
use raw_window_handle::{Win32WindowHandle, WindowsDisplayHandle};
use std::{num::NonZeroIsize, ptr, thread};
use windows_sys::Win32::{
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};

struct StopWindow(u32);
impl Drop for StopWindow {
    fn drop(&mut self) {
        // SAFETY: the test thread retains ownership of its own message queue.
        unsafe { PostThreadMessageW(self.0, WM_QUIT, 0, 0) };
    }
}

#[test]
#[ignore = "requires Win32 WSI, RTX, NGX SDK and DLLs, Vulkan and Afterlight assets"]
fn swapchain_receives_the_full_resolved_image() -> Result<()> {
    thread::scope(|scope| {
        // Keep the HWND alive and process WSI messages while the RHI thread
        // acquires and presents. WS_VISIBLE is deliberately absent.
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || unsafe {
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
            tx.send((GetCurrentThreadId(), hwnd as isize, module as isize))
                .unwrap();
            if !hwnd.is_null() {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                DestroyWindow(hwnd);
            }
        });
        let (owner, hwnd, hinstance) = rx.recv()?;
        let _stop = StopWindow(owner);
        let mut window = Win32WindowHandle::new(
            NonZeroIsize::new(hwnd).ok_or_else(|| anyhow::anyhow!("no Win32 test surface"))?,
        );
        window.hinstance = NonZeroIsize::new(hinstance);
        let request = ReconstructionRequest {
            mode: Mode::RayReconstruction,
            quality: Quality::Quality,
        };
        let (mut engine, mut cam, phase) = view_with(render_ngx::create, request, |cfg| {
            EngineRuntime::new_with_surface(cfg, window.into(), WindowsDisplayHandle::new().into())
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
        Ok(())
    })
}
