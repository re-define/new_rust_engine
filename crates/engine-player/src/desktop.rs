//! The window thread owns the HWND and pumps messages until the last
//! swapchain user on the game thread exits, including during failed startup.
use anyhow::{Result, ensure};
use engine_input::InputReceiver;
use engine_runtime::{EngineConfig, EngineRuntime, PreparedSurface, SwapchainConfig};
use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
};
use std::{
    ffi::OsString,
    io,
    num::NonZeroIsize,
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use windows_sys::Win32::{
    Foundation::{HWND, RECT, WAIT_FAILED, WAIT_OBJECT_0},
    System::{Com::CoTaskMemFree, LibraryLoader::GetModuleHandleW, Threading::INFINITE},
    UI::{
        HiDpi::*,
        Input::{Ime::ImmAssociateContextEx, KeyboardAndMouse::VK_ESCAPE},
        Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
        WindowsAndMessaging::*,
    },
};

pub fn cache_dir(id: &str, explicit: Option<&Path>) -> Result<PathBuf> {
    let dir = if let Some(path) = explicit {
        path.to_owned()
    } else {
        let mut path = null_mut();
        // SAFETY: the Shell supplies a null-terminated wide string owned
        // by the COM task allocator. Copy before releasing it, also on failure.
        let root = unsafe {
            let hr = SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, null_mut(), &mut path);
            if hr < 0 || path.is_null() {
                CoTaskMemFree(path.cast());
                anyhow::bail!("cannot locate LocalAppData (HRESULT {hr:#x})");
            }
            let mut len = 0;
            while *path.add(len) != 0 {
                len += 1;
            }
            let root = OsString::from_wide(std::slice::from_raw_parts(path, len));
            CoTaskMemFree(path.cast());
            PathBuf::from(root)
        };
        root.join("NewRustEngine").join(id).join("cache")
    };
    Ok(dir)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn error_dialog(message: &str) {
    // SAFETY: both wide strings outlive the synchronous call.
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(message).as_ptr(),
            windows_sys::w!("Game error"),
            MB_OK | MB_ICONERROR,
        );
    }
}

const CLASS: *const u16 = windows_sys::w!("NewRustEngine.Player");

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
    // SAFETY: invoked by the window manager. Signal close without destroying
    // the surface from under a pending Vulkan present.
    unsafe {
        if msg == WM_CLOSE || (msg == WM_KEYDOWN && w == VK_ESCAPE as usize) {
            PostQuitMessage(0);
            0
        } else {
            DefWindowProcW(hwnd, msg, w, l)
        }
    }
}

struct Window {
    hwnd: HWND,
    instance: *mut std::ffi::c_void,
}

impl Window {
    fn create(title: &str, config: &EngineConfig) -> Result<Self> {
        // SAFETY: the class and window are local to this thread. The title
        // and class strings stay valid through registration and creation.
        unsafe {
            let dpi = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            ensure!(
                !dpi.is_null(),
                "set player DPI: {}",
                io::Error::last_os_error()
            );
            let instance = GetModuleHandleW(null());
            ensure!(
                !instance.is_null(),
                "get application module: {}",
                io::Error::last_os_error()
            );
            let class = WNDCLASSW {
                hInstance: instance,
                lpfnWndProc: Some(window_proc),
                lpszClassName: CLASS,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                ..Default::default()
            };
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: config.width as i32,
                bottom: config.height as i32,
            };
            let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            ensure!(
                AdjustWindowRectExForDpi(&mut rc, style, 0, 0, GetDpiForSystem()) != 0,
                "size window: {}",
                io::Error::last_os_error()
            );
            ensure!(
                RegisterClassW(&class) != 0,
                "register window: {}",
                io::Error::last_os_error()
            );
            let mut window = Self {
                hwnd: null_mut(),
                instance,
            };
            window.hwnd = CreateWindowExW(
                0,
                CLASS,
                wide(title).as_ptr(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                rc.right - rc.left,
                rc.bottom - rc.top,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            ensure!(
                !window.hwnd.is_null(),
                "create game window: {}",
                io::Error::last_os_error()
            );
            // This surface accepts game actions only. A default IME context
            // can consume WASD and then Space to compose a word before the
            // input hook sees either key. Detach only this new, owned HWND.
            if ImmAssociateContextEx(window.hwnd, null_mut(), 0) == 0 {
                crate::diagnostic(format_args!(
                    "player window could not detach the IME; composition may consume input"
                ));
            }
            Ok(window)
        }
    }

    fn handle(&self) -> RawWindowHandle {
        let mut raw = Win32WindowHandle::new(NonZeroIsize::new(self.hwnd as isize).unwrap());
        raw.hinstance = NonZeroIsize::new(self.instance as isize);
        RawWindowHandle::Win32(raw)
    }

    fn pump(&self, game: &thread::JoinHandle<Result<()>>, state: &WindowState) -> Result<()> {
        let handle = game.as_raw_handle();
        // SAFETY: the join handle remains live while the owner thread pumps
        // window messages. Native input hooks are released on WM_NCDESTROY.
        unsafe {
            loop {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_QUIT {
                        state.stop.store(true, Ordering::Release);
                    } else {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                state
                    .minimized
                    .store(IsIconic(self.hwnd) != 0, Ordering::Release);
                let result = MsgWaitForMultipleObjectsEx(
                    1,
                    &handle,
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
                if result == WAIT_OBJECT_0 {
                    return Ok(());
                }
                ensure!(
                    result != WAIT_FAILED,
                    "wait for game thread: {}",
                    io::Error::last_os_error()
                );
            }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: no game, device or surface owner outlives this UI-thread guard.
        unsafe {
            if !self.hwnd.is_null() && DestroyWindow(self.hwnd) == 0 {
                crate::diagnostic(format_args!(
                    "destroy window failed: {}",
                    io::Error::last_os_error()
                ));
            }
            if UnregisterClassW(CLASS, self.instance) == 0 {
                crate::diagnostic(format_args!(
                    "unregister window failed: {}",
                    io::Error::last_os_error()
                ));
            }
        }
    }
}

#[derive(Default)]
pub struct WindowState {
    pub stop: AtomicBool,
    pub minimized: AtomicBool,
}

pub fn launch(
    title: &str,
    config: EngineConfig,
    play: impl FnOnce(EngineConfig, PreparedSurface, InputReceiver, Arc<WindowState>) -> Result<()>
    + Send
    + 'static,
) -> Result<()> {
    let window = Window::create(title, &config)?;
    let (host, receiver) = engine_input::channel(
        Arc::new(AtomicBool::new(false)),
        engine_input::ButtonLayout::Game,
    );
    host.attach(window.handle())?;
    // SAFETY: valid local HWND owned until the game thread joins.
    unsafe {
        ShowWindow(window.hwnd, SW_SHOW);
    }
    let surface = EngineRuntime::prepare_surface(
        &config,
        window.handle(),
        RawDisplayHandle::Windows(WindowsDisplayHandle::new()),
        SwapchainConfig::default(),
    )?;
    let state = Arc::new(WindowState::default());
    let sync = Arc::clone(&state);
    let game = thread::Builder::new()
        .name("game".into())
        .spawn(move || play(config, surface, receiver, sync))?;
    let pump = window.pump(&game, &state);
    state.stop.store(true, Ordering::Release);
    let result = game
        .join()
        .map_err(|_| anyhow::anyhow!("game thread panicked"))?;
    pump?;
    result
}
