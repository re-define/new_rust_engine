//! A standalone HWND or an owner/popup pair live on the UI thread. Its registry owns the subclasses,
//! so neither a native callback nor the game thread stores a borrowed Rust pointer.
use super::Shared;
use crate::{InputEvent, input_keys::*, state::Inbox};
use anyhow::{Result, bail, ensure};
use raw_window_handle::RawWindowHandle;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::{Arc, atomic::Ordering},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    System::{
        SystemServices::{MK_LBUTTON, MK_MBUTTON, MK_RBUTTON},
        Threading::GetCurrentThreadId,
    },
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::*,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

thread_local! {
    static WINDOWS: RefCell<HashMap<HWND, Rc<Binding>>> = RefCell::default();
}

// SetWindowSubclass identifies each hook by (callback, id) within its HWND.
const SUBCLASS_ID: usize = 1;

struct Binding {
    owner: HWND,
    popup: HWND,
    shared: Arc<Shared>,
    drag: Cell<Option<Drag>>,
    detached: Cell<bool>,
}

fn viewports(owner: HWND, popup: HWND) -> impl Iterator<Item = HWND> {
    std::iter::once(owner).chain((popup != owner).then_some(popup))
}

pub(super) fn attach(window: RawWindowHandle, shared: Arc<Shared>) -> Result<()> {
    let RawWindowHandle::Win32(handle) = window else {
        bail!("expected a Win32 viewport");
    };
    let popup = handle.hwnd.get() as HWND;
    // SAFETY: Win32 validates the handles. Only HWNDs on this thread may be subclassed.
    let owner = unsafe { GetWindow(popup, GW_OWNER) };
    // A standalone foreground window receives pointer and keyboard input
    // itself. Owned non-activating viewports still use the two distinct HWNDs.
    let owner = if owner.is_null() { popup } else { owner };
    for hwnd in viewports(owner, popup) {
        ensure!(
            unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) == GetCurrentThreadId() },
            "attach viewport input on the window's UI thread"
        );
        ensure!(
            !WINDOWS.with(|registry| registry.borrow().contains_key(&hwnd)),
            "window already has a viewport input receiver"
        );
    }
    let binding = Rc::new(Binding {
        owner,
        popup,
        shared,
        drag: Cell::new(None),
        detached: Cell::new(false),
    });
    // No reference data crosses the FFI boundary. A partial installation is rolled back.
    unsafe {
        ensure!(
            SetWindowSubclass(owner, Some(subclass), SUBCLASS_ID, 0) != 0,
            "failed to subclass viewport owner"
        );
        if owner != popup && SetWindowSubclass(popup, Some(subclass), SUBCLASS_ID, 0) == 0 {
            ensure!(
                RemoveWindowSubclass(owner, Some(subclass), SUBCLASS_ID) != 0,
                "failed to subclass popup and roll back owner input hook"
            );
            bail!("failed to subclass viewport popup");
        }
    }
    WINDOWS.with(|registry| {
        let mut registry = registry.borrow_mut();
        for hwnd in viewports(owner, popup) {
            registry.insert(hwnd, Rc::clone(&binding));
        }
    });
    binding.refresh();
    Ok(())
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wp: usize,
    lp: isize,
    _id: usize,
    _data: usize,
) -> isize {
    // Clone before dispatch. DefSubclassProc, SetCapture and ReleaseCapture can all
    // re-enter us, including through WM_NCDESTROY. No registry or inbox guard survives.
    let binding = WINDOWS.with(|registry| registry.borrow().get(&hwnd).cloned());
    if let Some(input) = &binding
        && input.handle(hwnd, msg, wp, lp)
    {
        return 0;
    }
    // SAFETY: forwards the original subclass message exactly once.
    let result = unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
    if let Some(input) = binding
        && !input.detached.get()
        && matches!(
            msg,
            WM_SETFOCUS
                | WM_WINDOWPOSCHANGED
                | WM_SIZE
                | WM_SHOWWINDOW
                | WM_KEYDOWN
                | WM_CHAR
                | WM_LBUTTONDOWN
                | WM_LBUTTONUP
        )
    {
        // The owner may have given focus to the console during its own dispatch.
        input.refresh();
    }
    result
}

