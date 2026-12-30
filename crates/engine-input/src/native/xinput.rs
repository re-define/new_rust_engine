//! One active XInput controller. Only absent devices are probed at a reduced cadence.
use crate::{
    gamepad::{Pad, lift, stick},
    input_keys::*,
};
use anyhow::{Context, Result};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{ERROR_DEVICE_NOT_CONNECTED, ERROR_SUCCESS},
    UI::Input::XboxController::*,
};

fn sample(raw: XINPUT_GAMEPAD) -> Pad {
    let mut keys = 0;
    for (button, code) in [
        (XINPUT_GAMEPAD_A, PAD_A),
        (XINPUT_GAMEPAD_B, PAD_B),
        (XINPUT_GAMEPAD_X, PAD_X),
        (XINPUT_GAMEPAD_Y, PAD_Y),
        (XINPUT_GAMEPAD_START, PAD_START),
        (XINPUT_GAMEPAD_BACK, PAD_BACK),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, PAD_LB),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, PAD_RB),
        (XINPUT_GAMEPAD_LEFT_THUMB, PAD_LS),
        (XINPUT_GAMEPAD_RIGHT_THUMB, PAD_RS),
        (XINPUT_GAMEPAD_DPAD_UP, PAD_UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, PAD_DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, PAD_LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, PAD_RIGHT),
    ] {
        if raw.wButtons & button != 0 {
            keys |= 1 << code;
        }
    }
    Pad {
        keys,
        movement: stick(
            [raw.sThumbLX, raw.sThumbLY],
            XINPUT_GAMEPAD_LEFT_THUMB_DEADZONE,
        ),
        look: stick(
            [raw.sThumbRX, raw.sThumbRY],
            XINPUT_GAMEPAD_RIGHT_THUMB_DEADZONE,
        ),
        lift: lift(
            raw.bLeftTrigger,
            raw.bRightTrigger,
            XINPUT_GAMEPAD_TRIGGER_THRESHOLD,
        ),
    }
}

// Keep the platform boundary at the two synchronous driver calls. Slot selection,
// disconnect handling and motor deadlines can be exercised without vibrating hardware.
pub(super) trait Driver {
    fn read(&mut self, index: u32, state: &mut XINPUT_STATE) -> u32;
    fn write(&mut self, index: u32, motors: &XINPUT_VIBRATION) -> u32;
}

pub(super) struct System;

impl Driver for System {
    fn read(&mut self, index: u32, state: &mut XINPUT_STATE) -> u32 {
        // SAFETY: state is writable for the duration of the synchronous call.
        unsafe { XInputGetState(index, state) }
    }

    fn write(&mut self, index: u32, motors: &XINPUT_VIBRATION) -> u32 {
        // SAFETY: motors is fully initialized and valid until return.
        unsafe { XInputSetState(index, motors) }
    }
}

pub(super) struct Controller<D: Driver = System> {
    driver: D,
    slot: Option<u32>,
    release_pending: bool,
    probe_at: Instant,
    stop_at: Option<Instant>,
}

impl Controller {
    pub fn new() -> Self {
        Self::with_driver(System)
    }
}

impl<D: Driver> Controller<D> {
    fn with_driver(driver: D) -> Self {
        Self {
            driver,
            slot: None,
            release_pending: false,
            probe_at: Instant::now(),
            stop_at: None,
        }
    }

    fn read(&mut self, index: u32) -> Result<Option<Pad>> {
        let mut state = XINPUT_STATE::default();
        match self.driver.read(index, &mut state) {
            ERROR_SUCCESS => Ok(Some(sample(state.Gamepad))),
            ERROR_DEVICE_NOT_CONNECTED => Ok(None),
            error => Err(std::io::Error::from_raw_os_error(error as i32))
                .with_context(|| format!("XInputGetState({index})")),
        }
    }

    fn probe(&mut self, now: Instant) -> Result<Pad> {
        for index in 0..XUSER_MAX_COUNT {
            if let Some(pad) = self.read(index)? {
                self.slot = Some(index);
                return Ok(pad);
            }
        }
        self.probe_at = now + Duration::from_millis(750);
        Ok(Pad::default())
    }

    pub(super) fn active_slot(&self) -> Option<u32> {
        self.slot
    }

    pub fn poll(&mut self, now: Instant) -> Result<Pad> {
        // A write can detect a disconnect while the console owns input. Do
        // not let a replacement inherit held buttons on the next input frame.
        if std::mem::take(&mut self.release_pending) {
            return Ok(Pad::default());
        }
        if let Some(index) = self.slot {
            if let Some(pad) = self.read(index)? {
                return Ok(pad);
            }
            self.disconnect(now);
        } else if now >= self.probe_at {
            return self.probe(now);
        }
        Ok(Pad::default())
    }

    fn disconnect(&mut self, now: Instant) {
        self.slot = None;
        self.stop_at = None;
        self.probe_at = now;
    }

    pub fn rumble(&mut self, low: f32, high: f32, duration: Duration) -> Result<bool> {
        let now = Instant::now();
        let speed = |v: f32| (v * f32::from(u16::MAX)).round() as u16;
        let mut motors = XINPUT_VIBRATION {
            wLeftMotorSpeed: speed(low),
            wRightMotorSpeed: speed(high),
        };
        let stop_at =
            if duration.is_zero() || (motors.wLeftMotorSpeed | motors.wRightMotorSpeed) == 0 {
                motors = XINPUT_VIBRATION::default();
                None
            } else {
                Some(
                    now.checked_add(duration)
                        .context("rumble deadline out of range")?,
                )
            };
        if let Some(index) = self.slot
            && self.set_motors(index, &motors, stop_at, now)?
        {
            return Ok(true);
        }
        // A new pulse can select the next connected slot. A stop always
        // belongs to the original device, even if another one is present.
        if stop_at.is_none() {
            return Ok(false);
        }
        self.probe(now)?;
        match self.slot {
            Some(index) => self.set_motors(index, &motors, stop_at, now),
            None => Ok(false),
        }
    }

