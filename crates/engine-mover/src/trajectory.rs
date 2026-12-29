//! UE6-modeled `2.0 s` rollbackable `TrajectoryHistory` ring buffer, mode-simulated future
//! `TrajectoryPrediction` (with optional wall deflection), and `TrajectoryAnalysis`
//! (`is_stopping`, `is_pivoting`, `projected_stop_offset`).

use crate::modes::MoveContext;
use crate::mover::{MoverComponent, MoverInputCmd};
use engine_core::motion::{TrajectoryAnalysis, TrajectoryPoint, TrajectoryPrediction};
use engine_core::time::FIXED_DT;
use engine_physics::PhysicsSceneQuery;
use glam::{DVec3, Quat, Vec3};

/// 2.0 seconds of 60 Hz fixed-step history (`120 × 1/60 s = 2.0 s`).
pub const TRAJECTORY_HISTORY_CAPACITY: usize = 120;
const PAST_SAMPLE_OFFSETS_S: [f32; 3] = [-0.6, -0.4, -0.2];
const FUTURE_SAMPLE_STEPS: [usize; 3] = [12, 24, 36]; // +0.2 s, +0.4 s, +0.6 s at 60 Hz

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrajectorySample {
    pub position: DVec3,
    pub orientation: Quat,
    pub velocity: Vec3,
    pub sim_time_s: f32,
}

/// Rollback-safe fixed-horizon (`2.0 s` / 120 samples) ring buffer of recent character poses
/// and velocities, owned directly inside `MoverComponent` so `MoverCheckpoint` restores it atomically.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrajectoryHistory {
    samples: Vec<TrajectorySample>,
    head: usize,
    sim_time_s: f32,
}

impl TrajectoryHistory {
    #[inline]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.head = 0;
        self.sim_time_s = 0.0;
    }

    /// Append a fixed-step sample (`dt = FIXED_DT`). Once full (`120` samples = `2.0 s`),
    /// overwrites the oldest slot in O(1) with zero heap allocations.
    pub fn push(&mut self, position: DVec3, orientation: Quat, velocity: Vec3, dt: f32) {
        self.sim_time_s += dt;
        let sample = TrajectorySample {
            position,
            orientation: orientation.normalize(),
            velocity,
            sim_time_s: self.sim_time_s,
        };
        if self.samples.len() < TRAJECTORY_HISTORY_CAPACITY {
            self.samples.push(sample);
            self.head = self.samples.len() % TRAJECTORY_HISTORY_CAPACITY;
        } else {
            self.samples[self.head] = sample;
            self.head = (self.head + 1) % TRAJECTORY_HISTORY_CAPACITY;
        }
    }

    #[inline]
    fn ordered_get(&self, age_index_from_newest: usize) -> Option<TrajectorySample> {
        let len = self.samples.len();
        if len == 0 || age_index_from_newest >= len {
            return None;
        }
        let newest = (self.head + len - 1) % len;
        let idx = (newest + len - age_index_from_newest) % len;
        Some(self.samples[idx])
    }

    /// Interpolated historical sample at `seconds_ago >= 0.0` (`0.0` = most recent fixed step).
    pub fn sample_ago(&self, seconds_ago: f32) -> Option<TrajectorySample> {
        let len = self.samples.len();
        if len == 0 {
            return None;
        }
        let clamped_s = seconds_ago.max(0.0);
        let target_time = self.sim_time_s - clamped_s;
        let newest = self.ordered_get(0)?;
        if clamped_s <= 1e-5 || len == 1 {
            return Some(newest);
        }
        // Walk backwards until bracketing `target_time` (fast linear scan <= 120 samples).
        let mut prev = newest;
        for age in 1..len {
            let older = self.ordered_get(age)?;
            if older.sim_time_s <= target_time {
                let span = (prev.sim_time_s - older.sim_time_s).max(1e-6);
                let t = ((target_time - older.sim_time_s) / span).clamp(0.0, 1.0);
                return Some(TrajectorySample {
                    position: older.position.lerp(prev.position, f64::from(t)),
                    orientation: older.orientation.slerp(prev.orientation, t),
                    velocity: older.velocity.lerp(prev.velocity, t),
                    sim_time_s: target_time,
                });
            }
            prev = older;
        }
        Some(prev)
    }

    /// Sample `[-0.6 s, -0.4 s, -0.2 s]` past points expressed in current character-local space.
    pub fn past_local_points(&self, cur_pos: DVec3, cur_rot: Quat) -> [TrajectoryPoint; 3] {
        let inv_rot = cur_rot.inverse();
        PAST_SAMPLE_OFFSETS_S.map(|t_neg| {
            let (local_offset, facing_dir) = if let Some(s) = self.sample_ago(-t_neg) {
                let off = (s.position - cur_pos).as_vec3();
                let facing_w = s.orientation * Vec3::Z;
                (inv_rot * off, (inv_rot * facing_w).normalize_or_zero())
            } else {
                (Vec3::ZERO, Vec3::Z)
            };
            TrajectoryPoint {
                time_offset_s: t_neg,
                local_offset,
                facing_dir,
            }
        })
    }
}

