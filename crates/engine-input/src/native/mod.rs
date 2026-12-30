//! Win32 UI producer and game-thread receiver. No application callbacks under the lock.
mod window;
mod xinput;

use crate::{
    InputEvent,
    state::{CAPACITY, Inbox, Mixer},
};
use anyhow::{Result, ensure};
use parking_lot::{Mutex, MutexGuard};
use raw_window_handle::RawWindowHandle;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct Session {
    focused: bool,
    inbox: Inbox,
}

struct Shared {
    console_focus: Arc<AtomicBool>,
    session: Mutex<Session>,
}

impl Shared {
    fn update(&self, focused: Option<bool>) -> MutexGuard<'_, Session> {
        let mut state = self.session.lock();
        if let Some(focused) = focused {
            state.focused = focused;
        }
        let enabled = state.focused && !self.console_focus.load(Ordering::Acquire);
        state.inbox.set_enabled(enabled);
        state
    }
}

/// Installs the viewport input hooks on the owning UI thread.
pub struct InputHost(Arc<Shared>);

/// Single consumer owned by the game thread.
pub struct InputReceiver {
    shared: Arc<Shared>,
    mixer: Mixer,
    frame: Vec<InputEvent>,
    controller: xinput::Controller,
}

/// The UI writes true while editing a command. A viewport click returns control to the scene.
pub fn channel(
    console_focus: Arc<AtomicBool>,
    layout: crate::ButtonLayout,
) -> (InputHost, InputReceiver) {
    let shared = Arc::new(Shared {
        console_focus,
        session: Mutex::new(Session {
            focused: false,
            inbox: Inbox::new(layout),
        }),
    });
    let receiver = InputReceiver {
        shared: Arc::clone(&shared),
        mixer: Mixer::new(layout),
        frame: Vec::with_capacity(CAPACITY),
        controller: xinput::Controller::new(),
    };
    (InputHost(shared), receiver)
}

impl InputHost {
    /// Attach to a standalone window or an owned non-activating viewport popup on its creating thread.
    pub fn attach(self, window: RawWindowHandle) -> Result<()> {
        window::attach(window, self.0)
    }
}

impl InputReceiver {
    /// Discard pending input and stop vibration. Call before a blocking scene reload and
    /// again on return to discard native messages received by the UI thread during loading.
    pub fn reset(&mut self) -> Result<()> {
        self.shared.update(None).inbox.set_enabled(false);
        self.controller.stop()
    }

    /// Pump every interactive frame, including paused frames. `dt` is in seconds.
    pub fn drain(&mut self, dt: f32, emit: impl FnMut(InputEvent)) -> Result<()> {
        ensure!(dt.is_finite() && dt >= 0.0, "invalid input frame interval");
        let now = Instant::now();
        let (focused, enabled) = {
            let state = self.shared.update(None);
            (state.focused, state.inbox.enabled)
        };
        self.controller.expire(now, focused)?;
        let pad = if enabled {
            Some(self.controller.poll(now)?)
        } else {
            None
        };
        // A device probe can overlap a focus change. Take the latest input boundary
        // after polling and discard the sample if the console has since taken over.
        let pad = {
            let mut state = self.shared.update(None);
            state.inbox.take(&mut self.frame);
            pad.filter(|_| state.inbox.enabled)
        };
        self.mixer.submit(self.frame.drain(..), pad, dt, emit);
        Ok(())
    }

    /// Whether the foreground viewport currently owns input, and the last
    /// connected XInput slot if known. Reading telemetry never polls a device.
    pub fn device_status(&self) -> (bool, Option<u32>) {
        (
            self.shared.session.lock().inbox.enabled,
            self.controller.active_slot(),
        )
    }

    /// Drive low/high-frequency motors in 0..=1. A zero duration stops both motors.
    /// Explicit console commands are allowed while the owner is in the foreground.
    pub fn rumble(&mut self, low: f32, high: f32, duration: Duration) -> Result<bool> {
        ensure!(
            (0.0..=1.0).contains(&low) && (0.0..=1.0).contains(&high),
            "motor levels must be in 0..=1"
        );
        if !self.shared.update(None).focused {
            self.controller.stop()?;
            return Ok(false);
        }
        self.controller.rumble(low, high, duration)
    }
}
