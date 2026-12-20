//! Platform-neutral Vulkan `ViewportSurface` embedded inside a `gpui` window.
//! The Win32 Vulkan popup owns pointer capture. The GPUI owner keeps keyboard focus.

use anyhow::Result;
use engine_telemetry::InputEvent;
use gpui::{AnyElement, Window, canvas, prelude::*};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::rc::Rc;

/// Active OS presentation backend for `ViewportSurface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewportPlatform {
    Win32Popup,
    LinuxWayland,
    LinuxX11,
    MacOsMetal,
    HeadlessFallback,
}

impl ViewportPlatform {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Win32Popup => "Win32 Vulkan Child Popup",
            Self::LinuxWayland => "Linux Wayland Subsurface",
            Self::LinuxX11 => "Linux X11 Child Window",
            Self::MacOsMetal => "macOS CAMetalLayer Subview",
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
    fn bind_pointer(&self, _send: Box<dyn Fn(InputEvent)>) {}
    fn cancel_drag(&self) {}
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
    use anyhow::ensure;
    use raw_window_handle::{HasWindowHandle, Win32WindowHandle, WindowsDisplayHandle};
    use std::cell::Cell;
    use std::num::NonZeroIsize;
    use windows_sys::Win32::{
        Foundation::{HWND, POINT},
        Graphics::Gdi::{BeginPaint, ClientToScreen, EndPaint, PAINTSTRUCT},
        System::LibraryLoader::GetModuleHandleW,
        UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture},
        UI::WindowsAndMessaging::*,
    };

    const CLASS: *const u16 = windows_sys::w!("NewRustEngineVulkanViewport");

    // The owned popup and its GPUI window are dispatched on the same UI thread.
    // Clone before SetCapture/ReleaseCapture, which can synchronously re-enter the window proc.
    thread_local! {
        static POINTERS: std::cell::RefCell<std::collections::HashMap<HWND, Rc<Pointer>>> =
            std::cell::RefCell::default();
    }

    struct Pointer {
        send: Box<dyn Fn(InputEvent)>,
        drag: Cell<Option<(u32, i32, i32)>>,
        scale: Cell<f32>,
    }

    impl Pointer {
        fn event(&self, msg: u32, keys: usize, pos: isize) -> bool {
            // Captured mouse coordinates can be negative outside the client area.
            let (x, y) = (pos as i16 as i32, (pos >> 16) as i16 as i32);
            match msg {
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                    self.drag.set(Some((msg, x, y)))
                }
                WM_MOUSEMOVE => {
                    if let Some((button, last_x, last_y)) = self.drag.get() {
                        let mask = match button {
                            WM_LBUTTONDOWN => 1,
                            WM_RBUTTONDOWN => 2,
                            _ => 16,
                        };
                        if keys & mask == 0 {
                            self.drag.set(None);
                        } else if (x, y) != (last_x, last_y) {
                            self.drag.set(Some((button, x, y)));
                            let dx = (x - last_x) as f32 / self.scale.get();
                            let dy = (y - last_y) as f32 / self.scale.get();
                            (self.send)(if button == WM_MBUTTONDOWN {
                                InputEvent::Pan { dx, dy }
                            } else {
                                InputEvent::MouseDelta { dx, dy }
                            });
                        }
                    }
                }
                WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                    if self.drag.get().is_some_and(|(down, _, _)| {
                        matches!(
                            (down, msg),
                            (WM_LBUTTONDOWN, WM_LBUTTONUP)
                                | (WM_RBUTTONDOWN, WM_RBUTTONUP)
                                | (WM_MBUTTONDOWN, WM_MBUTTONUP)
                        )
                    }) {
                        self.drag.set(None);
                    }
                }
                WM_CANCELMODE | WM_CAPTURECHANGED => self.drag.set(None),
                WM_MOUSEWHEEL => (self.send)(InputEvent::Scroll {
                    delta: (keys >> 16) as i16 as f32 / 120.0,
                }),
                _ => {}
            }
            self.drag.get().is_some()
        }
    }

    unsafe extern "system" fn viewport_proc(
        hwnd: HWND,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        unsafe {
            match msg {
                WM_NCHITTEST => HTCLIENT as isize,
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP
                | WM_MBUTTONUP | WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_CAPTURECHANGED
                | WM_CANCELMODE => {
                    if let Some(pointer) = POINTERS.with(|p| p.borrow().get(&hwnd).cloned()) {
                        let dragging = pointer.event(msg, wparam, lparam);
                        if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
                            let owner = GetWindow(hwnd, GW_OWNER);
                            if !owner.is_null() && GetForegroundWindow() != owner {
                                SetForegroundWindow(owner);
                            }
                            SetCapture(hwnd);
                        } else if !dragging && msg != WM_CAPTURECHANGED && GetCapture() == hwnd {
                            ReleaseCapture();
                        }
                    }
                    0
                }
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

            static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let _ = REGISTERED.get_or_init(|| unsafe {
                let wc = WNDCLASSW {
                    style: CS_OWNDC,
                    lpfnWndProc: Some(viewport_proc),
                    hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                    hInstance: hinstance,
                    lpszClassName: CLASS,
                    ..std::mem::zeroed()
                };
                RegisterClassW(&wc) != 0
            });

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
            ensure!(
                !hwnd.is_null(),
                "CreateWindowExW failed for Vulkan Viewport"
            );
            Ok(Self {
                hwnd,
                owner,
                hinstance: hinstance as isize,
                rect: Cell::new([0; 4]),
            })
        }

        fn place(&self, mut origin: POINT, w: i32, h: i32) {
            unsafe {
                if w <= 0 || h <= 0 || IsIconic(self.owner) != 0 {
                    if self.rect.replace([0; 4]) != [0; 4] {
                        ShowWindow(self.hwnd, SW_HIDE);
                    }
                    return;
                }
                if ClientToScreen(self.owner, &mut origin) == 0 {
                    return;
                }
                let next = [origin.x, origin.y, w, h];
                if self.rect.get() != next
                    && SetWindowPos(
                        self.hwnd,
                        std::ptr::null_mut(),
                        origin.x,
                        origin.y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                    ) != 0
                {
                    self.rect.set(next);
                }
            }
        }
    }

    impl Drop for Win32Viewport {
        fn drop(&mut self) {
            if !self.hwnd.is_null() {
                POINTERS.with(|p| p.borrow_mut().remove(&self.hwnd));
                unsafe { DestroyWindow(self.hwnd) };
            }
        }
    }

    impl ViewportSurface for Win32Viewport {
        fn bind_pointer(&self, send: Box<dyn Fn(InputEvent)>) {
            POINTERS.with(|p| {
                p.borrow_mut().insert(
                    self.hwnd,
                    Rc::new(Pointer {
                        send,
                        drag: Cell::new(None),
                        scale: Cell::new(1.0),
                    }),
                )
            });
        }

        fn cancel_drag(&self) {
            POINTERS.with(|p| {
                if let Some(pointer) = p.borrow().get(&self.hwnd) {
                    pointer.drag.set(None);
                }
            });
            unsafe {
                if GetCapture() == self.hwnd {
                    ReleaseCapture();
                }
            }
        }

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
                    POINTERS.with(|p| {
                        if let Some(ptr) = p.borrow().get(&vp.hwnd) {
                            ptr.scale.set(scale);
                        }
                    });
                    let x = (f32::from(bounds.origin.x) * scale).round() as i32;
                    let y = (f32::from(bounds.origin.y) * scale).round() as i32;
                    let w = (f32::from(bounds.size.width) * scale).round() as i32;
                    let h = (f32::from(bounds.size.height) * scale).round() as i32;
                    vp.place(POINT { x, y }, w, h);
                },
            )
            .flex_1()
            .h_full()
            .min_w_0()
            .into_any_element()
        }
    }

    #[test]
    fn captured_drag_reaches_camera_and_stops_on_capture_loss() {
        use engine_runtime::camera::CameraController;
        let (ui, game) = engine_telemetry::create_ui_bridge();
        let p = Pointer {
            send: Box::new(move |e| ui.input_tx.send(e).unwrap()),
            drag: Cell::new(None),
            scale: Cell::new(2.0),
        };
        let pos = |x: i16, y: i16| (x as u16 as isize) | ((y as u16 as isize) << 16);
        let mut camera = CameraController::new((Default::default(), [0., 0., 1.].into()), 10.);
        for (button, mask) in [
            (WM_LBUTTONDOWN, 1),
            (WM_RBUTTONDOWN, 2),
            (WM_MBUTTONDOWN, 16),
        ] {
            assert!(p.event(button, mask, pos(20, 50)));
            assert!(p.event(WM_MOUSEMOVE, mask, pos(-20, 60)));
            let event = game.input_rx.try_recv().unwrap();
            if button == WM_MBUTTONDOWN {
                assert!(matches!(event, InputEvent::Pan { dx: -20., dy: 5. }));
            } else {
                assert!(matches!(event, InputEvent::MouseDelta { dx: -20., dy: 5. }));
            }
            camera.input(event);
            assert!(!camera.touring());
            assert!(!p.event(WM_CAPTURECHANGED, 0, 0));
            assert!(!p.event(WM_MOUSEMOVE, mask, pos(300, 0)));
            assert!(game.input_rx.is_empty());
        }
    }
}