fn classify_trajectory_analysis(
    cur_h: Vec3,
    desired_vel: Vec3,
    stop_hit: Option<(f32, Vec3)>,
    end_offset: Vec3,
    wall_deflected: bool,
) -> TrajectoryAnalysis {
    let cur_speed = cur_h.length();
    let desired_speed = desired_vel.length();
    let is_stopping = cur_speed > 0.5 && desired_speed < 0.15;
    let (time_to_stop_s, projected_stop_offset) = if is_stopping {
        stop_hit.unwrap_or((0.6, end_offset))
    } else {
        (0.0, Vec3::ZERO)
    };
    let (is_pivoting, pivot_angle_rad) = if cur_speed > 0.5 && desired_speed > 0.5 {
        let v0 = cur_h / cur_speed;
        let v1 = desired_vel / desired_speed;
        let dot = v0.dot(v1).clamp(-1.0, 1.0);
        let cross_y = v0.z * v1.x - v0.x * v1.z;
        let angle = cross_y.atan2(dot);
        // UE6 Motion Matching pivot threshold: > 110 deg turn while moving.
        (angle.abs() > 110.0_f32.to_radians(), angle)
    } else {
        (false, 0.0)
    };

    TrajectoryAnalysis {
        is_stopping,
        is_pivoting,
        pivot_angle_rad,
        time_to_stop_s,
        projected_stop_offset,
        wall_deflected,
    }
}

impl MoverComponent {
    /// Coarse horizontal wall-deflection look-ahead (UE6 `MoverTrajectoryPredictor`).
    fn deflect_predicted_velocity(
        &self,
        q: &dyn PhysicsSceneQuery,
        sim_pos: DVec3,
        probe_y: f64,
        velocity: &mut Vec3,
    ) -> bool {
        let horiz_delta = velocity.with_y(0.) * FIXED_DT;
        if horiz_delta.length_squared() <= 1e-6 {
            return false;
        }
        let probe_origin = sim_pos + DVec3::Y * probe_y;
        if let Some(hit) = q.sweep_sphere(
            probe_origin,
            self.capsule_radius * 0.85,
            horiz_delta * 4.0,
            Some(self.entity),
        ) && hit.normal.y < crate::mover::WALKABLE_FLOOR_NORMAL_Y
        {
            let wn = hit.normal.with_y(0.).normalize_or_zero();
            let inward = velocity.dot(wn);
            if inward < 0.0 {
                *velocity -= wn * inward;
                return true;
            }
        }
        false
    }

