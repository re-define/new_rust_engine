use super::*;
use crate::channel;
use raw_window_handle::Win32WindowHandle;
use std::{num::NonZeroIsize, ptr::null_mut, sync::atomic::AtomicBool};

#[test]
fn debug_repeat_and_system_key_release_preserve_console_shortcuts() {
    let mut inbox = Inbox::new(crate::ButtonLayout::Viewport);
    inbox.set_enabled(true);
    for vk in [VK_OEM_3, VK_ESCAPE, VK_RETURN] {
        assert!(!key(&mut inbox, WM_KEYDOWN, vk, 0));
    }
    for vk in [VK_0, VK_8, VK_NUMPAD2, VK_V] {
        assert!(key(&mut inbox, WM_KEYDOWN, vk, 0));
        assert!(key(&mut inbox, WM_KEYDOWN, vk, 1 << 30));
        assert!(key(&mut inbox, WM_KEYUP, vk, 0));
    }
    for vk in [VK_W, VK_UP] {
        assert!(key(&mut inbox, WM_KEYDOWN, vk, 0));
    }
    assert!(key(&mut inbox, WM_KEYUP, VK_W, 0));
    assert!(key(&mut inbox, WM_SYSKEYUP, VK_UP, 0));
    let mut events = Vec::new();
    inbox.take(&mut events);
    assert_eq!(
        events,
        [
            InputEvent::DebugView(0),
            InputEvent::DebugView(8),
            InputEvent::DebugView(2),
            InputEvent::DebugView(255),
            InputEvent::KeyState {
                code: KEY_W,
                pressed: true
            },
            InputEvent::KeyState {
                code: KEY_W,
                pressed: false
            },
        ]
    );
}

#[test]
fn game_layout_keeps_debug_shortcuts_out_of_the_action_queue() {
    let mut inbox = Inbox::new(crate::ButtonLayout::Game);
    inbox.set_enabled(true);
    assert!(key(&mut inbox, WM_KEYDOWN, VK_W, 0));
    for vk in [VK_1, VK_NUMPAD2, VK_V]
        .into_iter()
        .cycle()
        .take(crate::state::CAPACITY)
    {
        key(&mut inbox, WM_KEYDOWN, vk, 0);
        key(&mut inbox, WM_KEYUP, vk, 0);
    }
    assert!(key(&mut inbox, WM_KEYUP, VK_W, 0));
    let mut events = Vec::new();
    inbox.take(&mut events);
    assert_eq!(
        events,
        [
            InputEvent::KeyState {
                code: KEY_W,
                pressed: true
            },
            InputEvent::KeyState {
                code: KEY_W,
                pressed: false
            }
        ]
    );
}

#[test]
fn captured_coordinates_remain_signed_and_scale_with_dpi() {
    let lp = (-20_i16 as u16 as isize) | (60 << 16);
    for mask in [MK_LBUTTON, MK_RBUTTON, MK_MBUTTON] {
        let mut drag = Drag {
            generation: 0,
            mask,
            x: 20,
            y: 50,
            units: 0.5,
        };
        assert_eq!(
            drag.motion(point(lp)),
            Some(if mask == MK_MBUTTON {
                InputEvent::Pan { dx: -20., dy: 5. }
            } else {
                InputEvent::MouseDelta { dx: -20., dy: 5. }
            })
        );
        assert!(drag.motion(point(lp)).is_none());
    }
}

#[test]
fn scene_reload_discards_keys_received_while_the_game_thread_is_blocked() -> Result<()> {
    let (host, mut receiver) = channel(
        Arc::new(AtomicBool::new(false)),
        crate::ButtonLayout::Viewport,
    );
    let press = |vk| key(&mut host.0.update(Some(true)).inbox, WM_KEYDOWN, vk, 0);
    assert!(press(VK_W));
    receiver.reset()?;
    assert!(press(VK_P));
    assert!(press(VK_F));
    assert!(press(VK_N));
    receiver.reset()?;
    assert!(press(VK_W));
    let mut events = Vec::new();
    host.0.update(None).inbox.take(&mut events);
    assert_eq!(
        events,
        [
            InputEvent::Reset,
            InputEvent::KeyState {
                code: KEY_W,
                pressed: true
            },
        ]
    );
    Ok(())
}

