use crate::mover::{MoverInputCmd, MoverSyncState, ProposedMove};
use glam::Vec3;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[inline]
pub(crate) fn horizontal_intent(input: &MoverInputCmd) -> Vec3 {
    input.move_intent.with_y(0.0).clamp_length_max(1.0)
}

/// Open movement mode identifier supporting built-in locomotion presets (`0..1024`)
/// and arbitrary game/plugin custom modes (`>= 1024`, e.g. Swimming, Flying, Climbing, Driving).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModeId(pub u32);

impl ModeId {
    pub const WALKING: Self = Self(0);
    pub const FALLING: Self = Self(1);
    pub const VAULTING: Self = Self(2);
    pub const MANTLING: Self = Self(3);
    pub const SLIDING: Self = Self(4);
    /// First numeric ID reserved for user/plugin-defined movement modes.
    pub const FIRST_CUSTOM: u32 = 1024;

    pub const fn custom(offset: u32) -> Self {
        Self(Self::FIRST_CUSTOM.saturating_add(offset))
    }

    /// Deterministically hash a custom mode name into the open custom ID space (`>= FIRST_CUSTOM`).
    pub const fn from_name(name: &str) -> Self {
        let b = name.as_bytes();
        let mut h: u32 = 0x811c_9dc5;
        let mut i = 0;
        while i < b.len() {
            h ^= b[i] as u32;
            h = h.wrapping_mul(0x0100_0193);
            i += 1;
        }
        Self(Self::FIRST_CUSTOM.saturating_add(h % (u32::MAX - Self::FIRST_CUSTOM)))
    }

    #[inline]
    pub const fn is_traversal(self) -> bool {
        self.0 == Self::VAULTING.0 || self.0 == Self::MANTLING.0
    }
}

impl Default for ModeId {
    fn default() -> Self {
        Self::WALKING
    }
}

impl Serialize for ModeId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::WALKING => serializer.serialize_str("Walking"),
            Self::FALLING => serializer.serialize_str("Falling"),
            Self::VAULTING => serializer.serialize_str("Vaulting"),
            Self::MANTLING => serializer.serialize_str("Mantling"),
            Self::SLIDING => serializer.serialize_str("Sliding"),
            Self(id) => serializer.serialize_u32(id),
        }
    }
}

impl<'de> Deserialize<'de> for ModeId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Name(String),
            Id(u32),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Id(id) => Ok(Self(id)),
            Raw::Name(s) => Ok(match s.as_str() {
                "Walking" | "walking" => Self::WALKING,
                "Falling" | "falling" => Self::FALLING,
                "Vaulting" | "vaulting" => Self::VAULTING,
                "Mantling" | "mantling" => Self::MANTLING,
                "Sliding" | "sliding" => Self::SLIDING,
                other => Self::from_name(other),
            }),
        }
    }
}

/// Per-step simulation context passed to every `MovementMode`.
#[derive(Clone, Copy, Debug)]
pub struct MoveContext {
    pub dt: f32,
    pub gravity: f32,
    /// Aggregate speed multiplier from active `MovementModifier`s on `SimBlackboard` (default `1.0`).
    pub speed_scale: f32,
}