    /// Mode-simulated future trajectory rollout (`36 × FIXED_DT = 0.6 s`) using the active
    /// `MovementMode::generate_move`, optional wall-deflection look-ahead, past `TrajectoryHistory`
    /// points, and `TrajectoryAnalysis` (`is_stopping`, `is_pivoting`, `projected_stop_offset`).
    pub(crate) fn predict_with_query(
        &self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
    ) -> TrajectoryPrediction {
        let inv_rot = self.state.orientation.inverse();
        let mode = self.active_mode_ref();
        let speed_scale = self.blackboard.speed_scale;
        let base_target_speed = if input.sprint_down {
            self.walking.sprint_speed
        } else {
            self.walking.walk_speed
        } * speed_scale;
        let desired_vel = input.move_intent.with_y(0.).clamp_length_max(1.0) * base_target_speed;
        let desired_speed = desired_vel.length();
        let desired_facing = (desired_vel.length_squared() > 0.01).then(|| desired_vel.normalize());

        let mut sim_state = self.state;
        let mut sim_pos = self.state.position;
        let mut sim_rot = self.state.orientation;
        let move_ctx = MoveContext {
            dt: FIXED_DT,
            gravity: self.falling.gravity,
            speed_scale,
        };
        let probe_y = f64::from(self.current_half_height() + self.capsule_radius + 0.05);
        let look_h = input.look_dir.with_y(0.);
        let has_look = look_h.length_squared() > 0.01;
        let cur_h = self.state.velocity.with_y(0.);
        let cur_speed = cur_h.length();
        let is_stopping = cur_speed > 0.5 && desired_speed < 0.15;

        let mut pts = [TrajectoryPoint::default(); 3];
        let mut wall_deflected = false;
        let mut stop_hit: Option<(f32, Vec3)> = None;
        let mut next_sample_slot = 0usize;

        for step in 1..=36usize {
            let mut proposed = mode.generate_move(input, &sim_state, move_ctx);

            if self.predict_wall_deflection
                && let Some(q) = query
                && step.is_multiple_of(4)
                && self.deflect_predicted_velocity(
                    q,
                    sim_pos,
                    probe_y,
                    &mut proposed.linear_velocity,
                )
            {
                wall_deflected = true;
            }

            sim_pos += (proposed.linear_velocity * FIXED_DT).as_dvec3();
            sim_state.position = sim_pos;
            sim_state.velocity = proposed.linear_velocity;
            sim_state.mode_time += FIXED_DT;

            let dir = if has_look {
                look_h
            } else if sim_state.velocity.with_y(0.).length_squared() > 0.04 {
                sim_state.velocity.with_y(0.)
            } else {
                sim_rot * Vec3::Z
            };
            if dir.length_squared() > 1e-4 {
                let target_q = Quat::from_rotation_y(dir.x.atan2(dir.z));
                sim_rot = sim_rot.slerp(target_q, (FIXED_DT * 10.0).min(1.0));
                sim_state.orientation = sim_rot;
            }

            if is_stopping && stop_hit.is_none() && sim_state.velocity.with_y(0.).length() <= 0.15 {
                stop_hit = Some((
                    step as f32 * FIXED_DT,
                    inv_rot * (sim_pos - self.state.position).as_vec3(),
                ));
            }

            if next_sample_slot < FUTURE_SAMPLE_STEPS.len()
                && step == FUTURE_SAMPLE_STEPS[next_sample_slot]
            {
                let world_off = (sim_pos - self.state.position).as_vec3();
                let facing_w = desired_facing.unwrap_or_else(|| sim_rot * Vec3::Z);
                pts[next_sample_slot] = TrajectoryPoint {
                    time_offset_s: step as f32 * FIXED_DT,
                    local_offset: inv_rot * world_off,
                    facing_dir: (inv_rot * facing_w).normalize_or_zero(),
                };
                next_sample_slot += 1;
            }
        }

        let analysis = classify_trajectory_analysis(
            cur_h,
            desired_vel,
            stop_hit,
            pts[2].local_offset,
            wall_deflected,
        );

        TrajectoryPrediction {
            points: pts,
            past_points: self
                .trajectory_history
                .past_local_points(self.state.position, self.state.orientation),
            desired_speed,
            analysis,
        }
    }
}
