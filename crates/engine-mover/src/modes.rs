use crate::mover::{MoverInputCmd, MoverSyncState, ProposedMove};
use glam::Vec3;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModeId {
    Walking,
    Falling,
    Vaulting,
}

/// Mutually exclusive locomotion mode (only one active per Mover at any instant).
pub trait MovementMode: Send + Sync + 'static {
    fn id(&self) -> ModeId;
    fn generate_move(&self, input: &MoverInputCmd, state: &MoverSyncState, dt: f32)
    -> ProposedMove;
    fn evaluate_transition(&self, input: &MoverInputCmd, state: &MoverSyncState) -> Option<ModeId>;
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

impl MovementMode for WalkingMode {
    fn id(&self) -> ModeId {
        ModeId::Walking
    }

    fn generate_move(
        &self,
        input: &MoverInputCmd,
        state: &MoverSyncState,
        dt: f32,
    ) -> ProposedMove {
        let max_spd = if input.sprint_down {
            self.sprint_speed
        } else {
            self.walk_speed
        };
        let intent = Vec3::new(input.move_intent.x, 0.0, input.move_intent.z);
        let desired = if intent.length_squared() > 1.0 {
            intent.normalize() * max_spd
        } else {
            intent * max_spd
        };
        let cur_h = Vec3::new(state.velocity.x, 0.0, state.velocity.z);
        let blended = cur_h.lerp(desired, (self.accel * dt).min(1.0));
        ProposedMove {
            linear_velocity: Vec3::new(blended.x, 0.0, blended.z),
            delta_yaw: 0.0,
            ignore_obstacles: false,
            preferred_mode: None,
        }
    }

    fn evaluate_transition(&self, input: &MoverInputCmd, state: &MoverSyncState) -> Option<ModeId> {
        if input.vault_pressed {
            return Some(ModeId::Vaulting);
        }
        if input.jump_pressed || !state.grounded {
            return Some(ModeId::Falling);
        }
        None
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FallingMode {
    pub gravity: f32,
    pub air_control: f32,
}

impl Default for FallingMode {
    fn default() -> Self {
        Self {
            gravity: -16.0,
            air_control: 3.0,
        }
    }
}

impl MovementMode for FallingMode {
    fn id(&self) -> ModeId {
        ModeId::Falling
    }

    fn generate_move(
        &self,
        input: &MoverInputCmd,
        state: &MoverSyncState,
        dt: f32,
    ) -> ProposedMove {
        let mut vel = state.velocity;
        vel.x += input.move_intent.x * self.air_control * dt;
        vel.z += input.move_intent.z * self.air_control * dt;
        vel.y += self.gravity * dt;
        ProposedMove {
            linear_velocity: vel,
            delta_yaw: 0.0,
            ignore_obstacles: false,
            preferred_mode: None,
        }
    }

    fn evaluate_transition(
        &self,
        _input: &MoverInputCmd,
        state: &MoverSyncState,
    ) -> Option<ModeId> {
        if state.grounded && state.velocity.y <= 0.05 {
            Some(ModeId::Walking)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VaultingMode {
    pub duration_s: f32,
    pub forward_speed: f32,
    pub apex_height: f32,
}

impl Default for VaultingMode {
    fn default() -> Self {
        Self {
            duration_s: 0.72,
            forward_speed: 4.5,
            apex_height: 1.25,
        }
    }
}

impl MovementMode for VaultingMode {
    fn id(&self) -> ModeId {
        ModeId::Vaulting
    }

    fn generate_move(
        &self,
        _input: &MoverInputCmd,
        state: &MoverSyncState,
        _dt: f32,
    ) -> ProposedMove {
        let u = (state.mode_time / self.duration_s).clamp(0.0, 1.0);
        let fwd = state.orientation * Vec3::Z;
        // Parabolic vertical velocity derivative of sin(pi * u) * apex_height
        let vy = (std::f32::consts::PI * u).cos() * self.apex_height * std::f32::consts::PI
            / self.duration_s;
        ProposedMove {
            linear_velocity: Vec3::new(fwd.x * self.forward_speed, vy, fwd.z * self.forward_speed),
            delta_yaw: 0.0,
            ignore_obstacles: true,
            preferred_mode: None,
        }
    }

    fn evaluate_transition(
        &self,
        _input: &MoverInputCmd,
        state: &MoverSyncState,
    ) -> Option<ModeId> {
        if state.mode_time >= self.duration_s {
            Some(ModeId::Walking)
        } else {
            None
        }
    }
}
