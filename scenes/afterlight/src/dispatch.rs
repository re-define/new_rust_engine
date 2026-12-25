//! Large-scale urban pedestrian crowd simulation on Port Meridian's sidewalks, plazas,
//! storefronts, and signal-controlled crosswalks.
//!
//! - Uses real `MoverComponent` + `PhysicsSceneQuery` grounding (continuous city asphalt at
//!   `y = 0.0` + 64 raised `y = 0.161` city-block sidewalk slabs so pedestrians smoothly step
//!   off curbs onto zebra crosswalks and back up onto opposite sidewalks).
//! - Runs `UrbanPedestrian` controllers in parallel across `WorkerPool` threads, reading
//!   crowds & moving vehicles from `TrafficBoard` (rebuilt each frame in `AfterlightCrowdGrid`)
//!   for Helbing social-force personal-space separation, traffic-signal waiting, flashing-yellow
//!   hurrying/jogging, vehicle avoidance, storefront browsing pauses, and multi-block chunk
//!   migrations.
//! - Preserves exact index-0 `review.json` choreography support when present.
mod review;
use super::{
    Inventory, library,
    traffic::{
        BLOCK_PITCH_M, CROSSWALK_OFFSET_M, Dir, GRID_HALF, PedProbe, PedSignal, TrafficBoard,
        Z_ORIGIN_M, junction_xz, pedestrian_can_start_crossing, pedestrian_signal,
    },
    yup,
};
use anyhow::{Context, Result, ensure};
use engine_assets::{ColliderShape, MaterialAsset};
use engine_core::{AssetHandle, AssetId, EntityTags as T};
use engine_mover::{MoverComponent, MoverInputCmd};
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_runtime::{
    AgentPart, NpcAgent,
    runtime::{AgentBehavior, AgentMotion, AgentUpdate},
    scene::SceneBuilder,
};
use engine_uaf::{MotionBank, TraitStack, UafInstance};
use engine_world::{DrawDistance, EntitySpawnDesc, SkinComponent};
use glam::{DVec3, Quat, Vec2, Vec3};
use serde::Deserialize;
use std::{path::Path, sync::Arc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Route {
    a: [f32; 3],
    b: [f32; 3],
}

/// Sidewalk elevation matching `streets.py` raised block paving (`0.066 + 0.19/2 = 0.161 m`).
const SIDEWALK_Y: f64 = 0.161;
/// Outer sidewalk lane offset from street centerline (between `GuidePost` 5.62 m and trees 7.22 m).
const OUTER_LANE_M: f64 = 6.50;
/// Inner storefront lane offset from street centerline (between trees 7.22 m and podiums 9.1 m).
const INNER_LANE_M: f64 = 8.12;
/// Curbs sit at `±5.32 m`; pedestrians stop at `±6.25 m` while waiting for WALK signal.
const CURB_WAIT_M: f64 = 6.25;

/// Eight distinct linear jacket/shell albedos applied cleanly to `Pico`'s `paintable` `"Postal"` surface.
const PED_OUTFIT_ALBEDOS: [[f32; 4]; 8] = [
    [0.86, 0.39, 0.02, 1.0], // Original Amber Courier
    [0.10, 0.56, 0.82, 1.0], // Harbor Cyan Jacket
    [0.74, 0.10, 0.18, 1.0], // Crimson Streetwear
    [0.74, 0.78, 0.84, 1.0], // Pearl Commuter Coat
    [0.08, 0.62, 0.40, 1.0], // Mint Tech Shell
    [0.34, 0.18, 0.78, 1.0], // Indigo Neon Coat
    [0.82, 0.52, 0.12, 1.0], // Saffron Parka
    [0.24, 0.34, 0.48, 1.0], // Slate Transit Uniform
];

/// Current multi-block navigation & social state for an `UrbanPedestrian`.
#[derive(Clone, Copy, Debug)]
enum PedMode {
    /// Walking along a block sidewalk from junction `from` toward junction `to`.
    Sidewalk {
        from: (i32, i32),
        to: (i32, i32),
        dir: Dir,
        /// `+1` = right-hand sidewalk relative to `dir`, `-1` = left-hand sidewalk.
        side: i8,
        /// Lateral offset from street centerline (`OUTER_LANE_M` or `INNER_LANE_M`).
        lane: f64,
        /// Optional mid-block storefront browse pause position (`0..1` along leg, or `None`).
        browse_at: Option<f64>,
    },
    /// Paused in front of a neon storefront / market stall / plaza window (`Idle` pose).
    Browsing {
        resume_from: (i32, i32),
        resume_to: (i32, i32),
        dir: Dir,
        side: i8,
        lane: f64,
        look_dir: Vec3,
        until_s: f64,
    },
    /// Waiting on the curb at junction `at` for the crosswalk signal to allow crossing.
    WaitingCrosswalk {
        at: (i32, i32),
        /// Crosswalk side relative to junction center (`North/East/South/West` zebra strip).
        crosswalk_side: Dir,
        /// Direction pedestrian will walk across the zebra stripes.
        cross_dir: Dir,
        /// Starting side sign before crossing (`-1` or `+1`), crossing to `-from_side`.
        target_pos: DVec3,
        /// Next sidewalk direction after finishing the crossing.
        next_dir: Dir,
        next_side: i8,
        lane: f64,
    },
    /// Actively crossing the zebra stripes (marks `TrafficBoard` so vehicles yield!).
    Crossing {
        at: (i32, i32),
        crosswalk_side: Dir,
        cross_dir: Dir,
        target_pos: DVec3,
        next_dir: Dir,
        next_side: i8,
        lane: f64,
    },
    /// Patrols an authored storefront/plaza corridor with social-force crowd avoidance & pauses.
    Promenade {
        from: DVec3,
        to: DVec3,
        wait_until_s: f64,
    },
}

struct UrbanPedestrian {
    board: Arc<TrafficBoard>,
    mode: PedMode,
    walk_speed: f32,
    hurry_speed: f32,
    is_jogger: bool,
    rng_state: u64,
    /// Virtual progress updated during MassLOD `background()` ticks when > 112 m away.
    bg_phase: f32,
    /// Anti-stuck monitor: tracks horizontal displacement while intending to move so a
    /// pedestrian pinched in a crowd corner smoothly sidesteps or reroutes instead of freezing.
    last_progress_pos: DVec3,
    stuck_s: f32,
}

impl UrbanPedestrian {
    #[inline]
    fn next_rand(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    #[inline]
    fn rand_unit(&mut self) -> f64 {
        ((self.next_rand() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    /// World position on the sidewalk corner near junction `j`, offset along `approach_dir` by
    /// `along_offset` (negative = before junction, positive = after junction) and laterally by
    /// `side * lane`.
    #[inline]
    fn sidewalk_point(j: (i32, i32), dir: Dir, along_from_j: f64, side: i8, lane: f64) -> DVec3 {
        let (jx, jz) = junction_xz(j.0, j.1);
        let (fx, fz) = dir.vec_xz();
        let (rx, rz) = dir.right_xz();
        let s = f64::from(side) * lane;
        DVec3::new(
            jx + fx * along_from_j + rx * s,
            SIDEWALK_Y,
            jz + fz * along_from_j + rz * s,
        )
    }

    /// Pick the next sidewalk/crosswalk transition upon reaching junction `at`.
    fn advance_at_junction(&mut self, at: (i32, i32), dir: Dir, side: i8, lane: f64) {
        let (dx, dz) = dir.step_grid();
        let ahead = (at.0 + dx, at.1 + dz);
        let can_go_straight = ahead.0.abs() <= GRID_HALF && ahead.1.abs() <= GRID_HALF;

        // Determine the perpendicular turn that stays on the SAME block corner (no crossing)
        // vs crossing the road via a zebra crosswalk!
        let corner_turn_dir = if side > 0 {
            dir.turn_right()
        } else {
            dir.turn_left()
        };
        let (tdx, tdz) = corner_turn_dir.step_grid();
        let turn_target = (at.0 + tdx, at.1 + tdz);
        let can_turn_corner = turn_target.0.abs() <= GRID_HALF && turn_target.1.abs() <= GRID_HALF;

        let roll = self.rand_unit();
        if roll < 0.42 && can_go_straight {
            // Cross the perpendicular street at this junction to continue straight!
            let crosswalk_side = if side > 0 {
                dir.turn_right()
            } else {
                dir.turn_left()
            };
            let target_pos = Self::sidewalk_point(at, dir, CROSSWALK_OFFSET_M + 0.6, side, lane);
            self.mode = PedMode::WaitingCrosswalk {
                at,
                crosswalk_side,
                cross_dir: dir,
                target_pos,
                next_dir: dir,
                next_side: side,
                lane,
            };
            return;
        }
        if roll < 0.72 {
            // Cross the current street right in front of the junction to the opposite sidewalk!
            let cross_dir = if side > 0 {
                dir.turn_left()
            } else {
                dir.turn_right()
            };
            let crosswalk_side = dir.opposite();
            let new_side = -side;
            let (next_dir, next_side) = if can_go_straight && self.rand_unit() < 0.45 {
                // After crossing to opposite curb, turn down the cross street away from us.
                let turn = cross_dir;
                let (nx, nz) = (at.0 + turn.step_grid().0, at.1 + turn.step_grid().1);
                if nx.abs() <= GRID_HALF && nz.abs() <= GRID_HALF {
                    (turn, if side > 0 { -1 } else { 1 })
                } else {
                    (dir.opposite(), side)
                }
            } else {
                (dir.opposite(), side)
            };
            let target_pos =
                Self::sidewalk_point(at, dir, -CROSSWALK_OFFSET_M, new_side, CURB_WAIT_M + 0.35);
            self.mode = PedMode::WaitingCrosswalk {
                at,
                crosswalk_side,
                cross_dir,
                target_pos,
                next_dir,
                next_side,
                lane,
            };
            return;
        }
        if can_turn_corner {
            // Turn smoothly around the same block corner without leaving the sidewalk!
            let browse_at = (self.rand_unit() < 0.30).then(|| 0.28 + self.rand_unit() * 0.44);
            self.mode = PedMode::Sidewalk {
                from: at,
                to: turn_target,
                dir: corner_turn_dir,
                side,
                lane,
                browse_at,
            };
            return;
        }
        // Boundary fallback: reverse cleanly along the same sidewalk.
        let (bx, bz) = dir.opposite().step_grid();
        let back = (at.0 + bx, at.1 + bz);
        self.mode = PedMode::Sidewalk {
            from: at,
            to: back,
            dir: dir.opposite(),
            side: -side,
            lane,
            browse_at: None,
        };
    }

    fn begin_next_sidewalk(&mut self, at: (i32, i32), next_dir: Dir, next_side: i8, lane: f64) {
        let (dx, dz) = next_dir.step_grid();
        let mut dir = next_dir;
        let mut side = next_side;
        let mut to = (at.0 + dx, at.1 + dz);
        if to.0.abs() > GRID_HALF || to.1.abs() > GRID_HALF {
            dir = dir.opposite();
            side = -side;
            let (rx, rz) = dir.step_grid();
            to = (at.0 + rx, at.1 + rz);
        }
        let browse_at = (self.rand_unit() < 0.32).then(|| 0.25 + self.rand_unit() * 0.50);
        self.mode = PedMode::Sidewalk {
            from: at,
            to,
            dir,
            side,
            lane,
            browse_at,
        };
    }
}

impl AgentBehavior for UrbanPedestrian {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn background(&mut self, _position: DVec3, _elapsed_s: f32, dt: f32) {
        // Keep virtual decision state evolving on staggered 250-bucket MassLOD background ticks.
        self.bg_phase = (self.bg_phase + dt * self.walk_speed * 0.05).fract();
    }

    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let pos = agent.mover.state.position;
        let now = agent.time.game_end_s;
        let dt = (agent.time.input.game_s() as f32).clamp(0.0, 0.1);
        let frame_id = agent.time.frame_id;
        let self_id = agent.mover.entity;

        // Track horizontal progress during active walking modes to escape rare crowd pinches.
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
            } => {
                // If genuinely pinched for > 2.4 s, switch lanes or advance cleanly at junction.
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

                // Optional storefront browsing pause mid-block!
                if let Some(bp) = browse_at
                    && progress >= bp
                    && progress < bp + 0.12
                {
                    let (rx, rz) = dir.right_xz();
                    // Face outward toward the neon storefront facades (`+side * right`).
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
                // Keep social-force avoidance bounded inside the clear sidewalk corridor (`[6.1, 8.6] m`).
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
                    // Sidestep gently to slip past any dense crowd cluster or corner post.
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
                // Crossing an N/S road means walking East/West (`!cross_dir.is_ns()`).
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
            } => {
                // Report live crosswalk occupancy ONLY while physically on the asphalt roadway
                // (`±5.55 m` between curbs) so vehicles never wait for sidewalk pedestrians!
                let (jx, jz) = junction_xz(at.0, at.1);
                let (cdx, cdz) = cross_dir.vec_xz();
                let dist_from_road_center = ((pos.x - jx) * cdx + (pos.z - jz) * cdz).abs();
                if dist_from_road_center < 5.55 {
                    self.board
                        .mark_crosswalk_occupied(frame_id, at.0, at.1, crosswalk_side);
                }
                let remain =
                    Vec2::new((target_pos.x - pos.x) as f32, (target_pos.z - pos.z) as f32);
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
                // Never let opposing crowd separation push a crossing pedestrian backwards into traffic!
                let back = avoid.dot(base_dir);
                if back < 0.0 {
                    avoid -= base_dir * back;
                }
                let cross_ns_road = !cross_dir.is_ns();
                let sig = pedestrian_signal(at.0, at.1, cross_ns_road, now);
                // Hurry/jog across if signal started flashing, a car is nearby, or we need to step up fast!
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

fn spawn_static_box(
    builder: &mut SceneBuilder,
    position: DVec3,
    rotation: Quat,
    half_extents: [f32; 3],
) -> Result<()> {
    let entity = builder.world().spawn(EntitySpawnDesc {
        world_position: position,
        rotation,
        tags: T::PERSISTENT | T::PHYSICS_CAPABLE | T::STATIC_COLLIDER,
        ..Default::default()
    })?;
    builder.register_physics_body(PhysicsBodySpawn {
        entity,
        position,
        rotation,
        kind: BodyKind::Static,
        shape: ColliderShape::Box { half_extents }.into(),
        mass: 0.0,
        friction: 0.80,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    Ok(())
}

/// Register continuous static physics ground across the Port Meridian urban core:
/// - 1 continuous road asphalt slab at `y = 0.0` (supports all crosswalks & intersections)
/// - 64 raised city-block sidewalk slabs at `y = 0.161` matching `streets.py` (`42.84 m` half-size)
/// - Extra narrow pavement strips for any authored `walks` outside the `±384 m` core.
fn install_city_ground(builder: &mut SceneBuilder, paths: &[Route], count: usize) -> Result<()> {
    // 1. Continuous road asphalt plane (`y = 0.0` top surface).
    spawn_static_box(
        builder,
        DVec3::new(0.0, -0.25, 0.0),
        Quat::IDENTITY,
        [640.0, 0.25, 640.0],
    )?;

    // 2. Raised block paving (`y = 0.161` top surface, matching `streets.py:13` exactly),
    // including outer perimeter sidewalks along `ix = ±GRID_HALF` and `iz = ±GRID_HALF`.
    let half_h = (SIDEWALK_Y * 0.5) as f32;
    for bz in (-GRID_HALF - 1)..=GRID_HALF {
        for bx in (-GRID_HALF - 1)..=GRID_HALF {
            let cx = bx as f64 * BLOCK_PITCH_M + BLOCK_PITCH_M * 0.5;
            let cz = Z_ORIGIN_M + bz as f64 * BLOCK_PITCH_M + BLOCK_PITCH_M * 0.5;
            spawn_static_box(
                builder,
                DVec3::new(cx, SIDEWALK_Y * 0.5, cz),
                Quat::IDENTITY,
                [42.84, half_h, 42.84],
            )?;
        }
    }

    // 3. Fallback narrow pavement strips for distant authored routes outside the core block grid.
    let core_limit = GRID_HALF as f64 * BLOCK_PITCH_M - 4.0;
    for route in paths.iter().take(count) {
        let a = yup(route.a).as_dvec3();
        let b = yup(route.b).as_dvec3();
        if a.x.abs() < core_limit
            && b.x.abs() < core_limit
            && (a.z - Z_ORIGIN_M).abs() < core_limit
            && (b.z - Z_ORIGIN_M).abs() < core_limit
        {
            continue;
        }
        let delta = b - a;
        if !a.is_finite() || !b.is_finite() || delta.length() <= 1.0 {
            continue;
        }
        let yaw = Quat::from_rotation_y(delta.x.atan2(delta.z) as f32);
        spawn_static_box(
            builder,
            a.lerp(b, 0.5) - DVec3::Y * 0.08,
            yaw,
            [0.53, 0.08, 0.5 * a.distance(b) as f32 + 0.55],
        )?;
    }
    Ok(())
}

/// Spawn `count` complex UAF-animated urban pedestrians across Port Meridian's sidewalks,
/// storefronts, and signal-controlled crosswalks, plus the `AfterlightCrowdGrid` ECS system.
pub(super) fn install(
    builder: &mut SceneBuilder,
    root: &Path,
    library: &library::Library,
    paths: &[Route],
    board: Arc<TrafficBoard>,
    count: usize,
    info: &mut Inventory,
) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    let draw = DrawDistance::new(260., 360.).unwrap();
    let model = library.get("Pico").context("missing dispatch model")?;
    let rig = model.rig.context("missing Pico armature")?;
    let skeleton = builder.assets().get(rig).context("missing Pico skeleton")?;
    let bank = Arc::new(MotionBank::load_from_dir(&root.join("dispatch"))?);
    ensure!(
        skeleton.joint_names.len() == bank.bone_names.len()
            && skeleton
                .joint_names
                .iter()
                .all(|name| bank.bone_names.contains(name)),
        "motion bank differs from Pico skin"
    );
    builder.set_locomotion_for_skeleton(rig, bank.clone(), TraitStack::default());

    install_city_ground(builder, paths, count)?;

    // Register `AfterlightCrowdGrid` before `NpcMover` so parallel pedestrian controllers read
    // fresh crowd positions/velocities directly from ECS `MoverComponent`s every frame!
    let crowd_board = Arc::clone(&board);
    let mut ped_probes_scratch: Vec<PedProbe> = Vec::with_capacity(count);
    use engine_runtime::{GraphProduct, GraphSystem, wprod, wsys};
    builder.world_graph().add(
        engine_runtime::SystemSpec::new("AfterlightCrowdGrid")
            .after(&[wsys::SceneQuery::NAME])
            .before(&[wsys::NpcMover::NAME])
            .reads(&[wprod::MoverComponent::NAME])
            .writes(&["CrowdSpatialGrid"]),
        move |world, _ctx, _cmd| {
            ped_probes_scratch.clear();
            for (id, mover) in world.query::<MoverComponent>() {
                let p = mover.state.position;
                let v = mover.state.velocity;
                ped_probes_scratch.push(PedProbe {
                    id,
                    x: p.x as f32,
                    z: p.z as f32,
                    vx: v.x,
                    vz: v.z,
                });
            }
            crowd_board.publish_pedestrians(ped_probes_scratch.clone());
        },
    );

    // Pre-collect hero sidewalk legs (centered on Port Meridian Boulevard `ix=0` and inner ring)
    // plus broader citywide block sidewalk legs for multi-block commuters.
    type SidewalkLeg = ((i32, i32), (i32, i32), Dir, i8);
    let mut hero_legs: Vec<SidewalkLeg> = Vec::new();
    let mut city_legs: Vec<SidewalkLeg> = Vec::new();
    for iz in -GRID_HALF..=GRID_HALF {
        for ix in -GRID_HALF..=GRID_HALF {
            for dir in [Dir::North, Dir::East, Dir::South, Dir::West] {
                let (dx, dz) = dir.step_grid();
                let to = (ix + dx, iz + dz);
                if to.0.abs() > GRID_HALF || to.1.abs() > GRID_HALF {
                    continue;
                }
                let is_hero = (ix == 0 && iz.abs() <= 1)
                    || (to.0 == 0 && to.1.abs() <= 1)
                    || (ix.abs() <= 1 && iz.abs() <= 1);
                for side in [-1i8, 1i8] {
                    if is_hero {
                        hero_legs.push(((ix, iz), to, dir, side));
                    } else {
                        city_legs.push(((ix, iz), to, dir, side));
                    }
                }
            }
        }
    }

    // Build 8 shared outfit materials for `Pico`'s `"Postal"` shell so each pedestrian displays
    // true linear jacket colors without multiplying over taxi amber.
    let base_outfit_mat_id = model.parts.iter().find(|p| p.paintable).map(|p| p.material);
    let outfit_materials: [Option<AssetId>; PED_OUTFIT_ALBEDOS.len()] = {
        let assets = builder.assets();
        let src =
            base_outfit_mat_id.and_then(|id| assets.get(AssetHandle::<MaterialAsset>::new(id)));
        std::array::from_fn(|idx| {
            if idx == 0 {
                base_outfit_mat_id
            } else {
                src.as_ref().map(|mat_arc| {
                    let mut mat = (**mat_arc).clone();
                    mat.base_color = PED_OUTFIT_ALBEDOS[idx];
                    mat.name = format!("afterlight/surface/PicoOutfit/{idx}");
                    let key = mat.name.clone();
                    assets.insert_named(&key, mat).id
                })
            }
        })
    };

    let mut review = review::Review::load(root)?;
    for i in 0..count {
        let phase = (0.28 + i as f64 * 0.61803398875).fract();
        let script = if i == 0 { review.take() } else { None };
        let seed = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul((i as u64) + 17);

        let (home, yaw, mode) = if let Some(ref recording) = script {
            // Preserve exact index-0 staged review path!
            let route = &paths[0];
            let a = yup(route.a).as_dvec3();
            let b = yup(route.b).as_dvec3();
            let delta = b - a;
            let yaw = Quat::from_rotation_y(delta.x.atan2(delta.z) as f32);
            let home = a.lerp(b, recording.start);
            (
                home,
                yaw,
                PedMode::Promenade {
                    from: a,
                    to: b,
                    wait_until_s: 0.0,
                },
            )
        } else if i % 4 == 0 && !paths.is_empty() {
            // Archetype C (~25%): Storefront & authored corridor promenaders across all 1,150 routes
            // (populates Boulevard storefronts first, then broader district blocks for MassLOD tiers).
            let route = &paths[(i / 4) % paths.len()];
            let a = yup(route.a).as_dvec3();
            let b = yup(route.b).as_dvec3();
            let delta = b - a;
            let yaw = Quat::from_rotation_y(delta.x.atan2(delta.z) as f32);
            let home = a.lerp(b, 0.12 + 0.76 * phase);
            (
                home,
                yaw,
                PedMode::Promenade {
                    from: a,
                    to: b,
                    wait_until_s: 0.0,
                },
            )
        } else {
            // Archetypes A & B (~75%): Multi-block sidewalk & signal-controlled crosswalk commuters!
            // ~62% start in the central hero boulevard + adjacent blocks, ~38% across the 768 m city.
            let use_hero = !hero_legs.is_empty() && (i % 8 < 5 || city_legs.is_empty());
            let (from, to, dir, side) = if use_hero {
                hero_legs[(i * 11 + 3) % hero_legs.len()]
            } else {
                city_legs[(i * 17 + 7) % city_legs.len()]
            };
            let lane = if i.is_multiple_of(2) {
                OUTER_LANE_M
            } else {
                INNER_LANE_M
            };
            let start = UrbanPedestrian::sidewalk_point(from, dir, CROSSWALK_OFFSET_M, side, lane);
            let end = UrbanPedestrian::sidewalk_point(to, dir, -CROSSWALK_OFFSET_M, side, lane);
            let home = start.lerp(end, 0.08 + 0.84 * phase);
            let (fx, fz) = dir.vec_xz();
            let yaw = Quat::from_rotation_y((fx as f32).atan2(fz as f32));
            let browse_at = (i % 3 == 1).then(|| 0.25 + 0.50 * ((phase * 3.7).fract()));
            (
                home,
                yaw,
                PedMode::Sidewalk {
                    from,
                    to,
                    dir,
                    side,
                    lane,
                    browse_at,
                },
            )
        };

        let outfit_mat = if script.is_some() {
            outfit_materials[0]
        } else {
            outfit_materials[i % outfit_materials.len()]
        };
        let scale = if script.is_some() {
            Vec3::ONE
        } else {
            Vec3::splat(0.94 + 0.12 * phase as f32)
        };

        let mut owner = None;
        for part in &model.parts {
            let material = if part.paintable {
                outfit_mat.unwrap_or(part.material)
            } else {
                part.material
            };
            let row = EntitySpawnDesc {
                name: format!("Pico {i:03}"),
                world_position: home,
                rotation: yaw,
                scale,
                mesh: part.mesh,
                material,
                skeleton: rig.id,
                tags: part.tags | T::MOVABLE,
                bounds_radius: 1.72,
                tint: [1.0; 4],
                ..Default::default()
            };
            info.record(&row, part.triangles);
            let world = builder.world();
            let id = world.spawn(row)?;
            world.insert_component(id, draw);
            if let Some(parent) = owner {
                // `AgentPart(parent)` hook automatically attaches `ChildOf(parent)`, while
                // `SkinComponent` relationship maintains `SkinChildren` on the pose source.
                world.insert_bundle(
                    id,
                    (
                        AgentPart(parent),
                        SkinComponent {
                            pose_source: parent,
                        },
                    ),
                );
            } else {
                owner = Some(id);
            }
        }
        let entity = owner.context("empty Pico mesh")?;
        let mut mover = MoverComponent::new(entity, home, yaw);
        mover.capsule_radius = 0.34;
        mover.capsule_half_height = 0.45;
        mover.max_step_height = 0.28;

        let is_jogger = i % 9 == 4 && script.is_none();
        let walk_speed = 0.96 + 0.48 * phase as f32;
        let hurry_speed = 2.35 + 0.65 * phase as f32;

        let mut agent = NpcAgent {
            entity,
            mover,
            mesh_root_rot: Quat::IDENTITY,
            uaf: UafInstance::new(entity, bank.bone_names.len(), phase as f32, false),
            warp_targets: Vec::new(),
            behavior: Box::new(UrbanPedestrian {
                board: Arc::clone(&board),
                mode,
                walk_speed,
                hurry_speed,
                is_jogger,
                rng_state: seed,
                bg_phase: phase as f32,
                last_progress_pos: home,
                stuck_s: 0.0,
            }),
        };
        if let Some(review) = script {
            review.install(&mut agent, &bank, yaw * Vec3::Z)?;
        }
        builder.add_agent(agent);
    }

    install_dynamic_props(builder, library, paths, count.min(paths.len()), draw, info)?;
    Ok(())
}

/// Spawn grounded `BodyKind::Dynamic` plaza props on static pavement colliders so Rapier async
/// simulation and narrow-phase `ContactEvent`s run live in Afterlight without obstructing couriers.
fn install_dynamic_props(
    builder: &mut SceneBuilder,
    library: &library::Library,
    paths: &[Route],
    count: usize,
    draw: DrawDistance,
    info: &mut Inventory,
) -> Result<()> {
    let Some(prop) = library
        .get("Carafes")
        .or_else(|| library.get("TurnerStool"))
        .or_else(|| library.get("FlutedTerrazzo"))
    else {
        return Ok(());
    };
    let anchor = DVec3::new(0.28, 1.43, 22.46);
    let mut placed = 0usize;
    for (i, route) in paths.iter().take(count).enumerate() {
        let a = yup(route.a).as_dvec3();
        let b = yup(route.b).as_dvec3();
        let mid = a.lerp(b, 0.5);
        if mid.distance(anchor) > 72.0 {
            continue;
        }
        let dir = (b - a).normalize_or_zero();
        let right = DVec3::new(dir.z, 0.0, -dir.x).normalize_or_zero();
        let side = if placed.is_multiple_of(2) {
            0.36
        } else {
            -0.36
        };
        for tier in 0..2 {
            let along = 0.42 + 0.16 * tier as f64;
            let pos = a.lerp(b, along) + right * side + DVec3::Y * 0.19;
            let yaw = Quat::from_rotation_y((i * 2 + tier) as f32 * 0.85);
            let mut root = None;
            for part in &prop.parts {
                let mut tags = (part.tags & !T::SPATIALLY_LOADED)
                    | T::PERSISTENT
                    | T::MOVABLE
                    | T::PHYSICS_CAPABLE
                    | T::DYNAMIC_BODY;
                tags.remove(T::STATIC_COLLIDER);
                let row = EntitySpawnDesc {
                    name: format!("AfterlightDynamicProp {placed}_{tier}"),
                    world_position: pos,
                    rotation: yaw,
                    scale: Vec3::splat(0.65),
                    mesh: part.mesh,
                    material: part.material,
                    tags,
                    bounds_radius: 0.5,
                    ..Default::default()
                };
                info.record(&row, part.triangles);
                let world = builder.world();
                let id = world.spawn(row)?;
                world.insert_component(id, draw);
                if let Some(parent) = root {
                    world.attach(id, parent);
                } else {
                    root = Some(id);
                }
            }
            if let Some(entity) = root {
                builder.register_physics_body(PhysicsBodySpawn {
                    entity,
                    position: pos,
                    rotation: yaw,
                    kind: BodyKind::Dynamic,
                    shape: ColliderShape::Box {
                        half_extents: [0.18, 0.18, 0.18],
                    }
                    .into(),
                    mass: 8.5,
                    friction: 0.58,
                    restitution: 0.22,
                    linear_velocity: Vec3::new(0.04, -0.05, 0.04),
                    angular_velocity: Vec3::new(0.15, 0.10, -0.10),
                });
            }
        }
        placed += 1;
        if placed >= 4 {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::{
        EntityId,
        time::{EngineClock, FrameInput, FrameTime},
    };
    use engine_physics::{PhysicsInputBuffer, QueryWorld};

    #[test]
    fn urban_pedestrians_cross_road_and_climb_opposite_sidewalk_curb_without_sticking() {
        let mut qworld = QueryWorld::default();
        let mut input = PhysicsInputBuffer::default();
        // Port Meridian road asphalt (`y = 0.0`) + two opposite block sidewalk slabs (`y = 0.161`)
        // flanking avenue `ix = 0` (`curb edges at x = ±5.16 m`).
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(1000, 1),
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: ColliderShape::Box {
                half_extents: [640.0, 0.25, 640.0],
            }
            .into(),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        for (idx, bx) in [-1i32, 0i32].into_iter().enumerate() {
            let cx = bx as f64 * BLOCK_PITCH_M + BLOCK_PITCH_M * 0.5;
            let cz = Z_ORIGIN_M + BLOCK_PITCH_M * 0.5;
            input.spawn_bodies.push(PhysicsBodySpawn {
                entity: EntityId::new(1001 + idx as u32, 1),
                position: DVec3::new(cx, SIDEWALK_Y * 0.5, cz),
                rotation: Quat::IDENTITY,
                kind: BodyKind::Static,
                shape: ColliderShape::Box {
                    half_extents: [42.84, (SIDEWALK_Y * 0.5) as f32, 42.84],
                }
                .into(),
                mass: 0.0,
                friction: 0.8,
                restitution: 0.0,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            });
        }
        qworld.sync_inputs(&input, 1);
        let view = qworld.view();

        let board = Arc::new(TrafficBoard::default());
        let at = (0, 0);
        let start = UrbanPedestrian::sidewalk_point(at, Dir::South, CROSSWALK_OFFSET_M, 1, CURB_WAIT_M);
        let target =
            UrbanPedestrian::sidewalk_point(at, Dir::South, CROSSWALK_OFFSET_M, -1, CURB_WAIT_M + 0.35);

        let entity = EntityId::new(1, 1);
        let mut mover = MoverComponent::new(entity, start, Quat::IDENTITY);
        mover.capsule_radius = 0.34;
        mover.capsule_half_height = 0.45;
        mover.max_step_height = 0.28;

        // Slow non-jogger pedestrian (`walk_speed = 0.96 m/s`, the exact case that previously froze at the curb!).
        let mut ped = UrbanPedestrian {
            board: Arc::clone(&board),
            mode: PedMode::Crossing {
                at,
                crosswalk_side: Dir::South,
                cross_dir: Dir::East,
                target_pos: target,
                next_dir: Dir::South,
                next_side: -1,
                lane: OUTER_LANE_M,
            },
            walk_speed: 0.96,
            hurry_speed: 2.35,
            is_jogger: false,
            rng_state: 42,
            bg_phase: 0.0,
            last_progress_pos: start,
            stuck_s: 0.0,
        };

        let mut clock = EngineClock::default();
        let mut reached_sidewalk = false;
        for _ in 0..720 {
            let time: FrameTime = clock.advance(FrameInput::BENCHMARK);
            board.begin_crosswalk_frame(time.frame_id);
            let motion = ped.update(AgentUpdate {
                mover: &mover,
                motion_graph: None,
                query: Some(&view),
                time,
                impact: 0.0,
                player: None,
            });
            if let Some((w, r)) = motion.speeds {
                mover.set_speeds(w, r);
            }
            mover.simulate_frame(&motion.input, Some(&view), time.steps);
            assert!(
                ped.stuck_s < 0.6,
                "pedestrian stuck on curb! stuck_s={} pos={:?} mode={:?}",
                ped.stuck_s,
                mover.state.position,
                ped.mode
            );
            if matches!(ped.mode, PedMode::Sidewalk { .. }) && mover.state.position.x > 5.4 {
                reached_sidewalk = true;
                break;
            }
        }
        assert!(
            reached_sidewalk,
            "pedestrian failed to cross and mount opposite sidewalk: pos={:?}",
            mover.state.position
        );
        assert!(
            (mover.state.position.y - SIDEWALK_Y).abs() < 0.02,
            "pedestrian must stand cleanly atop 0.161 m sidewalk, got y={}",
            mover.state.position.y
        );
    }
}
