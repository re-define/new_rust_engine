//! Only the bounded inbox is shared. The game thread performs device merging after
//! releasing the inbox lock, including dispatch to application-provided callbacks.
use crate::{InputEvent, gamepad::Pad, input_keys::*};

pub(crate) const CAPACITY: usize = 128;
pub(crate) const CYCLE_VIEW: u32 = KEY_STEP + 1;

pub(crate) struct Inbox {
    pub enabled: bool,
    // A logical key can have more than one physical source (W and Up, for example).
    sources: [u8; KEY_STEP as usize + 1],
    events: Vec<InputEvent>,
}

impl Inbox {
    pub fn new() -> Self {
        Self {
            enabled: false,
            sources: [0; KEY_STEP as usize + 1],
            events: Vec::with_capacity(CAPACITY),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled && !enabled {
            self.sources.fill(0);
            self.events.clear();
            self.events.push(InputEvent::Reset);
        }
        self.enabled = enabled;
    }

    pub fn key(&mut self, code: u32, source: u8, pressed: bool) {
        let sources = &mut self.sources[code as usize];
        let was_down = *sources != 0;
        if pressed {
            *sources |= source;
        } else {
            *sources &= !source;
        }
        if was_down != (*sources != 0) {
            self.push(InputEvent::KeyState { code, pressed });
        }
    }

    pub fn push(&mut self, event: InputEvent) {
        debug_assert!(self.enabled);
        // Coalesce only adjacent deltas. A toggle or a key between drags changes their target.
        match (self.events.last_mut(), event) {
            (Some(InputEvent::MouseDelta { dx, dy }), InputEvent::MouseDelta { dx: x, dy: y })
            | (Some(InputEvent::Pan { dx, dy }), InputEvent::Pan { dx: x, dy: y }) => {
                *dx += x;
                *dy += y;
                return;
            }
            (Some(InputEvent::Scroll { delta }), InputEvent::Scroll { delta: steps }) => {
                *delta += steps;
                return;
            }
            _ => {}
        }
        if self.events.len() == CAPACITY {
            // Even a stalled consumer must never retain a dropped key-up. Reconstruct held
            // movement only, never replay an old pause, step or tour action.
            self.events.clear();
            self.events.push(InputEvent::Reset);
            for code in KEY_W..=KEY_CTRL {
                if self.sources[code as usize] != 0 {
                    self.events.push(InputEvent::KeyState {
                        code,
                        pressed: true,
                    });
                }
            }
        }
        self.events.push(event);
    }

    pub fn take(&mut self, frame: &mut Vec<InputEvent>) {
        debug_assert!(frame.is_empty());
        std::mem::swap(frame, &mut self.events);
    }
}

#[derive(Default)]
pub(crate) struct Mixer {
    keyboard: u32,
    pad: Pad,
    // Buttons held while focus changed must be released before they can act again.
    suppressed: u32,
}

impl Mixer {
    pub fn submit(
        &mut self,
        events: impl IntoIterator<Item = InputEvent>,
        pad: Option<Pad>,
        dt: f32,
        mut emit: impl FnMut(InputEvent),
    ) {
        for event in events {
            match event {
                InputEvent::Reset => {
                    self.keyboard = 0;
                    self.pad = Pad::default();
                    self.suppressed = u32::MAX;
                    emit(InputEvent::Reset);
                }
                InputEvent::KeyState { code, pressed } => {
                    let mask = 1 << code;
                    let previous = self.keyboard;
                    if pressed {
                        self.keyboard |= mask;
                    } else {
                        self.keyboard &= !mask;
                    }
                    if (previous ^ self.keyboard) & mask != 0 && self.pad.keys & mask == 0 {
                        emit_key(code, pressed, &mut emit);
                    }
                }
                _ => emit(event),
            }
        }
        let Some(mut pad) = pad else { return };
        self.suppressed &= pad.keys;
        pad.keys &= !self.suppressed;
        let mut changed = (self.pad.keys ^ pad.keys) & !self.keyboard;
        while changed != 0 {
            let code = changed.trailing_zeros();
            emit_key(code, pad.keys & (1 << code) != 0, &mut emit);
            changed &= changed - 1;
        }
        pad.emit_motion(&self.pad, dt, &mut emit);
        self.pad = pad;
    }
}

fn emit_key(code: u32, pressed: bool, emit: &mut impl FnMut(InputEvent)) {
    match code {
        KEY_TOGGLE_TOUR if pressed => emit(InputEvent::ToggleTour),
        CYCLE_VIEW if pressed => emit(InputEvent::DebugView(u8::MAX)),
        KEY_TOGGLE_TOUR | CYCLE_VIEW => {}
        _ => emit(InputEvent::KeyState { code, pressed }),
    }
}
