use crate::mover::{MoverInputCmd, MoverSyncState, ProposedMove};
use glam::Vec3;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModeId {
    Walking,
    Falling,
    Vaulting,
    Mantling,
    Sliding,
}

/// Mutually exclusive locomotion mode (only one active per Mover at any instant).
pub trait MovementMode: Send + Sync + 'static {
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
pub struct TraversalMode;

impl MovementMode for TraversalMode {
    fn generate_move(&self, input: &MoverInputCmd, _: &MoverSyncState, dt: f32) -> ProposedMove {
        let root = input.warped_root_motion.unwrap_or_default();
        ProposedMove {
            linear_velocity: root.translation / dt,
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
                ModeId::Walking
            } else {
                ModeId::Falling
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
        dt: f32,
    ) -> ProposedMove {
        let motion = state.velocity.with_y(0.);
        let mut velocity = if state.mode_time < self.duration_s {
            motion.normalize_or_zero() * (motion.length() - self.drag * dt).max(0.)
        } else {
            let intent = input.move_intent.with_y(0.).clamp_length_max(1.);
            motion.lerp(intent * self.crawl_speed, (18. * dt).min(1.))
        };
        if !state.grounded {
            velocity.y = state.velocity.y + FallingMode::default().gravity * dt;
        }
        ProposedMove {
            linear_velocity: velocity,
            ..Default::default()
        }
    }
    fn evaluate_transition(&self, _: &MoverInputCmd, _: &MoverSyncState) -> Option<ModeId> {
        // The Mover checks overhead clearance before it can raise the capsule.
        None
    }
}
