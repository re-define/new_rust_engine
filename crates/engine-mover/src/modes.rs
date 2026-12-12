use crate::mover::{MoverInputCmd, MoverSyncState, ProposedMove};
use glam::{DVec3, Vec3};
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
    fn evaluate_transition(&self, _input: &MoverInputCmd, state: &MoverSyncState)
    -> Option<ModeId>;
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

    fn evaluate_transition(
        &self,
        _input: &MoverInputCmd,
        state: &MoverSyncState,
    ) -> Option<ModeId> {
        if !state.grounded {
            return Some(ModeId::Falling);
        }
        None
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
        Self {
            gravity: -16.0,
            air_control: 5.0,
            walk_speed: WalkingMode::default().walk_speed,
            sprint_speed: WalkingMode::default().sprint_speed,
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
        // No input preserves momentum. Steering approaches the requested speed
        // without injecting more speed on every airborne step.
        let intent = input.move_intent.with_y(0.).clamp_length_max(1.);
        if intent.length_squared() > 1e-6 {
            let target = intent
                * if input.sprint_down {
                    self.sprint_speed
                } else {
                    self.walk_speed
                };
            vel += (target - vel.with_y(0.)).clamp_length_max(self.air_control * dt);
        }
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
            apex_height: 1.1,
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
        dt: f32,
    ) -> ProposedMove {
        let Some(path) = state.vault else {
            return ProposedMove::default();
        };
        let u = ((state.mode_time + dt) / self.duration_s).min(1.);
        let target = path.start.lerp(path.end, f64::from(u))
            + DVec3::Y * f64::from(path.lift * 4. * u * (1. - u));
        ProposedMove {
            linear_velocity: (target - state.position).as_vec3() / dt,
            ..Default::default()
        }
    }

    fn evaluate_transition(
        &self,
        _input: &MoverInputCmd,
        state: &MoverSyncState,
    ) -> Option<ModeId> {
        if state.mode_time >= self.duration_s || state.vault.is_none() {
            Some(if state.grounded {
                ModeId::Walking
            } else {
                ModeId::Falling
            })
        } else {
            None
        }
    }
}
