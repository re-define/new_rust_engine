//! Platform-neutral Vulkan `ViewportSurface` embedded inside a `gpui` window.
//! Only hosts and positions the surface. The application attaches its input backend separately.

use anyhow::Result;
use gpui::{AnyElement, Window, canvas, prelude::*};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::rc::Rc;

/// Active OS presentation backend for `ViewportSurface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewportPlatform {
    Win32Popup,
    HeadlessFallback,
}

impl ViewportPlatform {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Win32Popup => "Win32 Vulkan Child Popup",
            Self::HeadlessFallback => "Headless / Offscreen Fallback",
        }
    }
}

pub trait ViewportSurface {
    fn raw_window_handle(&self) -> Option<RawWindowHandle>;
    fn raw_display_handle(&self) -> Option<RawDisplayHandle>;
    fn extent(&self) -> Option<[u32; 2]>;
    fn platform(&self) -> ViewportPlatform {
        ViewportPlatform::HeadlessFallback
    }
    fn diagnostic_label(&self) -> &'static str {
        self.platform().label()
    }
    fn element(self: Rc<Self>) -> AnyElement;
}

pub fn create_viewport_surface(window: &Window) -> Result<Rc<dyn ViewportSurface>> {
    #[cfg(target_os = "windows")]
    {
        Ok(Rc::new(win32::Win32Viewport::new(window)?))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
        Ok(Rc::new(HeadlessViewport))
    }
}

#[cfg(not(target_os = "windows"))]
struct HeadlessViewport;

#[cfg(not(target_os = "windows"))]
impl ViewportSurface for HeadlessViewport {
    fn raw_window_handle(&self) -> Option<RawWindowHandle> {
        None
    }
    fn raw_display_handle(&self) -> Option<RawDisplayHandle> {
        None
    }
    fn extent(&self) -> Option<[u32; 2]> {
        None
    }
    fn element(self: Rc<Self>) -> AnyElement {
        canvas(|_, _, _| (), |_, _, _, _| {})
            .flex_1()
            .h_full()
            .min_w_0()
            .into_any_element()
    }
}

#[cfg(target_os = "windows")]
mod win32 {
    use super::*;
    use anyhow::Context as _;
    use raw_window_handle::{HasWindowHandle, Win32WindowHandle, WindowsDisplayHandle};
    use std::cell::Cell;
    use std::io;
    use std::num::NonZeroIsize;
    use windows_sys::Win32::{
        Foundation::{HWND, POINT},
        Graphics::Gdi::{BeginPaint, ClientToScreen, EndPaint, PAINTSTRUCT},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    };

    const CLASS: *const u16 = windows_sys::w!("NewRustEngineVulkanViewport");

