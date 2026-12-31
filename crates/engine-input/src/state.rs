//! Only the bounded inbox is shared. The game thread performs device merging after
//! releasing the inbox lock, including dispatch to application-provided callbacks.
use crate::{ButtonLayout, InputEvent, gamepad::Pad, input_keys::*};

pub(crate) const CAPACITY: usize = 128;

pub(crate) struct Inbox {
    pub enabled: bool,
    // The UI owns pointer capture. A game-thread reset invalidates its drag
    // even when input has been re-enabled by the time the UI next sees motion.
    pub generation: u64,
    layout: ButtonLayout,
    // A logical key can have more than one physical source (W and Up, for example).
    sources: [u8; u32::BITS as usize],
    events: Vec<InputEvent>,
}

impl Inbox {
    pub fn new(layout: ButtonLayout) -> Self {
        Self {
            layout,
            enabled: false,
            generation: 0,
            sources: [0; u32::BITS as usize],
            events: Vec::with_capacity(CAPACITY),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled && !enabled {
            self.generation = self.generation.wrapping_add(1);
            self.sources.fill(0);
            self.events.clear();
            self.events.push(InputEvent::Reset);
        }
        self.enabled = enabled;
    }

    pub fn viewport_shortcuts(&self) -> bool {
        self.layout == ButtonLayout::Viewport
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
            // Project bindings can map any key to a one-shot action. A
            // synthetic press could restart a game, so wait for fresh input.
            if self.viewport_shortcuts() {
                for code in KEY_W..=KEY_CTRL {
                    if self.sources[code as usize] != 0 {
                        self.events.push(InputEvent::KeyState {
                            code,
                            pressed: true,
                        });
                    }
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
    layout: ButtonLayout,
    keyboard: u32,
    pad: Pad,
    // Buttons held while focus changed must be released before they can act again.
    suppressed: u32,
}

fn viewport_buttons(raw: u32) -> u32 {
    // X cycles the debug view directly. Other viewport shortcuts alias keys.
    let mut keys = raw & (1 << PAD_X);
    for (button, key) in [
        (PAD_A, KEY_SPACE),
        (PAD_B, KEY_CTRL),
        (PAD_Y, KEY_TOGGLE_TOUR),
        (PAD_START, KEY_PAUSE),
        (PAD_BACK, KEY_STEP),
        (PAD_LB, KEY_SHIFT),
    ] {
        if raw & (1 << button) != 0 {
            keys |= 1 << key;
        }
    }
    keys
}

impl Mixer {
    pub fn new(layout: ButtonLayout) -> Self {
        Self {
            layout,
            ..Self::default()
        }
    }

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
                    if previous != self.keyboard && self.pad.keys & mask == 0 {
                        emit_key(self.layout, code, pressed, &mut emit);
                    }
                }
                _ => emit(event),
            }
        }
        let Some(mut pad) = pad else { return };
        if self.layout == ButtonLayout::Viewport {
            pad.keys = viewport_buttons(pad.keys);
        }
        self.suppressed &= pad.keys;
        pad.keys &= !self.suppressed;
        let mut changed = (self.pad.keys ^ pad.keys) & !self.keyboard;
        while changed != 0 {
            let code = changed.trailing_zeros();
            emit_key(self.layout, code, pad.keys & (1 << code) != 0, &mut emit);
            changed &= changed - 1;
        }
        pad.emit_motion(&self.pad, dt, &mut emit);
        self.pad = pad;
    }
}

fn emit_key(layout: ButtonLayout, code: u32, pressed: bool, emit: &mut impl FnMut(InputEvent)) {
    if layout == ButtonLayout::Game {
        return emit(InputEvent::KeyState { code, pressed });
    }
    match code {
        KEY_TOGGLE_TOUR if pressed => emit(InputEvent::ToggleTour),
        PAD_X if pressed => emit(InputEvent::DebugView(u8::MAX)),
        KEY_TOGGLE_TOUR | PAD_X => {}
        _ => emit(InputEvent::KeyState { code, pressed }),
    }
}
