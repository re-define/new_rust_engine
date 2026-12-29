//! Host-side routing. Console actions and native device input share the same clock
//! and camera semantics. No input events traverse the telemetry bridge.
use anyhow::Result;
use engine_input::{InputEvent, InputReceiver, input_keys};
use engine_runtime::{
    EngineRuntime, FrameInput, SceneControls, UiCommand,
    camera::CameraController,
    telemetry::{DebugViewId, commands},
};
use std::{any::TypeId, time::Duration};

pub(super) struct ViewportControls {
    receiver: InputReceiver,
    pending: Vec<InputEvent>,
    test_motors: bool,
}

impl ViewportControls {
    pub(super) fn new(receiver: InputReceiver) -> Self {
        Self {
            receiver,
            pending: Vec::new(),
            test_motors: false,
        }
    }

    pub(super) fn enqueue(&mut self, cmd: UiCommand) -> Result<(), UiCommand> {
        let id = cmd.type_id();
        if id == TypeId::of::<commands::ToggleTour>() {
            self.pending.push(InputEvent::ToggleTour);
        } else if id == TypeId::of::<commands::TogglePause>() {
            self.pending.push(InputEvent::KeyState {
                code: input_keys::KEY_PAUSE,
                pressed: true,
            });
        } else if id == TypeId::of::<commands::Step>() {
            self.pending.push(InputEvent::KeyState {
                code: input_keys::KEY_STEP,
                pressed: true,
            });
        } else if id == TypeId::of::<commands::TestRumble>() {
            self.test_motors = true;
        } else {
            return Err(cmd);
        }
        Ok(())
    }

    pub(super) fn reset_for_switch(&mut self) -> Result<()> {
        self.pending.clear();
        self.test_motors = false;
        self.receiver.reset()
    }

    pub(super) fn frame(
        &mut self,
        elapsed: f64,
        paused: &mut bool,
        controller: &mut CameraController,
        engine: &mut EngineRuntime,
    ) -> Result<FrameInput> {
        let mut single_step = false;
        let mut route = |event| match event {
            InputEvent::KeyState {
                code: input_keys::KEY_PAUSE,
                pressed: true,
            } => {
                *paused = !*paused;
                single_step = false;
            }
            InputEvent::KeyState {
                code: input_keys::KEY_STEP,
                pressed: true,
            } => {
                *paused = true;
                single_step = true;
            }
            InputEvent::DebugView(key) => {
                let view = match key {
                    u8::MAX => engine.render_config.debug_view.next(),
                    // Keep the original 1..8 shortcuts, with 0 also returning to lit.
                    digit => DebugViewId(u32::from(digit.saturating_sub(1))),
                };
                engine.render_config.debug_view = view;
                engine.studio.environment_controls.debug_view = view;
            }
            other => controller.route_input(other, engine.world.resource_mut::<SceneControls>()),
        };
        self.pending.drain(..).for_each(&mut route);
        self.receiver
            .drain(FrameInput::interactive(elapsed, 1.).view_dt(), route)?;
        if std::mem::take(&mut self.test_motors) {
            let status = if self
                .receiver
                .rumble(0.36, 0.18, Duration::from_millis(180))?
            {
                "Controller vibration sent (180 ms)"
            } else {
                "No connected controller or viewport window is inactive"
            };
            let sequence = engine.studio.controller_reply.map_or(1, |(n, _)| n + 1);
            engine.studio.controller_reply = Some((sequence, status));
        }
        Ok(if single_step {
            FrameInput::SINGLE_STEP
        } else {
            FrameInput::interactive(elapsed, if *paused { 0. } else { 1. })
        })
    }
}
