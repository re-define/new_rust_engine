//! Open `AnimState` identifier with built-in locomotion states and interned custom states.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::fmt;
use std::sync::{OnceLock, RwLock};

/// Open animation state identifier supporting built-in locomotion presets (`0..11`)
/// and arbitrary game/plugin custom states registered via [`AnimState::from_name`].
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct AnimState(pub u32);

impl AnimState {
    pub const IDLE: Self = Self(0);
    pub const WALK: Self = Self(1);
    pub const RUN: Self = Self(2);
    pub const JUMP: Self = Self(3);
    pub const DOUBLE_JUMP: Self = Self(4);
    pub const FALL: Self = Self(5);
    pub const VAULT: Self = Self(6);
    pub const LAND: Self = Self(7);
    pub const MANTLE: Self = Self(8);
    pub const SLIDE: Self = Self(9);
    pub const DASH: Self = Self(10);
    pub const FIRST_CUSTOM: u32 = 1024;

    pub const ALL: [Self; 11] = [
        Self::IDLE,
        Self::WALK,
        Self::RUN,
        Self::JUMP,
        Self::DOUBLE_JUMP,
        Self::FALL,
        Self::VAULT,
        Self::LAND,
        Self::MANTLE,
        Self::SLIDE,
        Self::DASH,
    ];

    pub const fn id(self) -> u32 {
        self.0
    }

    pub const fn builtin_name(self) -> Option<&'static str> {
        match self.0 {
            0 => Some("Idle"),
            1 => Some("Walk"),
            2 => Some("Run"),
            3 => Some("Jump"),
            4 => Some("DoubleJump"),
            5 => Some("Fall"),
            6 => Some("Vault"),
            7 => Some("Land"),
            8 => Some("Mantle"),
            9 => Some("Slide"),
            10 => Some("Dash"),
            _ => None,
        }
    }

    /// Intern or look up an animation state by name (built-in snake_case/PascalCase or custom).
    pub fn from_name(name: &str) -> Self {
        match name {
            "idle" | "Idle" => return Self::IDLE,
            "walk" | "Walk" => return Self::WALK,
            "run" | "Run" => return Self::RUN,
            "jump" | "Jump" => return Self::JUMP,
            "double_jump" | "DoubleJump" => return Self::DOUBLE_JUMP,
            "fall" | "Fall" => return Self::FALL,
            "vault" | "Vault" => return Self::VAULT,
            "land" | "Land" => return Self::LAND,
            "mantle" | "Mantle" => return Self::MANTLE,
            "slide" | "Slide" => return Self::SLIDE,
            "dash" | "Dash" => return Self::DASH,
            _ => {}
        }
        let table = custom_anim_states();
        if let Some(&id) = table.read().unwrap().by_name.get(name) {
            return id;
        }
        let mut guard = table.write().unwrap();
        if let Some(&id) = guard.by_name.get(name) {
            return id;
        }
        let id = Self(Self::FIRST_CUSTOM + guard.by_id.len() as u32);
        guard.by_name.insert(name.to_owned(), id);
        guard.by_id.push(name.to_owned());
        id
    }

    pub fn name(self) -> String {
        if let Some(builtin) = self.builtin_name() {
            return builtin.to_owned();
        }
        let table = custom_anim_states().read().unwrap();
        self.0
            .checked_sub(Self::FIRST_CUSTOM)
            .and_then(|idx| table.by_id.get(idx as usize).cloned())
            .unwrap_or_else(|| format!("Custom({})", self.0))
    }
}

struct AnimStateTable {
    by_name: HashMap<String, AnimState>,
    by_id: Vec<String>,
}

fn custom_anim_states() -> &'static RwLock<AnimStateTable> {
    static TABLE: OnceLock<RwLock<AnimStateTable>> = OnceLock::new();
    TABLE.get_or_init(|| {
        RwLock::new(AnimStateTable {
            by_name: HashMap::new(),
            by_id: Vec::new(),
        })
    })
}

impl fmt::Debug for AnimState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name())
    }
}

impl fmt::Display for AnimState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name())
    }
}

impl Serialize for AnimState {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let s = match *self {
            Self::IDLE => "idle",
            Self::WALK => "walk",
            Self::RUN => "run",
            Self::JUMP => "jump",
            Self::DOUBLE_JUMP => "double_jump",
            Self::FALL => "fall",
            Self::VAULT => "vault",
            Self::LAND => "land",
            Self::MANTLE => "mantle",
            Self::SLIDE => "slide",
            Self::DASH => "dash",
            other => return serializer.serialize_str(&other.name()),
        };
        serializer.serialize_str(s)
    }
}

impl<'de> Deserialize<'de> for AnimState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        if name.trim().is_empty() {
            return Err(serde::de::Error::custom(
                "animation state name cannot be empty",
            ));
        }
        Ok(Self::from_name(&name))
    }
}
