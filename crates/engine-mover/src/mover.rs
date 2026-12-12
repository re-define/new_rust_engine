use crate::layered::{LayeredMove, MixMode};
use crate::modes::{FallingMode, ModeId, MovementMode, VaultingMode, WalkingMode};
use engine_core::EntityId;
use engine_physics::PhysicsSceneQuery;
use glam::{DVec3, Quat, Vec3};
use serde::{Deserialize, Serialize};

/// Root motion displacement produced by UAF (`MotionMatchingTrait` -> `MotionWarpingTrait`).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct RootMotionDelta {
    pub translation: Vec3,
    pub yaw_delta: f32,
    pub ignore_obstacles: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TrajectoryPoint {
    pub time_offset_s: f32,
    pub local_offset: Vec3,
    pub facing_dir: Vec3,
}

/// Future trajectory predicted by Mover 2.0 at +0.2s, +0.4s, +0.6s for UAF Motion Matching.
#[derive(Clone, Copy, Debug, Default)]
pub struct TrajectoryPrediction {
    pub points: [TrajectoryPoint; 3],
    pub desired_speed: f32,
}

/// Authoritative Mover 2.0 state (pure data; safe to snapshot, network, or rollback).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct MoverSyncState {
    pub position: DVec3,
    pub orientation: Quat,
    pub velocity: Vec3,
    pub active_mode: ModeId,
    pub grounded: bool,
    pub ground_normal: Vec3,
    pub mode_time: f32,
}

