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

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct VaultPath {
    pub start: DVec3,
    pub end: DVec3,
    pub lift: f32,
    pub support: DVec3,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MovementEvents {
    pub jump: u8,
    pub landed: bool,
    pub landing_speed: f32,
    pub vault_started: bool,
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
    #[serde(default)]
    pub support: Option<EntityId>,
    pub mode_time: f32,
    #[serde(default)]
    pub jumps: u8,
    #[serde(default)]
    pub vault: Option<VaultPath>,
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
            support: None,
            mode_time: 0.0,
            jumps: 0,
            vault: None,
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
    last_step: u64,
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
    pub events: MovementEvents,
    pub max_jumps: u8,
    pub jump_speed: f32,
    pub capsule_half_height: f32,
    pub capsule_radius: f32,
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
            events: MovementEvents::default(),
            max_jumps: 2,
            jump_speed: 5.6,
            state: MoverSyncState {
                position: start_pos,
                orientation: start_rot,
                ..Default::default()
            },
            capsule_half_height: 0.55,
            capsule_radius: 0.30,
            layered_moves: Vec::new(),
            frame: MovementFrame::default(),
            walking: WalkingMode::default(),
            falling: FallingMode::default(),
            vaulting: VaultingMode::default(),
        }
    }

    /// Physics uses the capsule center, animation and movement use the feet.
    pub fn body_offset(&self) -> DVec3 {
        DVec3::Y * f64::from(self.capsule_half_height + self.capsule_radius)
    }

    pub fn set_speeds(&mut self, walk_speed: f32, sprint_speed: f32) {
        self.walking.walk_speed = walk_speed;
        self.walking.sprint_speed = sprint_speed;
        self.falling.walk_speed = walk_speed;
        self.falling.sprint_speed = sprint_speed;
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
        plan: engine_core::time::StepPlan,
    ) -> TrajectoryPrediction {
        self.events = MovementEvents::default();
        let buttons = u8::from(input.jump_pressed) | (u8::from(input.vault_pressed) << 1);
        self.frame.pending_buttons |= buttons & !self.frame.last_buttons;
        self.frame.last_buttons = buttons;
        if let Some(delta) = input.warped_root_motion {
            let pending = self.frame.pending_root.get_or_insert_with(Default::default);
            pending.translation += delta.translation;
            pending.yaw_delta += delta.yaw_delta;
            pending.ignore_obstacles |= delta.ignore_obstacles;
        }
        let steps = plan.count;
        if steps > 0 {
            let mut cmd = *input;
            cmd.warped_root_motion = self.frame.pending_root.take().map(|mut root| {
                root.translation /= steps as f32;
                root.yaw_delta /= steps as f32;
                root
            });
            for step_id in plan.ids() {
                self.frame.last_step = step_id;
                cmd.jump_pressed = self.frame.pending_buttons & 1 != 0;
                cmd.vault_pressed = self.frame.pending_buttons & 2 != 0;
                self.frame.pending_buttons = 0;
                self.frame.previous = Some((self.state.position, self.state.orientation));
                self.frame.prediction = self.integrate(&cmd, query, engine_core::time::FIXED_DT);
            }
        }
        self.frame.prediction
    }

    /// A sleeping controller can miss ticks. Never integrate the gap on wake.
    pub fn last_step_id(&self) -> Option<u64> {
        (self.frame.last_step != 0).then_some(self.frame.last_step)
    }

    pub fn reset_frame(&mut self) {
        self.events = MovementEvents::default();
        self.frame = MovementFrame::default();
    }

    pub fn display_pose(&self, alpha: f32) -> Option<(DVec3, Quat)> {
        let (pos, rot) = self.frame.previous?;
        Some((
            pos.lerp(self.state.position, alpha as f64),
            rot.slerp(self.state.orientation, alpha),
        ))
    }

    pub fn teleport(&mut self, feet: DVec3) {
        self.reset_frame();
        self.layered_moves.clear();
        self.state = MoverSyncState {
            position: feet,
            orientation: self.state.orientation,
            ..Default::default()
        };
    }

    pub fn vault_duration(&self) -> f32 {
        self.vaulting.duration_s
    }

    /// Probe the near face, top, landing support and clearance along the full
    /// capsule path. Every actual step is swept again against the latest snapshot.
    pub fn probe_vault(&self, dir: Vec3, q: &dyn PhysicsSceneQuery) -> Option<VaultPath> {
        let fwd = Vec3::new(dir.x, 0., dir.z).try_normalize()?;
        let start = self.state.position;
        let center =
            start + DVec3::Y * f64::from(self.capsule_half_height + self.capsule_radius + 0.03);
        let reach = 1.55;
        let cast = |pos, delta| {
            q.sweep_capsule(
                pos,
                self.capsule_half_height,
                self.capsule_radius,
                delta,
                Some(self.entity),
            )
        };
        let hit = cast(center, fwd * reach)?;
        if hit.normal.dot(fwd) > -0.45 {
            return None;
        }
        let face = hit.toi * reach + self.capsule_radius;
        let peak = start + (fwd * (face + 0.08)).as_dvec3();
        let top = q.support(peak, 1.6, 0., self.entity)?;
        let height = (top.point.y - start.y) as f32;
        if !(0.25..=1.25).contains(&height) || top.hit_entity != hit.hit_entity {
            return None;
        }
        let travel = self.vaulting.forward_speed * self.vaulting.duration_s;
        let exit = start + (fwd * travel).as_dvec3();
        let floor = q.support(exit, 0.35, 0.45, self.entity)?;
        if floor.hit_entity == hit.hit_entity {
            return None;
        }
        let end = floor.point;
        let lift = self.vaulting.apex_height.max(height + 0.26);
        let mut last = center;
        for i in 1..=12 {
            let u = i as f64 / 12.;
            let p = center + (end - start) * u + DVec3::Y * (4. * u * (1. - u) * f64::from(lift));
            if cast(last, (p - last).as_vec3()).is_some() {
                return None;
            }
            last = p;
        }
        Some(VaultPath {
            start,
            end,
            lift,
            support: top.point,
        })
    }

    fn integrate(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        dt: f32,
    ) -> TrajectoryPrediction {
        let dt = dt.clamp(1e-4, 0.05);
        let was_grounded = self.state.grounded;
        if input.vault_pressed
            && was_grounded
            && self.state.active_mode == ModeId::Walking
            && let Some(q) = query
            && let Some(path) = self.probe_vault(input.move_intent, q)
        {
            self.state.vault = Some(path);
            self.state.active_mode = ModeId::Vaulting;
            self.state.grounded = false;
            self.state.mode_time = 0.;
            self.events.vault_started = true;
        } else if input.jump_pressed && self.state.active_mode != ModeId::Vaulting {
            // Walking off a ledge consumes the ground jump.
            let used = if was_grounded {
                0
            } else {
                self.state.jumps.max(1)
            };
            if used < self.max_jumps {
                self.state.jumps = used + 1;
                self.state.velocity.y = self.jump_speed;
                self.state.grounded = false;
                self.state.active_mode = ModeId::Falling;
                self.state.mode_time = 0.;
                self.events.jump = self.state.jumps;
            }
        }
        let vaulting = self.state.active_mode == ModeId::Vaulting;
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

        // 3. Resolve only inward velocity. A second sweep prevents sliding
        // through a corner. Keep a small gap above the supporting surface.
        let mut delta = proposed.linear_velocity * dt;
        if let Some(q) = query
            && (!proposed.ignore_obstacles || vaulting)
        {
            let mut origin = self.state.position
                + DVec3::Y * f64::from(self.capsule_half_height + self.capsule_radius + 0.01);
            let mut remaining = delta;
            delta = Vec3::ZERO;
            for _ in 0..3 {
                if remaining.length_squared() < 1e-10 {
                    break;
                }
                let Some(hit) = q.sweep_capsule(
                    origin,
                    self.capsule_half_height,
                    self.capsule_radius,
                    remaining,
                    Some(self.entity),
                ) else {
                    delta += remaining;
                    break;
                };
                let safe = remaining * (hit.toi - 0.001 / remaining.length()).clamp(0., 1.);
                delta += safe;
                origin += safe.as_dvec3();
                remaining -= safe;
                let inward = remaining.dot(hit.normal);
                if inward >= -1e-6 {
                    delta += remaining;
                    break;
                }
                remaining -= hit.normal * inward;
                if vaulting && hit.normal.y < 0.65 {
                    self.state.vault = None;
                    break;
                }
            }
        }
        self.state.position += delta.as_dvec3();
        self.state.velocity = delta / dt;
        self.state.grounded = false;
        self.state.support = None;
        let can_snap = proposed.linear_velocity.y <= 0.01
            && (!vaulting
                || self.state.vault.is_none()
                || self.state.mode_time + dt >= self.vaulting.duration_s);
        if let Some(q) = query {
            let down = if was_grounded { 0.22 } else { 0.04 };
            if can_snap && let Some(hit) = q.support(self.state.position, 0.20, down, self.entity) {
                self.state.position.y = hit.point.y;
                self.state.grounded = true;
                self.state.ground_normal = hit.normal;
                self.state.support = hit.hit_entity;
                if let Some(kick) = hit.hit_entity.and_then(|e| q.surface_impulse(e))
                    && kick.y > 0.
                {
                    self.state.velocity.y = 0.;
                    self.state.velocity += kick;
                    self.state.support = None;
                    self.state.grounded = false;
                    self.state.active_mode = ModeId::Falling;
                    self.state.mode_time = 0.;
                    self.state.vault = None;
                    self.state.jumps = 1;
                    self.events.jump = 1;
                }
            }
        } else if can_snap && self.state.position.y <= 0. {
            self.state.position.y = 0.;
            self.state.grounded = true;
            self.state.ground_normal = Vec3::Y;
        }
        if self.state.grounded {
            if !was_grounded {
                self.events.landed = true;
                self.events.landing_speed = (-proposed.linear_velocity.y).max(0.);
            }
            self.state.velocity.y = 0.;
            self.state.jumps = 0;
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
            if m != ModeId::Vaulting {
                self.state.vault = None;
            }
        }

        // 5. Predict future trajectory (+0.2s, +0.4s, +0.6s) in character-local space for UAF Motion Matching
        let inv_rot = self.state.orientation.inverse();
        let target_speed = if input.sprint_down {
            self.walking.sprint_speed
        } else {
            self.walking.walk_speed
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
    use engine_core::time::{EngineClock, FrameInput};
    #[test]
    fn fixed_movement_preserves_short_press_and_frame_rate_independent_travel() {
        let run = |fps: u32| {
            let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
            let mut clock = EngineClock::default();
            for i in 0..fps {
                mover.simulate_frame(
                    &MoverInputCmd {
                        move_intent: Vec3::X,
                        jump_pressed: i == 0,
                        ..Default::default()
                    },
                    None,
                    clock.advance(FrameInput::offline(fps).unwrap()).steps,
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

    #[test]
    fn edge_survives_a_zero_step_and_is_consumed_once_across_six_steps() {
        let mut clock = EngineClock::default();
        let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
        let press = MoverInputCmd {
            jump_pressed: true,
            ..Default::default()
        };
        mover.simulate_frame(
            &press,
            None,
            clock.advance(FrameInput::offline(120).unwrap()).steps,
        );
        assert_eq!(mover.state.jumps, 0);
        let plan = clock.advance(FrameInput::offline(10).unwrap()).steps;
        assert_eq!(plan.count, 6);
        mover.simulate_frame(&MoverInputCmd::default(), None, plan);
        assert_eq!((mover.events.jump, mover.state.jumps), (1, 1));
        assert!(mover.display_pose(plan.alpha).unwrap().0.y < mover.state.position.y);
        mover.reset_frame();
        assert!(mover.display_pose(plan.alpha).is_none());
    }
    #[test]
    fn a_hold_cannot_consume_the_second_jump_and_landing_rearms_both() {
        let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
        let mut clock = EngineClock::default();
        let mut step = |down| {
            mover.simulate_frame(
                &MoverInputCmd {
                    jump_pressed: down,
                    ..Default::default()
                },
                None,
                clock.advance(FrameInput::BENCHMARK).steps,
            );
            (mover.events, mover.state.jumps)
        };
        assert_eq!(step(true).0.jump, 1);
        for _ in 0..12 {
            assert_eq!(step(true).1, 1);
        }
        step(false);
        assert_eq!(step(true).0.jump, 2);
        step(false);
        assert_eq!(step(true).0.jump, 0);
        assert!((0..90).any(|_| step(false).0.landed));
        assert_eq!(step(true).0.jump, 1);
    }
}
