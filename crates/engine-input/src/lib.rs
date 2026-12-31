//! Device-independent simulation input. Only the interactive host opts into `native`.
#[cfg(any(test, all(feature = "native", windows)))]
mod gamepad;
#[cfg(any(test, all(feature = "native", windows)))]
mod state;
#[cfg(test)]
mod tests;

#[cfg(all(feature = "native", windows))]
mod native;
#[cfg(all(feature = "native", not(windows)))]
#[path = "unsupported.rs"]
mod native;
#[cfg(feature = "native")]
pub use native::{InputHost, InputReceiver, channel};

/// Viewports merge controller buttons with camera shortcuts. Games receive
/// separate button identities and perform action mapping in the simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ButtonLayout {
    #[default]
    Viewport,
    Game,
}

/// Logical key codes shared by simulation, camera and scene controllers.
pub mod input_keys {
    pub const KEY_W: u32 = 1;
    pub const KEY_S: u32 = 2;
    pub const KEY_A: u32 = 3;
    pub const KEY_D: u32 = 4;
    pub const KEY_E: u32 = 5;
    pub const KEY_Q: u32 = 6;
    pub const KEY_SPACE: u32 = 7;
    pub const KEY_SHIFT: u32 = 8;
    pub const KEY_CTRL: u32 = 9;
    pub const KEY_TOGGLE_TOUR: u32 = 10;
    pub const KEY_PAUSE: u32 = 11;
    pub const KEY_STEP: u32 = 12;
    pub const PAD_A: u32 = 13;
    pub const PAD_B: u32 = 14;
    pub const PAD_X: u32 = 15;
    pub const PAD_Y: u32 = 16;
    pub const PAD_START: u32 = 17;
    pub const PAD_BACK: u32 = 18;
    pub const PAD_LB: u32 = 19;
    pub const PAD_RB: u32 = 20;
    pub const PAD_LS: u32 = 21;
    pub const PAD_RS: u32 = 22;
    pub const PAD_UP: u32 = 23;
    pub const PAD_DOWN: u32 = 24;
    pub const PAD_LEFT: u32 = 25;
    pub const PAD_RIGHT: u32 = 26;
    pub const KEY_R: u32 = 27;
}

/// Events are delivered in order. Reset clears held keys and axes on every consumer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputEvent {
    KeyState {
        code: u32,
        pressed: bool,
    },
    /// Relative displacement in logical pixels. Already integrated over time.
    MouseDelta {
        dx: f32,
        dy: f32,
    },
    Scroll {
        delta: f32,
    },
    Pan {
        dx: f32,
        dy: f32,
    },
    Reset,
    ToggleTour,
    /// Persistent right/forward and elevation axes, each in [-1, 1].
    Axes {
        movement: [f32; 2],
        lift: f32,
    },
    /// 0 = normal, 1..=8 = numbered shortcuts, 255 = cycle.
    DebugView(u8),
}
