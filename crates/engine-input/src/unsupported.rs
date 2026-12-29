//! No on-screen native backend is available on this target.
use crate::InputEvent;
use anyhow::{Result, bail};
use raw_window_handle::RawWindowHandle;
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

pub struct InputHost;
pub struct InputReceiver;

pub fn channel(_console_focus: Arc<AtomicBool>) -> (InputHost, InputReceiver) {
    (InputHost, InputReceiver)
}

impl InputHost {
    pub fn attach(self, _window: RawWindowHandle) -> Result<()> {
        bail!("native viewport input requires a Win32 window")
    }
}

impl InputReceiver {
    pub fn reset(&mut self) -> Result<()> {
        Ok(())
    }

    pub fn drain(&mut self, _dt: f32, _emit: impl FnMut(InputEvent)) -> Result<()> {
        Ok(())
    }

    pub fn rumble(&mut self, _low: f32, _high: f32, _duration: Duration) -> Result<bool> {
        Ok(false)
    }
}