impl Binding {
    fn detach(&self) {
        self.detached.set(true);
        WINDOWS.with(|registry| {
            let mut registry = registry.borrow_mut();
            for hwnd in viewports(self.owner, self.popup) {
                registry.remove(&hwnd);
            }
        });
        for hwnd in viewports(self.owner, self.popup) {
            // SAFETY: teardown on the UI thread. Any in-flight nested invocation
            // still owns its Rc, and the registry no longer dispatches new events.
            if unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) } == 0 {
                eprintln!("failed to remove viewport input subclass for {hwnd:p} during teardown");
            }
        }
        self.set_focus(false);
    }

    fn set_focus(&self, focused: bool) -> Option<u64> {
        let generation = {
            let state = self.shared.update(Some(focused));
            state.inbox.enabled.then_some(state.inbox.generation)
        };
        if generation.is_none() {
            self.cancel_drag();
        }
        generation
    }

    fn refresh(&self) -> Option<u64> {
        // SAFETY: focus is queried on the owning UI thread. The owner is also the viewport for standalone games.
        let focused = !self.detached.get()
            && unsafe {
                GetForegroundWindow() == self.owner
                    && GetFocus() == self.owner
                    && IsIconic(self.owner) == 0
                    && IsWindowVisible(self.popup) != 0
            };
        self.set_focus(focused)
    }

    fn cancel_drag(&self) {
        if self.drag.take().is_some() && unsafe { GetCapture() == self.popup } {
            // Clear the drag before the synchronous WM_CAPTURECHANGED notification.
            if unsafe { ReleaseCapture() } == 0 {
                eprintln!(
                    "failed to release viewport pointer: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
    }

    fn start_drag(&self, button: u32, pos: POINT) {
        // A WS_EX_NOACTIVATE popup keeps the keyboard on its owner even on the first
        // click back from another application or the asset preview window.
        unsafe {
            if GetForegroundWindow() != self.owner && SetForegroundWindow(self.owner) == 0 {
                return;
            }
        }
        if self.detached.get() {
            return;
        }
        self.shared.console_focus.store(false, Ordering::Release);
        let Some(generation) = self.refresh() else {
            return;
        };
        // SAFETY: no locks are held across capture, which can dispatch nested messages.
        unsafe {
            SetCapture(self.popup);
            if !self.detached.get() && GetCapture() == self.popup {
                let dpi = GetDpiForWindow(self.popup);
                self.drag.set(Some(Drag {
                    generation,
                    mask: button,
                    x: pos.x,
                    y: pos.y,
                    units: 96.0 / dpi as f32,
                }));
            }
        }
    }

    fn move_drag(&self, mask: u32, pos: POINT) {
        let Some(mut drag) = self.drag.get() else {
            return;
        };
        let mut session = self.shared.update(None);
        if mask & drag.mask == 0
            || !session.inbox.enabled
            || drag.generation != session.inbox.generation
        {
            drop(session);
            self.cancel_drag();
            return;
        }
        if let Some(event) = drag.motion(pos) {
            self.drag.set(Some(drag));
            session.inbox.push(event);
        }
    }

    fn handle(&self, hwnd: HWND, msg: u32, wp: usize, lp: isize) -> bool {
        match msg {
            WM_NCDESTROY => self.detach(),
            WM_KILLFOCUS if hwnd == self.owner => {
                self.set_focus(false);
            }
            WM_ACTIVATE if hwnd == self.owner && wp as u16 as u32 == WA_INACTIVE => {
                self.set_focus(false);
            }
            WM_SHOWWINDOW if wp == 0 => {
                self.set_focus(false);
            }
            WM_SIZE if wp as u32 == SIZE_MINIMIZED => {
                self.set_focus(false);
            }
            WM_CANCELMODE => self.cancel_drag(),
            WM_CAPTURECHANGED if hwnd == self.popup => self.drag.set(None),
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYUP if hwnd == self.owner => {
                let mut state = self.shared.update(None);
                return state.inbox.enabled && key(&mut state.inbox, msg, wp as u16, lp);
            }
            WM_MOUSEWHEEL => {
                // Wheel events often target the focused owner, not the hovered popup.
                if hwnd == self.popup || unsafe { WindowFromPoint(point(lp)) == self.popup } {
                    let mut state = self.shared.update(None);
                    if state.inbox.enabled {
                        state.inbox.push(InputEvent::Scroll {
                            delta: (wp >> 16) as i16 as f32 / WHEEL_DELTA as f32,
                        });
                        return true;
                    }
                }
            }
            _ if hwnd == self.popup => {
                match msg {
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                        self.start_drag(button_mask(msg), point(lp));
                    }
                    WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                        if self
                            .drag
                            .get()
                            .is_some_and(|drag| drag.mask == button_mask(msg))
                        {
                            self.cancel_drag();
                        }
                    }
                    WM_MOUSEMOVE => self.move_drag(wp as u32, point(lp)),
                    _ => return false,
                }
                return true;
            }
            _ => {}
        }
        false
    }
}

