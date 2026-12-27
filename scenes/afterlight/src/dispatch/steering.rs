//! Social-force pedestrian steering, signalized crosswalks, and anti-stuck behavior.

use super::route::{INNER_LANE_M, OUTER_LANE_M, PedMode, UrbanPedestrian};
use crate::traffic::{
    CROSSWALK_OFFSET_M, Dir, PedSignal, junction_xz, pedestrian_can_start_crossing,
    pedestrian_signal,
};
use engine_core::EntityId;
use engine_mover::MoverInputCmd;
use engine_sim::{AgentBehavior, AgentMotion, AgentUpdate};
use glam::{DVec3, Vec2, Vec3};

impl UrbanPedestrian {
    #[allow(clippy::too_many_arguments)]
    fn step_sidewalk(
        &mut self,
        self_id: EntityId,
        pos: DVec3,
        now: f64,
        from: (i32, i32),
        to: (i32, i32),
        dir: Dir,
        side: i8,
        lane: f64,
        browse_at: Option<f64>,
    ) -> AgentMotion {
        if self.stuck_s > 2.4 {
            self.stuck_s = 0.0;
            self.last_progress_pos = pos;
            let alt_lane = if (lane - OUTER_LANE_M).abs() < 0.4 {
                INNER_LANE_M
            } else {
                OUTER_LANE_M
            };
            self.mode = PedMode::Sidewalk {
                from,
                to,
                dir,
                side,
                lane: alt_lane,
                browse_at: None,
            };
        }
        let goal = Self::sidewalk_point(to, dir, -CROSSWALK_OFFSET_M, side, lane);
        let start = Self::sidewalk_point(from, dir, CROSSWALK_OFFSET_M, side, lane);
        let leg_len = (goal - start).length().max(1.0);
        let (fx, fz) = dir.vec_xz();
        let progress = ((pos.x - start.x) * fx + (pos.z - start.z) * fz) / leg_len;

        if let Some(bp) = browse_at
            && progress >= bp
            && progress < bp + 0.12
        {
            let (rx, rz) = dir.right_xz();
            let look_dir = Vec3::new(
                (rx * f64::from(side)) as f32,
                0.0,
                (rz * f64::from(side)) as f32,
            )
            .normalize_or_zero();
            let dwell = 2.0 + self.rand_unit() * 2.8;
            self.mode = PedMode::Browsing {
                resume_from: from,
                resume_to: to,
                dir,
                side,
                lane,
                look_dir,
                until_s: now + dwell,
            };
            return AgentMotion {
                input: MoverInputCmd {
                    move_intent: Vec3::ZERO,
                    look_dir,
                    ..Default::default()
                },
                speeds: Some((self.walk_speed, self.hurry_speed)),
                clip: Some(("idle", 1.0)),
                ..Default::default()
            };
        }

        let remain_xz = Vec2::new((goal.x - pos.x) as f32, (goal.z - pos.z) as f32);
        if remain_xz.length() < 1.15 || progress >= 0.995 {
            self.advance_at_junction(to, dir, side, lane);
            return AgentMotion {
                input: MoverInputCmd {
                    move_intent: Vec3::ZERO,
                    look_dir: Vec3::new(fx as f32, 0.0, fz as f32),
                    ..Default::default()
                },
                speeds: Some((self.walk_speed, self.hurry_speed)),
                clip: Some(("idle", 1.0)),
                ..Default::default()
            };
        }

        let base_dir = remain_xz.normalize_or_zero();
        let (avoid, urgency) = self
            .board
            .crowd_and_vehicle_avoidance(self_id, pos, base_dir);
        let (jx, jz) = junction_xz(from.0, from.1);
        let (rx, rz) = dir.right_xz();
        let cur_lat = ((pos.x - jx) * rx + (pos.z - jz) * rz) * f64::from(side);
        let mut corridor_push = Vec2::ZERO;
        if cur_lat < 6.05 {
            let k = (6.05 - cur_lat) as f32 * 1.4;
            corridor_push = Vec2::new(
                (rx * f64::from(side)) as f32 * k,
                (rz * f64::from(side)) as f32 * k,
            );
        } else if cur_lat > 8.55 {
            let k = (cur_lat - 8.55) as f32 * 1.4;
            corridor_push = Vec2::new(
                -(rx * f64::from(side)) as f32 * k,
                -(rz * f64::from(side)) as f32 * k,
            );
        }
        let mut steered = (base_dir + avoid * 0.55 + corridor_push).normalize_or_zero();
        if self.stuck_s > 1.1 {
            let sign = if (self.rng_state & 1) == 0 { 1.0 } else { -1.0 };
            let sidestep = Vec2::new(-base_dir.y * sign, base_dir.x * sign);
            steered = (base_dir * 0.65 + sidestep * 0.75).normalize_or_zero();
        }
        let intent = Vec3::new(steered.x, 0.0, steered.y);
        let speed = if self.is_jogger || urgency > 0.3 {
            self.hurry_speed
        } else {
            self.walk_speed
        };
        AgentMotion {
            input: MoverInputCmd {
                move_intent: intent,
                look_dir: intent,
                sprint_down: self.is_jogger || urgency > 0.3,
                ..Default::default()
            },
            speeds: Some((self.walk_speed, speed.max(self.walk_speed))),
            clip: Some(("walk", 1.0)),
            ..Default::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_crossing(
        &mut self,
        self_id: EntityId,
        pos: DVec3,
        now: f64,
        frame_id: u64,
        at: (i32, i32),
        crosswalk_side: Dir,
        cross_dir: Dir,
        target_pos: DVec3,
        next_dir: Dir,
        next_side: i8,
        lane: f64,
    ) -> AgentMotion {
        let (jx, jz) = junction_xz(at.0, at.1);
        let (cdx, cdz) = cross_dir.vec_xz();
        let dist_from_road_center = ((pos.x - jx) * cdx + (pos.z - jz) * cdz).abs();
        if dist_from_road_center < 5.55 {
            self.board
                .mark_crosswalk_occupied(frame_id, at.0, at.1, crosswalk_side);
        }
        let remain = Vec2::new((target_pos.x - pos.x) as f32, (target_pos.z - pos.z) as f32);
        if remain.length() < 0.95 || self.stuck_s > 2.6 {
            self.stuck_s = 0.0;
            self.last_progress_pos = pos;
            self.begin_next_sidewalk(at, next_dir, next_side, lane);
            let (nx, nz) = next_dir.vec_xz();
            let look = Vec3::new(nx as f32, 0.0, nz as f32);
            return AgentMotion {
                input: MoverInputCmd {
                    move_intent: look,
                    look_dir: look,
                    ..Default::default()
                },
                speeds: Some((self.walk_speed, self.hurry_speed)),
                clip: Some(("walk", 1.0)),
                ..Default::default()
            };
        }
        let base_dir = remain.normalize_or_zero();
        let (mut avoid, urgency) = self
            .board
            .crowd_and_vehicle_avoidance(self_id, pos, base_dir);
        let back = avoid.dot(base_dir);
        if back < 0.0 {
            avoid -= base_dir * back;
        }
        let cross_ns_road = !cross_dir.is_ns();
        let sig = pedestrian_signal(at.0, at.1, cross_ns_road, now);
        let hurry = sig != PedSignal::Walk
            || urgency > 0.15
            || self.is_jogger
            || self.stuck_s > 0.8;
        let steered = (base_dir + avoid * 0.35).normalize_or_zero();
        let intent = Vec3::new(steered.x, 0.0, steered.y);
        let active_speed = if hurry {
            self.hurry_speed
        } else {
            self.walk_speed * 1.22
        };
        AgentMotion {
            input: MoverInputCmd {
                move_intent: intent,
                look_dir: intent,
                sprint_down: hurry,
                ..Default::default()
            },
            speeds: Some((active_speed, self.hurry_speed.max(active_speed))),
            clip: Some(("walk", 1.0)),
            ..Default::default()
        }
    }
}

impl AgentBehavior for UrbanPedestrian {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let pos = agent.mover.state.position;
        let now = agent.time.game_end_s;
        let dt = (agent.time.input.game_s() as f32).clamp(0.0, 0.1);
        let frame_id = agent.time.frame_id;
        let self_id = agent.mover.entity;

        let intending_move = matches!(
            self.mode,
            PedMode::Sidewalk { .. } | PedMode::Crossing { .. }
        ) || matches!(self.mode, PedMode::Promenade { wait_until_s, .. } if now >= wait_until_s);
        if intending_move {
            let moved_xz =
                (pos.x - self.last_progress_pos.x).hypot(pos.z - self.last_progress_pos.z);
            if moved_xz > 0.24 {
                self.last_progress_pos = pos;
                self.stuck_s = 0.0;
            } else {
                self.stuck_s += dt;
            }
        } else {
            self.last_progress_pos = pos;
            self.stuck_s = 0.0;
        }

        match self.mode {
            PedMode::Sidewalk {
                from,
                to,
                dir,
                side,
                lane,
                browse_at,
            } => self.step_sidewalk(self_id, pos, now, from, to, dir, side, lane, browse_at),

            PedMode::Browsing {
                resume_from,
                resume_to,
                dir,
                side,
                lane,
                look_dir,
                until_s,
            } => {
                if now >= until_s {
                    self.mode = PedMode::Sidewalk {
                        from: resume_from,
                        to: resume_to,
                        dir,
                        side,
                        lane,
                        browse_at: None,
                    };
                }
                AgentMotion {
                    input: MoverInputCmd {
                        move_intent: Vec3::ZERO,
                        look_dir,
                        ..Default::default()
                    },
                    speeds: Some((self.walk_speed, self.hurry_speed)),
                    clip: Some(("idle", 1.0)),
                    ..Default::default()
                }
            }

            PedMode::WaitingCrosswalk {
                at,
                crosswalk_side,
                cross_dir,
                target_pos,
                next_dir,
                next_side,
                lane,
            } => {
                let cross_ns_road = !cross_dir.is_ns();
                let (cx, cz) = cross_dir.vec_xz();
                let look = Vec3::new(cx as f32, 0.0, cz as f32);
                if pedestrian_can_start_crossing(at.0, at.1, cross_ns_road, now) {
                    self.mode = PedMode::Crossing {
                        at,
                        crosswalk_side,
                        cross_dir,
                        target_pos,
                        next_dir,
                        next_side,
                        lane,
                    };
                    return AgentMotion {
                        input: MoverInputCmd {
                            move_intent: look,
                            look_dir: look,
                            ..Default::default()
                        },
                        speeds: Some((self.walk_speed * 1.18, self.hurry_speed)),
                        clip: Some(("walk", 1.0)),
                        ..Default::default()
                    };
                }
                AgentMotion {
                    input: MoverInputCmd {
                        move_intent: Vec3::ZERO,
                        look_dir: look,
                        ..Default::default()
                    },
                    speeds: Some((self.walk_speed, self.hurry_speed)),
                    clip: Some(("idle", 1.0)),
                    ..Default::default()
                }
            }

            PedMode::Crossing {
                at,
                crosswalk_side,
                cross_dir,
                target_pos,
                next_dir,
                next_side,
                lane,
            } => self.step_crossing(
                self_id,
                pos,
                now,
                frame_id,
                at,
                crosswalk_side,
                cross_dir,
                target_pos,
                next_dir,
                next_side,
                lane,
            ),

            PedMode::Promenade {
                mut from,
                mut to,
                mut wait_until_s,
            } => {
                let delta_leg = (to - from).normalize_or_zero();
                if (to - pos).dot(delta_leg) < 0.35 {
                    std::mem::swap(&mut from, &mut to);
                    wait_until_s = now + 1.4 + self.rand_unit() * 2.2;
                    self.mode = PedMode::Promenade {
                        from,
                        to,
                        wait_until_s,
                    };
                }
                let remain = Vec2::new((to.x - pos.x) as f32, (to.z - pos.z) as f32);
                let base_dir = remain.normalize_or_zero();
                let walking = now >= wait_until_s;
                let (steered, hurry) = if walking {
                    let (avoid, urgency) = self
                        .board
                        .crowd_and_vehicle_avoidance(self_id, pos, base_dir);
                    (
                        (base_dir + avoid * 0.40).normalize_or_zero(),
                        urgency > 0.25,
                    )
                } else {
                    (base_dir, false)
                };
                let look = Vec3::new(steered.x, 0.0, steered.y);
                let stride = agent.mover.state.velocity.length_squared() > 0.01 || walking;
                let speed = if self.is_jogger || hurry {
                    self.hurry_speed
                } else {
                    self.walk_speed
                };
                AgentMotion {
                    input: MoverInputCmd {
                        move_intent: if walking { look } else { Vec3::ZERO },
                        look_dir: look,
                        sprint_down: self.is_jogger || hurry,
                        ..Default::default()
                    },
                    speeds: Some((self.walk_speed, speed.max(self.walk_speed))),
                    clip: Some((if stride { "walk" } else { "idle" }, 1.0)),
                    ..Default::default()
                }
            }
        }
    }
}