/// Mutually exclusive locomotion mode (only one active per Mover at any instant).
/// Games register custom modes via `MoverComponent::register_mode(id, Arc::new(mode))`.
pub trait MovementMode: Send + Sync + 'static {
    fn generate_move(
        &self,
        input: &MoverInputCmd,
        state: &MoverSyncState,
        ctx: MoveContext,
    ) -> ProposedMove;
    fn evaluate_transition(
        &self,
        _input: &MoverInputCmd,
        _state: &MoverSyncState,
    ) -> Option<ModeId> {
        None
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WalkingMode {
    pub walk_speed: f32,
    pub sprint_speed: f32,
    pub accel: f32,
}

impl Default for WalkingMode {
    fn default() -> Self {
        Self {
            walk_speed: 3.4,
            sprint_speed: 6.2,
            accel: 16.0,
        }
    }
}

impl WalkingMode {
    #[inline]
    pub(crate) fn target_speed(&self, sprint_down: bool, speed_scale: f32) -> f32 {
        let base = if sprint_down {
            self.sprint_speed
        } else {
            self.walk_speed
        };
        base * speed_scale
    }
}

impl MovementMode for WalkingMode {
    fn generate_move(
        &self,
        input: &MoverInputCmd,
        state: &MoverSyncState,
        ctx: MoveContext,
    ) -> ProposedMove {
        let desired =
            horizontal_intent(input) * self.target_speed(input.sprint_down, ctx.speed_scale);
        let cur_h = state.velocity.with_y(0.);
        let blended = cur_h.lerp(desired, (self.accel * ctx.dt).min(1.0));
        ProposedMove {
            linear_velocity: blended,
            delta_yaw: 0.0,
        }
    }

    fn evaluate_transition(
        &self,
        _input: &MoverInputCmd,
        state: &MoverSyncState,
    ) -> Option<ModeId> {
        (!state.grounded).then_some(ModeId::FALLING)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FallingMode {
    pub gravity: f32,
    pub air_control: f32,
    pub walk_speed: f32,
    pub sprint_speed: f32,
}

impl Default for FallingMode {
    fn default() -> Self {
        let walk = WalkingMode::default();
        Self {
            gravity: -16.0,
            air_control: 5.0,
            walk_speed: walk.walk_speed,
            sprint_speed: walk.sprint_speed,
        }
    }
}

impl MovementMode for FallingMode {
    fn generate_move(
        &self,
        input: &MoverInputCmd,
        state: &MoverSyncState,
        ctx: MoveContext,
    ) -> ProposedMove {
        let mut vel = state.velocity;
        let intent = horizontal_intent(input);
        if intent.length_squared() > 1e-6 {
            let target = intent
                * if input.sprint_down {
                    self.sprint_speed
                } else {
                    self.walk_speed
                }
                * ctx.speed_scale;
            vel += (target - vel.with_y(0.)).clamp_length_max(self.air_control * ctx.dt);
        }
        vel.y += self.gravity * ctx.dt;
        ProposedMove {
            linear_velocity: vel,
            delta_yaw: 0.0,
        }
    }

    fn evaluate_transition(
        &self,
        _input: &MoverInputCmd,
        state: &MoverSyncState,
    ) -> Option<ModeId> {
        (state.grounded && state.velocity.y <= 0.05).then_some(ModeId::WALKING)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TraversalMode;

impl MovementMode for TraversalMode {
    fn generate_move(
        &self,
        input: &MoverInputCmd,
        _: &MoverSyncState,
        ctx: MoveContext,
    ) -> ProposedMove {
        let root = input.warped_root_motion.unwrap_or_default();
        ProposedMove {
            linear_velocity: root.translation / ctx.dt,
            delta_yaw: root.yaw_delta,
        }
    }

    fn evaluate_transition(
        &self,
        _input: &MoverInputCmd,
        state: &MoverSyncState,
    ) -> Option<ModeId> {
        if state
            .traversal
            .is_none_or(|path| state.mode_time >= path.duration_s)
        {
            Some(if state.grounded {
                ModeId::WALKING
            } else {
                ModeId::FALLING
            })
        } else {
            None
        }
    }
}

/// A planted slide loses speed. Under a low ceiling it becomes a steerable
/// crouch until a standing capsule fits again.
#[derive(Clone, Copy, Debug)]
pub struct SlidingMode {
    pub duration_s: f32,
    pub entry_speed: f32,
    pub drag: f32,
    pub crawl_speed: f32,
    pub capsule_half_height: f32,
}

impl Default for SlidingMode {
    fn default() -> Self {
        Self {
            duration_s: 0.75,
            entry_speed: 7.2,
            drag: 5.8,
            crawl_speed: 1.65,
            capsule_half_height: 0.20,
        }
    }
}

impl MovementMode for SlidingMode {
    fn generate_move(
        &self,
        input: &MoverInputCmd,
        state: &MoverSyncState,
        ctx: MoveContext,
    ) -> ProposedMove {
        let motion = state.velocity.with_y(0.);
        let mut velocity = if state.mode_time < self.duration_s {
            motion.normalize_or_zero() * (motion.length() - self.drag * ctx.dt).max(0.)
        } else {
            let intent = horizontal_intent(input);
            motion.lerp(intent * self.crawl_speed, (18. * ctx.dt).min(1.))
        };
        if !state.grounded {
            velocity.y = state.velocity.y + ctx.gravity * ctx.dt;
        }
        ProposedMove {
            linear_velocity: velocity,
            ..Default::default()
        }
    }
}