    unsafe extern "system" fn viewport_proc(
        hwnd: HWND,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        unsafe {
            match msg {
                WM_NCHITTEST => HTCLIENT as isize,
                WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
                WM_ERASEBKGND => 1,
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    BeginPaint(hwnd, &mut ps);
                    EndPaint(hwnd, &ps);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    pub struct Win32Viewport {
        hwnd: HWND,
        owner: HWND,
        hinstance: isize,
        rect: Cell<[i32; 4]>,
    }

    impl Win32Viewport {
        pub fn new(window: &Window) -> Result<Self> {
            let parent_handle = HasWindowHandle::window_handle(window)
                .map_err(|e| anyhow::anyhow!("window_handle failed: {e:?}"))?;
            let RawWindowHandle::Win32(parent_w32) = parent_handle.as_raw() else {
                anyhow::bail!("gpui window did not provide Win32 HWND");
            };
            let owner = parent_w32.hwnd.get() as HWND;
            let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };

            if hinstance.is_null() {
                return Err(io::Error::last_os_error()).context("GetModuleHandleW");
            }
            static REGISTERED: std::sync::OnceLock<io::Result<()>> = std::sync::OnceLock::new();
            if let Err(error) = REGISTERED.get_or_init(|| unsafe {
                let wc = WNDCLASSW {
                    style: CS_OWNDC,
                    lpfnWndProc: Some(viewport_proc),
                    hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                    hInstance: hinstance,
                    lpszClassName: CLASS,
                    ..std::mem::zeroed()
                };
                if RegisterClassW(&wc) == 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            }) {
                anyhow::bail!("RegisterClassW for Vulkan viewport failed: {error}");
            }

            // Owned WS_POPUP sits cleanly above gpui's DirectComposition visual and moves with owner!
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    CLASS,
                    windows_sys::w!("NewRustEngine Viewport"),
                    WS_POPUP,
                    0,
                    0,
                    1280,
                    720,
                    owner,
                    std::ptr::null_mut(),
                    hinstance,
                    std::ptr::null(),
                )
            };
            if hwnd.is_null() {
                return Err(io::Error::last_os_error())
                    .context("CreateWindowExW for Vulkan viewport");
            }
            Ok(Self {
                hwnd,
                owner,
                hinstance: hinstance as isize,
                rect: Cell::new([0; 4]),
            })
        }

        fn place(&self, mut origin: POINT, w: i32, h: i32) -> Result<()> {
            unsafe {
                if w <= 0 || h <= 0 || IsIconic(self.owner) != 0 {
                    if self.rect.replace([0; 4]) != [0; 4] {
                        ShowWindow(self.hwnd, SW_HIDE);
                    }
                    return Ok(());
                }
                if ClientToScreen(self.owner, &mut origin) == 0 {
                    return Err(io::Error::last_os_error()).context("ClientToScreen");
                }
                let next = [origin.x, origin.y, w, h];
                if self.rect.get() == next {
                    return Ok(());
                }
                if SetWindowPos(
                    self.hwnd,
                    std::ptr::null_mut(),
                    origin.x,
                    origin.y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                ) == 0
                {
                    return Err(io::Error::last_os_error()).context("SetWindowPos");
                }
                self.rect.set(next);
                Ok(())
            }
        }
    }

    impl Drop for Win32Viewport {
        fn drop(&mut self) {
            // The owner can already have destroyed its popup during shutdown.
            unsafe {
                if IsWindow(self.hwnd) != 0 && DestroyWindow(self.hwnd) == 0 {
                    eprintln!(
                        "[Studio UI] DestroyWindow failed: {}",
                        io::Error::last_os_error()
                    );
                }
            }
        }
    }

    impl ViewportSurface for Win32Viewport {
        fn raw_window_handle(&self) -> Option<RawWindowHandle> {
            let mut h = Win32WindowHandle::new(NonZeroIsize::new(self.hwnd as isize)?);
            h.hinstance = NonZeroIsize::new(self.hinstance);
            Some(RawWindowHandle::Win32(h))
        }

        fn raw_display_handle(&self) -> Option<RawDisplayHandle> {
            Some(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))
        }

        fn platform(&self) -> ViewportPlatform {
            ViewportPlatform::Win32Popup
        }

        fn extent(&self) -> Option<[u32; 2]> {
            let [_, _, w, h] = self.rect.get();
            (w > 0 && h > 0).then_some([w as u32, h as u32])
        }

        fn element(self: Rc<Self>) -> AnyElement {
            let vp = Rc::clone(&self);
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let scale = window.scale_factor();
                    // Round shared edges once so the popup cannot cover the first
                    // console or panel pixel on fractional-DPI displays.
                    let snap = |offset: gpui::Pixels| (f32::from(offset) * scale).round() as i32;
                    let x = snap(bounds.left());
                    let y = snap(bounds.top());
                    let w = snap(bounds.right()) - x;
                    let h = snap(bounds.bottom()) - y;
                    if let Err(error) = vp.place(POINT { x, y }, w, h) {
                        eprintln!("[Studio UI] Cannot position viewport: {error:#}");
                    }
                },
            )
            .flex_1()
            .h_full()
            .min_w_0()
            .into_any_element()
        }
    }
}