impl Default for MoverSyncState {
    fn default() -> Self {
        Self {
            position: DVec3::ZERO,
            orientation: Quat::IDENTITY,
            velocity: Vec3::ZERO,
            active_mode: ModeId::Walking,
            grounded: true,
            ground_normal: Vec3::Y,
            mode_time: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MoverInputCmd {
    pub move_intent: Vec3, // world-space XZ desired direction (magnitude 0..1)
    pub look_dir: Vec3,
    pub jump_pressed: bool,
    pub vault_pressed: bool,
    pub sprint_down: bool,
    pub warped_root_motion: Option<RootMotionDelta>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ProposedMove {
    pub linear_velocity: Vec3,
    pub delta_yaw: f32,
    pub ignore_obstacles: bool,
    pub preferred_mode: Option<ModeId>,
}

#[derive(Default)]
struct MovementFrame {
    clock: engine_physics::SimulationClock,
    previous: Option<(DVec3, Quat)>,
    prediction: TrajectoryPrediction,
    last_buttons: u8,
    pending_buttons: u8,
    pending_root: Option<RootMotionDelta>,
}

/// Mover 2.0 controller instance bound to a movable entity.
pub struct MoverComponent {
    pub entity: EntityId,
    pub state: MoverSyncState,
    pub capsule_half_height: f32,
    pub capsule_radius: f32,
    pub max_walk_speed: f32,
    pub max_sprint_speed: f32,
    pub layered_moves: Vec<Box<dyn LayeredMove>>,
    frame: MovementFrame,
    walking: WalkingMode,
    falling: FallingMode,
    vaulting: VaultingMode,
}

impl MoverComponent {
    pub fn new(entity: EntityId, start_pos: DVec3, start_rot: Quat) -> Self {
        Self {
            entity,
            state: MoverSyncState {
                position: start_pos,
                orientation: start_rot,
                ..Default::default()
            },
            capsule_half_height: 0.55,
            capsule_radius: 0.30,
            max_walk_speed: 3.4,
            max_sprint_speed: 6.2,
            layered_moves: Vec::new(),
            frame: MovementFrame::default(),
            walking: WalkingMode::default(),
            falling: FallingMode::default(),
            vaulting: VaultingMode::default(),
        }
    }

    pub fn set_speeds(&mut self, walk_speed: f32, sprint_speed: f32) {
        self.max_walk_speed = walk_speed;
        self.max_sprint_speed = sprint_speed;
        self.walking.walk_speed = walk_speed;
        self.walking.sprint_speed = sprint_speed;
    }

    pub fn queue_layered_move(&mut self, lm: Box<dyn LayeredMove>) {
        self.layered_moves.push(lm);
    }

    fn active_mode_ref(&self) -> &dyn MovementMode {
        match self.state.active_mode {
            ModeId::Walking => &self.walking,
            ModeId::Falling => &self.falling,
            ModeId::Vaulting => &self.vaulting,
        }
    }

    /// Sample intent once per frame, consume press edges once, and conserve animation
    /// displacement across zero or multiple simulation steps.
    pub fn simulate_frame(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        dt: f32,
    ) -> TrajectoryPrediction {
        let buttons = u8::from(input.jump_pressed) | (u8::from(input.vault_pressed) << 1);
        self.frame.pending_buttons |= buttons & !self.frame.last_buttons;
        self.frame.last_buttons = buttons;
        if let Some(delta) = input.warped_root_motion {
            let pending = self.frame.pending_root.get_or_insert_with(Default::default);
            pending.translation += delta.translation;
            pending.yaw_delta += delta.yaw_delta;
            pending.ignore_obstacles |= delta.ignore_obstacles;
        }
        let steps = self.frame.clock.advance(dt);
        if steps > 0 {
            let mut cmd = *input;
            cmd.warped_root_motion = self.frame.pending_root.take().map(|mut root| {
                root.translation /= steps as f32;
                root.yaw_delta /= steps as f32;
                root
            });
            for _ in 0..steps {
                cmd.jump_pressed = self.frame.pending_buttons & 1 != 0;
                cmd.vault_pressed = self.frame.pending_buttons & 2 != 0;
                self.frame.pending_buttons = 0;
                self.frame.previous = Some((self.state.position, self.state.orientation));
                self.frame.prediction =
                    self.simulate_step(&cmd, query, engine_physics::SimulationClock::STEP);
            }
        }
        self.frame.prediction
    }

    pub fn reset_frame(&mut self) {
        self.frame = MovementFrame::default();
    }

    pub fn display_pose(&self) -> Option<(DVec3, Quat)> {
        let (pos, rot) = self.frame.previous?;
        let alpha = self.frame.clock.alpha();
        Some((
            pos.lerp(self.state.position, alpha as f64),
            rot.slerp(self.state.orientation, alpha),
        ))
    }

    /// Execute one deterministic Mover 2.0 adjudication step:
    /// 1) Active `MovementMode` generates base `ProposedMove`.
    /// 2) All active `LayeredMoves` mix in (`Additive` / `Override` / `Blend`) and expire cleanly.
    /// 3) Sweep & Slide against `PhysicsSceneQuery` (when provided) resolves collisions.
    /// 4) Evaluates `MovementMode` transition rules & updates `MoverSyncState`.
    /// 5) Produces 3-point future `TrajectoryPrediction` for UAF Motion Matching.
    pub fn simulate_step(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        dt: f32,
    ) -> TrajectoryPrediction {
        let dt = dt.clamp(1e-4, 0.05);

        // 1. Base mode proposed move
        let mut proposed = self.active_mode_ref().generate_move(input, &self.state, dt);

        // 2. Mix active Layered Moves (Dash / Knockback / RootMotionWarpMove)
        let mut i = 0;
        while i < self.layered_moves.len() {
            let mix = self.layered_moves[i].mix_mode();
            let (lm_move, finished) = self.layered_moves[i].generate_move(&self.state, dt);
            match mix {
                MixMode::Additive => {
                    proposed.linear_velocity += lm_move.linear_velocity;
                    proposed.delta_yaw += lm_move.delta_yaw;
                }
                MixMode::Override => {
                    proposed.linear_velocity = lm_move.linear_velocity;
                    proposed.delta_yaw = lm_move.delta_yaw;
                }
                MixMode::Blend(w) => {
                    let w = w.clamp(0.0, 1.0);
                    proposed.linear_velocity =
                        proposed.linear_velocity.lerp(lm_move.linear_velocity, w);
                    proposed.delta_yaw = proposed.delta_yaw * (1.0 - w) + lm_move.delta_yaw * w;
                }
            }
            if lm_move.ignore_obstacles {
                proposed.ignore_obstacles = true;
            }
            if finished {
                self.layered_moves.swap_remove(i);
            } else {
                i += 1;
            }
        }

        // Apply optional warped root motion directly from UAF when present
        if let Some(rm) = input.warped_root_motion {
            if rm.translation.length_squared() > 1e-8 {
                proposed.linear_velocity = rm.translation / dt;
            }
            proposed.delta_yaw += rm.yaw_delta;
            if rm.ignore_obstacles {
                proposed.ignore_obstacles = true;
            }
        }

        // 3. Sweep & Slide collision resolution
        let mut delta = proposed.linear_velocity * dt;
        if let Some(q) = query
            && !proposed.ignore_obstacles
            && delta.length_squared() > 1e-8
        {
            let center = self.state.position
                + DVec3::new(
                    0.0,
                    f64::from(self.capsule_half_height + self.capsule_radius),
                    0.0,
                );
            if let Some(hit) = q.sweep_capsule(
                center,
                self.capsule_half_height,
                self.capsule_radius,
                delta,
                Some(self.entity),
            ) {
                let safe = delta * (hit.toi - 0.02).max(0.0);
                let rem = delta - safe;
                // Slide remaining displacement along collision surface plane
                let slide = rem - hit.normal * rem.dot(hit.normal);
                delta = safe + slide;
                if hit.normal.y > 0.6 {
                    self.state.grounded = true;
                    self.state.ground_normal = hit.normal;
                }
            }
        }

        self.state.position += delta.as_dvec3();
        self.state.velocity = delta / dt;

        // Ground snap / probe
        if let Some(q) = query {
            let probe = self.state.position + DVec3::new(0.0, 0.35, 0.0);
            if let Some(ghit) = q.raycast_down(probe, 0.65, Some(self.entity))
                && self.state.velocity.y <= 0.1
            {
                self.state.position.y = ghit.point.y;
                self.state.velocity.y = 0.0;
                self.state.grounded = true;
                self.state.ground_normal = ghit.normal;
            } else if self.state.active_mode == ModeId::Walking && self.state.position.y > 0.08 {
                self.state.grounded = false;
            }
        } else if self.state.position.y <= 0.0 {
            self.state.position.y = 0.0;
            if self.state.velocity.y < 0.0 {
                self.state.velocity.y = 0.0;
            }
            self.state.grounded = true;
            self.state.ground_normal = Vec3::Y;
        }

        // Smooth orientation toward explicit look_dir (preserves strafing & backward retreat) or movement velocity
        if proposed.delta_yaw.abs() > 1e-5 {
            self.state.orientation =
                (Quat::from_rotation_y(proposed.delta_yaw) * self.state.orientation).normalize();
        } else {
            let look_h = Vec3::new(input.look_dir.x, 0.0, input.look_dir.z);
            let horiz = Vec3::new(self.state.velocity.x, 0.0, self.state.velocity.z);
            let dir = if look_h.length_squared() > 0.01 {
                look_h
            } else {
                horiz
            };
            if dir.length_squared() > 0.04 {
                let target_yaw = dir.x.atan2(dir.z);
                let target_q = Quat::from_rotation_y(target_yaw);
                self.state.orientation =
                    self.state.orientation.slerp(target_q, (dt * 10.0).min(1.0));
            }
        }

        // 4. Mode transitions
        self.state.mode_time += dt;
        let next_mode = proposed.preferred_mode.or_else(|| {
            self.active_mode_ref()
                .evaluate_transition(input, &self.state)
        });
        if let Some(m) = next_mode
            && m != self.state.active_mode
        {
            self.state.active_mode = m;
            self.state.mode_time = 0.0;
            if m == ModeId::Falling && input.jump_pressed {
                self.state.velocity.y = 5.6;
                self.state.grounded = false;
            }
        }

        // 5. Predict future trajectory (+0.2s, +0.4s, +0.6s) in character-local space for UAF Motion Matching
        let inv_rot = self.state.orientation.inverse();
        let target_speed = if input.sprint_down {
            self.max_sprint_speed
        } else {
            self.max_walk_speed
        };
        let desired_vel = Vec3::new(input.move_intent.x, 0.0, input.move_intent.z) * target_speed;
        let mut pts = [TrajectoryPoint::default(); 3];
        for (idx, t) in [0.2f32, 0.4, 0.6].into_iter().enumerate() {
            let pred_vel = self.state.velocity.lerp(desired_vel, (t * 2.5).min(1.0));
            let world_off = Vec3::new(pred_vel.x * t, 0.0, pred_vel.z * t);
            let local_off = inv_rot * world_off;
            let facing_w = if desired_vel.length_squared() > 0.01 {
                desired_vel.normalize()
            } else {
                self.state.orientation * Vec3::Z
            };
            pts[idx] = TrajectoryPoint {
                time_offset_s: t,
                local_offset: local_off,
                facing_dir: (inv_rot * facing_w).normalize_or_zero(),
            };
        }

        TrajectoryPrediction {
            points: pts,
            desired_speed: desired_vel.length(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_movement_preserves_short_press_and_frame_rate_independent_travel() {
        let run = |fps: u32| {
            let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
            for i in 0..fps {
                mover.simulate_frame(
                    &MoverInputCmd {
                        move_intent: Vec3::X,
                        jump_pressed: i == 0,
                        ..Default::default()
                    },
                    None,
                    1. / fps as f32,
                );
                if i == fps / 4 {
                    assert!(mover.state.position.y > 0.5);
                }
            }
            mover.state.position
        };
        let reference = run(60);
        for fps in [30, 144] {
            assert!(reference.distance(run(fps)) < 1e-5);
        }
    }
}