fn key(inbox: &mut Inbox, msg: u32, vk: u16, lp: isize) -> bool {
    let pressed = msg == WM_KEYDOWN;
    let repeat = pressed && lp & (1 << 30) != 0;
    let (code, source) = match vk {
        VK_W => (KEY_W, 1),
        VK_UP => (KEY_W, 2),
        VK_S => (KEY_S, 1),
        VK_DOWN => (KEY_S, 2),
        VK_A => (KEY_A, 1),
        VK_LEFT => (KEY_A, 2),
        VK_D => (KEY_D, 1),
        VK_RIGHT => (KEY_D, 2),
        VK_E => (KEY_E, 1),
        VK_Q => (KEY_Q, 1),
        VK_SPACE => (KEY_SPACE, 1),
        VK_SHIFT => (KEY_SHIFT, 1),
        VK_CONTROL => (KEY_CTRL, 1),
        VK_F => (KEY_TOGGLE_TOUR, 1),
        VK_TAB => (KEY_TOGGLE_TOUR, 2),
        VK_P => (KEY_PAUSE, 1),
        VK_N => (KEY_STEP, 1),
        VK_R => (KEY_R, 1),
        // Keep unbound Studio shortcuts out of the game's bounded action queue.
        VK_0..=VK_8 | VK_NUMPAD0..=VK_NUMPAD8 | VK_V if inbox.viewport_shortcuts() => {
            if pressed && !repeat {
                let view = match vk {
                    VK_V => u8::MAX,
                    VK_NUMPAD0..=VK_NUMPAD8 => (vk - VK_NUMPAD0) as u8,
                    _ => (vk - VK_0) as u8,
                };
                inbox.push(InputEvent::DebugView(view));
            }
            return true;
        }
        _ => return false,
    };
    // Win32 can report one key-up for the two sides of a modifier, with a
    // different scan code than the first key-down. Use the queue's aggregate
    // state for the release, not a pair of scan-code-specific held bits.
    if !pressed && matches!(vk, VK_SHIFT | VK_CONTROL) && unsafe { GetKeyState(vk.into()) } < 0 {
        return true;
    }
    if !repeat {
        inbox.key(code, source, pressed);
    }
    true
}

fn point(lp: isize) -> POINT {
    // Captured mouse positions can be negative outside the client rectangle.
    POINT {
        x: lp as i16 as i32,
        y: (lp >> 16) as i16 as i32,
    }
}

fn button_mask(msg: u32) -> u32 {
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONUP => MK_LBUTTON,
        WM_RBUTTONDOWN | WM_RBUTTONUP => MK_RBUTTON,
        _ => MK_MBUTTON,
    }
}

#[derive(Clone, Copy)]
struct Drag {
    generation: u64,
    mask: u32,
    x: i32,
    y: i32,
    units: f32,
}

impl Drag {
    fn motion(&mut self, pos: POINT) -> Option<InputEvent> {
        if (self.x, self.y) == (pos.x, pos.y) {
            return None;
        }
        let dx = (pos.x - self.x) as f32 * self.units;
        let dy = (pos.y - self.y) as f32 * self.units;
        self.x = pos.x;
        self.y = pos.y;
        Some(if self.mask == MK_MBUTTON {
            InputEvent::Pan { dx, dy }
        } else {
            InputEvent::MouseDelta { dx, dy }
        })
    }
}

#[cfg(test)]
mod tests;