#[test]
fn owned_and_standalone_windows_release_hooks_and_route_keyboard_and_mouse() -> Result<()> {
    fn hidden(owner: HWND) -> HWND {
        // Built-in STATIC windows require no registered test class or visible desktop.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                windows_sys::w!("STATIC"),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                owner,
                null_mut(),
                null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "{}", std::io::Error::last_os_error());
        hwnd
    }
    let owner = hidden(null_mut());
    let popup = hidden(owner);
    let raw = RawWindowHandle::Win32(Win32WindowHandle::new(
        NonZeroIsize::new(popup as isize).unwrap(),
    ));
    let console = Arc::new(AtomicBool::new(false));
    let (host, mut receiver) = channel(Arc::clone(&console), crate::ButtonLayout::Viewport);
    let weak = Arc::downgrade(&host.0);
    host.attach(raw)?;
    assert!(
        channel(Arc::clone(&console), crate::ButtonLayout::Viewport)
            .0
            .attach(raw)
            .is_err()
    );
    // Hidden windows cannot have foreground focus. Exercise both real subclass
    // procedures without activating a test window or touching physical devices.
    assert!(receiver.shared.update(Some(true)).inbox.enabled);
    let mut events = Vec::new();
    unsafe {
        SendMessageW(owner, WM_KEYDOWN, VK_W as usize, 0);
        SendMessageW(popup, WM_MOUSEWHEEL, 60 << 16, 0);
        SendMessageW(owner, WM_KEYUP, VK_W as usize, 0);
    }
    receiver.shared.update(None).inbox.take(&mut events);
    assert_eq!(
        events,
        [
            InputEvent::KeyState {
                code: KEY_W,
                pressed: true
            },
            InputEvent::Scroll { delta: 0.5 },
            InputEvent::KeyState {
                code: KEY_W,
                pressed: false
            },
        ]
    );
    events.clear();
    console.store(true, Ordering::Release);
    unsafe {
        SendMessageW(owner, WM_KEYDOWN, VK_P as usize, 0);
        SendMessageW(popup, WM_MOUSEWHEEL, 120 << 16, 0);
    }
    receiver.drain(0., |event| events.push(event))?;
    assert_eq!(events, [InputEvent::Reset]);
    events.clear();
    console.store(false, Ordering::Release);
    let generation = {
        let state = receiver.shared.update(Some(true));
        assert!(state.inbox.enabled);
        state.inbox.generation
    };
    // Seed a drag on the UI thread without taking physical pointer capture.
    // Hold the button across the two game-thread scene reload boundaries.
    WINDOWS.with(|registry| {
        registry.borrow()[&popup].drag.set(Some(Drag {
            generation,
            mask: MK_LBUTTON,
            x: 4,
            y: 2,
            units: 1.,
        }));
    });
    unsafe {
        SendMessageW(popup, WM_MOUSEMOVE, MK_LBUTTON as usize, 6 | (6 << 16));
    }
    receiver.shared.update(None).inbox.take(&mut events);
    assert_eq!(events, [InputEvent::MouseDelta { dx: 2., dy: 4. }]);
    events.clear();
    receiver.reset()?;
    receiver.reset()?;
    unsafe {
        SendMessageW(popup, WM_MOUSEMOVE, MK_LBUTTON as usize, 20 | (10 << 16));
    }
    receiver.shared.update(None).inbox.take(&mut events);
    assert_eq!(events, [InputEvent::Reset]);
    events.clear();
    unsafe {
        SendMessageW(owner, WM_KEYDOWN, VK_W as usize, 0);
        SendMessageW(owner, WM_KILLFOCUS, 0, 0);
    }
    receiver.drain(0., |event| events.push(event))?;
    receiver.drain(0., |event| events.push(event))?;
    assert_eq!(events, [InputEvent::Reset]);
    drop(receiver);
    assert!(weak.upgrade().is_some());
    unsafe {
        assert_ne!(DestroyWindow(popup), 0);
        assert_eq!(RemoveWindowSubclass(owner, Some(subclass), SUBCLASS_ID), 0);
    }
    assert!(weak.upgrade().is_none());
    let standalone = RawWindowHandle::Win32(Win32WindowHandle::new(
        NonZeroIsize::new(owner as isize).unwrap(),
    ));
    let (host, mut receiver) = channel(Arc::clone(&console), crate::ButtonLayout::Game);
    let weak = Arc::downgrade(&host.0);
    host.attach(standalone)?;
    assert!(
        channel(console, crate::ButtonLayout::Game)
            .0
            .attach(standalone)
            .is_err()
    );
    assert!(receiver.shared.update(Some(true)).inbox.enabled);
    events.clear();
    unsafe {
        SendMessageW(owner, WM_KEYDOWN, VK_SPACE as usize, 0);
        SendMessageW(owner, WM_MOUSEWHEEL, 120 << 16, 0);
        SendMessageW(owner, WM_KEYUP, VK_SPACE as usize, 0);
    }
    receiver.shared.update(None).inbox.take(&mut events);
    assert_eq!(
        events,
        [
            InputEvent::KeyState {
                code: KEY_SPACE,
                pressed: true
            },
            InputEvent::Scroll { delta: 1. },
            InputEvent::KeyState {
                code: KEY_SPACE,
                pressed: false
            },
        ]
    );
    unsafe {
        assert_ne!(DestroyWindow(owner), 0);
    }
    events.clear();
    receiver.drain(0., |event| events.push(event))?;
    assert_eq!(events, [InputEvent::Reset]);
    drop(receiver);
    assert!(weak.upgrade().is_none());
    Ok(())
}
