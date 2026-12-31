//! CPU interface for statically linked game projects. The executable owns
//! presentation and files. A project only registers scenes and ECS systems.
mod replay;
pub use replay::Replay;

use crate::{InputEvent, SceneClock, SceneRegistry, authoring::World, input_keys::*};
use anyhow::{Result, ensure};
use glam::Vec2;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub trait GameProject {
    const LOGIC: &'static str;
    const ACTIONS: &'static [&'static str];
    fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()>;

    /// Optional, sampled only when recording a diagnostic trace.
    fn inspect(_world: &World) -> serde_json::Value {
        serde_json::Value::Null
    }
}

/// Set by scheduled systems. Pause affects the next clock plan. Snapshot extraction
/// consumes a camera cut once, even if the clock is stopped.
#[derive(Default)]
pub struct GameFlow {
    pub paused: bool,
    pub camera_cut: bool,
    pub exit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Binding {
    W,
    S,
    A,
    D,
    Q,
    E,
    Space,
    Shift,
    Ctrl,
    P,
    N,
    R,
    F,
    PadA,
    PadB,
    PadX,
    PadY,
    PadStart,
    PadBack,
    PadLb,
    PadRb,
    PadLs,
    PadRs,
    PadUp,
    PadDown,
    PadLeft,
    PadRight,
    StickUp,
    StickDown,
    StickLeft,
    StickRight,
}

impl Binding {
    fn key(self) -> Option<u32> {
        Some(match self {
            Self::W => KEY_W,
            Self::S => KEY_S,
            Self::A => KEY_A,
            Self::D => KEY_D,
            Self::Q => KEY_Q,
            Self::E => KEY_E,
            Self::Space => KEY_SPACE,
            Self::Shift => KEY_SHIFT,
            Self::Ctrl => KEY_CTRL,
            Self::P => KEY_PAUSE,
            Self::N => KEY_STEP,
            Self::R => KEY_R,
            Self::F => KEY_TOGGLE_TOUR,
            Self::PadA => PAD_A,
            Self::PadB => PAD_B,
            Self::PadX => PAD_X,
            Self::PadY => PAD_Y,
            Self::PadStart => PAD_START,
            Self::PadBack => PAD_BACK,
            Self::PadLb => PAD_LB,
            Self::PadRb => PAD_RB,
            Self::PadLs => PAD_LS,
            Self::PadRs => PAD_RS,
            Self::PadUp => PAD_UP,
            Self::PadDown => PAD_DOWN,
            Self::PadLeft => PAD_LEFT,
            Self::PadRight => PAD_RIGHT,
            _ => return None,
        })
    }
}

pub type ActionMap = BTreeMap<String, Vec<Binding>>;

/// Compiled once on load. One action can be held by several independent
/// keyboard and controller buttons without releasing early.
pub struct GameInput {
    actions: BTreeMap<String, Action>,
    look_scale: f32,
    /// A device reset occurred in this batch. Consumers must also drop buffered edges.
    pub reset: bool,
    pub look: Vec2,
    pub wheel: f32,
}

struct Action {
    keys: u32,
    axes: Vec<Binding>,
    down: u32,
    analog: f32,
    pressed: bool,
}

impl Action {
    fn value(&self) -> f32 {
        if self.down != 0 { 1. } else { self.analog }
    }

    fn sample(&mut self, event: InputEvent) {
        let active = self.value() > 0.;
        match event {
            InputEvent::KeyState { code, pressed } if code < 32 => {
                let bit = (1 << code) & self.keys;
                if pressed {
                    self.down |= bit;
                } else {
                    self.down &= !bit;
                }
            }
            InputEvent::Axes {
                movement: [x, y], ..
            } => {
                self.analog = self
                    .axes
                    .iter()
                    .map(|binding| match binding {
                        Binding::StickUp => y,
                        Binding::StickDown => -y,
                        Binding::StickRight => x,
                        Binding::StickLeft => -x,
                        _ => unreachable!("keys are compiled into a mask"),
                    })
                    .fold(0_f32, f32::max)
                    .min(1.);
            }
            InputEvent::Reset => {
                self.down = 0;
                self.analog = 0.;
                self.pressed = false;
            }
            _ => return,
        }
        self.pressed |= !active && self.value() > 0.;
    }
}

impl GameInput {
    pub fn new<P: GameProject>(map: &ActionMap, look_scale: f32) -> Result<Self> {
        ensure!(
            look_scale.is_finite() && (0.00001..=1.).contains(&look_scale),
            "invalid look scale"
        );
        ensure!(
            map.len() == P::ACTIONS.len(),
            "action count differs from {}",
            P::LOGIC
        );
        let mut actions = BTreeMap::new();
        for &name in P::ACTIONS {
            let Some(bindings) = map.get(name) else {
                anyhow::bail!("unbound game action {name}");
            };
            ensure!(
                !name.is_empty() && !bindings.is_empty() && !actions.contains_key(name),
                "empty or duplicate action {name}"
            );
            let mut keys = 0;
            let mut axes = vec![];
            for (index, &b) in bindings.iter().enumerate() {
                ensure!(
                    !bindings[..index].contains(&b),
                    "duplicate binding {b:?} for {name}"
                );
                if let Some(key) = b.key() {
                    keys |= 1 << key;
                } else {
                    axes.push(b);
                }
            }
            actions.insert(
                name.to_owned(),
                Action {
                    keys,
                    axes,
                    down: 0,
                    pressed: false,
                    analog: 0.,
                },
            );
        }
        Ok(Self {
            actions,
            look_scale,
            reset: false,
            look: Vec2::ZERO,
            wheel: 0.,
        })
    }

    pub fn update(&mut self, events: impl IntoIterator<Item = InputEvent>) {
        self.reset = false;
        self.look = Vec2::ZERO;
        self.wheel = 0.;
        for action in self.actions.values_mut() {
            action.pressed = false;
        }
        for event in events {
            match event {
                InputEvent::Reset => {
                    self.reset = true;
                    self.look = Vec2::ZERO;
                    self.wheel = 0.;
                }
                InputEvent::MouseDelta { dx, dy } if dx.is_finite() && dy.is_finite() => {
                    self.look += Vec2::new(dx, dy) * self.look_scale;
                }
                InputEvent::Scroll { delta } if delta.is_finite() => self.wheel += delta,
                InputEvent::Axes { movement, .. } if !movement.into_iter().all(f32::is_finite) => {
                    continue;
                }
                _ => {}
            }
            for action in self.actions.values_mut() {
                action.sample(event);
            }
        }
    }

    pub fn value(&self, name: &str) -> f32 {
        self.actions[name].value()
    }
    pub fn pressed(&self, name: &str) -> bool {
        self.actions[name].pressed
    }
}