    fn set_motors(
        &mut self,
        index: u32,
        motors: &XINPUT_VIBRATION,
        stop_at: Option<Instant>,
        now: Instant,
    ) -> Result<bool> {
        match self.driver.write(index, motors) {
            ERROR_SUCCESS => {
                self.stop_at = stop_at;
                Ok(true)
            }
            ERROR_DEVICE_NOT_CONNECTED => {
                self.disconnect(now);
                self.release_pending = true;
                Ok(false)
            }
            error => Err(std::io::Error::from_raw_os_error(error as i32))
                .with_context(|| format!("XInputSetState({index})")),
        }
    }

    pub fn expire(&mut self, now: Instant, focused: bool) -> Result<()> {
        if self.stop_at.is_some_and(|when| now >= when || !focused) {
            self.stop()?;
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        if self.stop_at.is_some() {
            self.rumble(0.0, 0.0, Duration::ZERO)?;
        }
        Ok(())
    }
}

impl<D: Driver> Drop for Controller<D> {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            eprintln!("failed to stop controller on shutdown: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Devices {
        pads: [Option<XINPUT_GAMEPAD>; XUSER_MAX_COUNT as usize],
        reads: Vec<u32>,
        writes: Vec<(u32, u16, u16)>,
    }

    impl Driver for Devices {
        fn read(&mut self, index: u32, state: &mut XINPUT_STATE) -> u32 {
            self.reads.push(index);
            match self.pads[index as usize] {
                Some(pad) => {
                    state.Gamepad = pad;
                    ERROR_SUCCESS
                }
                None => ERROR_DEVICE_NOT_CONNECTED,
            }
        }

        fn write(&mut self, index: u32, motors: &XINPUT_VIBRATION) -> u32 {
            if self.pads[index as usize].is_none() {
                return ERROR_DEVICE_NOT_CONNECTED;
            }
            self.writes
                .push((index, motors.wLeftMotorSpeed, motors.wRightMotorSpeed));
            ERROR_SUCCESS
        }
    }

    #[test]
    fn sparse_slots_then_disconnect_and_hotplug() -> Result<()> {
        let mut controller = Controller::with_driver(Devices::default());
        let now = Instant::now();
        let pressed = XINPUT_GAMEPAD {
            wButtons: XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_Y,
            ..Default::default()
        };
        controller.driver.pads[3] = Some(pressed);
        let frame = controller.poll(now)?;
        assert_eq!(frame.keys, (1 << PAD_A) | (1 << PAD_Y));
        controller.driver.pads[3] = None;
        let neutral = controller.poll(now)?;
        assert_eq!(neutral.keys, 0);
        assert_eq!(controller.driver.reads, [0, 1, 2, 3, 3]);
        controller.poll(now)?;
        controller.driver.reads.clear();
        controller.driver.pads[1] = Some(pressed);
        controller.poll(now)?;
        assert!(controller.driver.reads.is_empty());
        let reconnected = controller.poll(now + Duration::from_secs(1))?;
        assert_eq!(reconnected.keys, frame.keys);
        Ok(())
    }

    #[test]
    fn console_pulse_reselects_after_hotplug_but_stop_never_switches_devices() -> Result<()> {
        let mut controller = Controller::with_driver(Devices::default());
        let length = Duration::from_millis(200);
        let held = XINPUT_GAMEPAD {
            wButtons: XINPUT_GAMEPAD_A,
            ..Default::default()
        };
        controller.driver.pads[0] = Some(held);
        let keys = controller.poll(Instant::now())?.keys;
        assert_ne!(keys, 0);
        controller.driver.pads[0] = None;
        controller.driver.pads[3] = Some(held);
        assert!(controller.rumble(1., 0., length)?);
        assert_eq!(controller.poll(Instant::now())?.keys, 0);
        assert_eq!(controller.poll(Instant::now())?.keys, keys);
        controller.driver.pads[3] = None;
        controller.driver.pads[1] = Some(held);
        controller.stop()?;
        assert_eq!(controller.driver.writes, [(3, u16::MAX, 0)]);
        assert!(controller.slot.is_none());
        assert_eq!(controller.poll(Instant::now())?.keys, 0);
        assert_eq!(controller.poll(Instant::now())?.keys, keys);
        Ok(())
    }

    #[test]
    fn rumble_stops_at_deadline_or_focus_loss_and_handles_unplug() -> Result<()> {
        let mut controller = Controller::with_driver(Devices::default());
        let length = Duration::from_millis(125);
        assert!(!controller.rumble(0.5, 1.0, length)?);
        controller.driver.pads[2] = Some(XINPUT_GAMEPAD::default());
        assert!(controller.rumble(0.5, 1.0, length)?);
        let deadline = controller.stop_at.unwrap();
        controller.expire(deadline - Duration::from_millis(1), true)?;
        assert_eq!(controller.driver.writes, [(2, 32768, 65535)]);
        controller.expire(deadline, true)?;
        controller.expire(deadline, true)?;
        controller.rumble(1., 0., length)?;
        controller.expire(Instant::now(), false)?;
        assert_eq!(
            controller.driver.writes,
            [(2, 32768, 65535), (2, 0, 0), (2, 65535, 0), (2, 0, 0),]
        );
        controller.driver.pads[2] = None;
        assert!(!controller.rumble(0., 1., length)?);
        assert!(controller.slot.is_none());
        Ok(())
    }
}
