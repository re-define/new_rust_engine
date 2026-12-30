//! IDM car-following simulation tick, intersection right-of-way conflict resolution, and integration.

use super::{
    INTERSECTION_HALF_M, ParkedObstacle, STRAIGHT_LEN_M, Segment, VehicleAgent,
    intersection_arc_len, intersection_pose, parked_overtake_shift, straight_pose,
};
use crate::traffic::{
    Dir, GRID_DIM, GRID_HALF, STOP_LINE_DIST_M, SignalPhase, TrafficBoard, paths_conflict,
    vehicle_signal,
};
use glam::DVec3;

const JUNCTION_COUNT: usize = GRID_DIM * GRID_DIM;
const LANE_COUNT: usize = JUNCTION_COUNT * 4;

const MAX_ACCEL: f64 = 3.4;
const COMFORT_DECEL: f64 = 4.2;
const MIN_GAP_M: f64 = 2.8;
const VEH_LEN_M: f64 = 5.0;
const TIME_HEADWAY_S: f64 = 1.05;

#[inline]
fn junction_slot((ix, iz): (i32, i32)) -> Option<usize> {
    if !(-GRID_HALF..=GRID_HALF).contains(&ix) || !(-GRID_HALF..=GRID_HALF).contains(&iz) {
        return None;
    }
    Some(((iz + GRID_HALF) as usize) * GRID_DIM + (ix + GRID_HALF) as usize)
}

#[inline]
fn lane_slot(from: (i32, i32), dir: Dir) -> Option<usize> {
    junction_slot(from).map(|j| j * 4 + dir as usize)
}

pub(in crate::traffic) struct TrafficSimScratch {
    lane_index: Vec<Vec<(usize, f64)>>,
    active_lanes: Vec<usize>,
    junction_busy: Vec<Vec<(usize, Dir, Dir, f64)>>,
    active_junctions: Vec<usize>,
    speeds: Vec<f64>,
    positions: Vec<DVec3>,
    accels: Vec<f64>,
    legit_red_wait: Vec<bool>,
}

impl TrafficSimScratch {
    pub(in crate::traffic) fn with_capacity(n: usize) -> Self {
        Self {
            lane_index: vec![Vec::new(); LANE_COUNT],
            active_lanes: Vec::with_capacity(LANE_COUNT),
            junction_busy: vec![Vec::new(); JUNCTION_COUNT],
            active_junctions: Vec::with_capacity(JUNCTION_COUNT),
            speeds: Vec::with_capacity(n),
            positions: Vec::with_capacity(n),
            accels: Vec::with_capacity(n),
            legit_red_wait: Vec::with_capacity(n),
        }
    }

    #[inline]
    fn lane(&self, from: (i32, i32), dir: Dir) -> &[(usize, f64)] {
        lane_slot(from, dir).map_or(&[], |slot| self.lane_index[slot].as_slice())
    }

    #[inline]
    fn junction(&self, at: (i32, i32)) -> &[(usize, Dir, Dir, f64)] {
        junction_slot(at).map_or(&[], |slot| self.junction_busy[slot].as_slice())
    }
}

struct GapEval {
    v0: f64,
    best_gap: f64,
    leader_speed: f64,
    same_lane_gap: f64,
    legit_red_wait: bool,
}

struct StepCtx<'a> {
    board: &'a TrafficBoard,
    frame_id: u64,
    now: f64,
    scratch: &'a TrafficSimScratch,
}

fn eval_straight_gap(
    idx: usize,
    v: &VehicleAgent,
    from: (i32, i32),
    to: (i32, i32),
    dirs: (Dir, Dir),
    s: f64,
    ctx: &StepCtx<'_>,
) -> GapEval {
    let (dir, next_out) = dirs;
    let scratch = ctx.scratch;
    let mut best_gap = 1.0e9_f64;
    let mut leader_speed = v.desired_speed;
    let mut same_lane_gap = 1.0e9_f64;
    let mut legit_red_wait = false;

    let lane = scratch.lane(from, dir);
    if let Ok(pos_i) = lane.binary_search_by(|&(k, ks)| ks.total_cmp(&s).then_with(|| k.cmp(&idx)))
        && pos_i + 1 < lane.len()
    {
        let (lead_idx, lead_s) = lane[pos_i + 1];
        let gap = (lead_s - s - VEH_LEN_M).max(0.1);
        same_lane_gap = gap;
        if gap < best_gap {
            best_gap = gap;
            leader_speed = scratch.speeds[lead_idx];
        }
    }

    let dist_to_stop = (STRAIGHT_LEN_M - (STOP_LINE_DIST_M - INTERSECTION_HALF_M) - s).max(0.0);
    let sig = vehicle_signal(to.0, to.1, dir, ctx.now);
    let ped_in_crosswalk = dist_to_stop > 0.35
        && ctx
            .board
            .is_crosswalk_occupied(ctx.frame_id, to.0, to.1, dir.opposite());
    let must_stop_signal = match sig {
        SignalPhase::Green => false,
        SignalPhase::Yellow => dist_to_stop > 3.5,
        SignalPhase::Red => true,
    };
    if must_stop_signal && dist_to_stop < 26.0 {
        legit_red_wait = true;
    }
    if (must_stop_signal || ped_in_crosswalk) && dist_to_stop < best_gap {
        best_gap = dist_to_stop.max(0.08);
        leader_speed = 0.0;
    }

    let green_creep_override = !must_stop_signal && v.stall_s > 2.4;
    if !green_creep_override {
        for &(other_idx, other_in, other_out, other_u) in scratch.junction(to) {
            if other_u >= 0.88 || !paths_conflict(dir, next_out, other_in, other_out) {
                continue;
            }
            let stop_gap = if other_in == dir {
                let box_dist = (STRAIGHT_LEN_M - s)
                    + other_u * intersection_arc_len(other_in, other_out)
                    - VEH_LEN_M;
                box_dist.max(0.15)
            } else {
                dist_to_stop.max(0.15)
            };
            if stop_gap < best_gap {
                best_gap = stop_gap;
                leader_speed = if other_in == dir {
                    scratch.speeds[other_idx]
                } else {
                    0.0
                };
            }
        }
    }

    if !must_stop_signal
        && dist_to_stop < 14.0
        && v.stall_s < 3.5
        && let Some(&(tail_idx, tail_s)) = scratch.lane(to, next_out).first()
        && tail_s < VEH_LEN_M + 2.2
        && scratch.speeds[tail_idx] < 1.0
        && dist_to_stop < best_gap
    {
        best_gap = dist_to_stop.max(0.15);
        leader_speed = 0.0;
    }

    GapEval {
        v0: v.desired_speed,
        best_gap,
        leader_speed,
        same_lane_gap,
        legit_red_wait,
    }
}

fn eval_intersection_gap(
    idx: usize,
    v: &VehicleAgent,
    at: (i32, i32),
    dirs: (Dir, Dir),
    u: f64,
    arc_len: f64,
    ctx: &StepCtx<'_>,
) -> GapEval {
    let (in_dir, out_dir) = dirs;
    let scratch = ctx.scratch;
    let v0 = if out_dir != in_dir {
        v.desired_speed.min(8.2)
    } else {
        v.desired_speed
    };
    let mut best_gap = 1.0e9_f64;
    let mut leader_speed = v.desired_speed;
    let mut same_lane_gap = 1.0e9_f64;

    let clearing_box = v.stall_s > 1.2;
    let exit_ped = !clearing_box
        && ctx
            .board
            .is_crosswalk_occupied(ctx.frame_id, at.0, at.1, out_dir);
    if exit_ped && u < 0.72 {
        let remain = ((0.76 - u) * arc_len).max(0.35);
        if remain < best_gap {
            best_gap = remain;
            leader_speed = 0.6;
        }
    }

    for &(other_idx, other_in, other_out, other_u) in scratch.junction(at) {
        if other_idx == idx || !paths_conflict(in_dir, out_dir, other_in, other_out) {
            continue;
        }
        let same_stream = in_dir == other_in || out_dir == other_out;
        let other_ahead_progress =
            other_u > u + 0.03 || ((other_u - u).abs() <= 0.03 && other_idx < idx);
        if !other_ahead_progress || (!same_stream && clearing_box) {
            continue;
        }
        let rel = scratch.positions[other_idx] - scratch.positions[idx];
        let fwd = rel.x * f64::from(v.heading.x) + rel.z * f64::from(v.heading.y);
        let lat = (-rel.x * f64::from(v.heading.y) + rel.z * f64::from(v.heading.x)).abs();
        if fwd > 0.2 && lat < 3.4 {
            let gap = (fwd - VEH_LEN_M).max(0.2);
            if same_stream {
                same_lane_gap = same_lane_gap.min(gap);
            }
            if gap < best_gap {
                best_gap = gap;
                leader_speed = scratch.speeds[other_idx];
            }
        }
    }

    if let Some(&(lead_idx, lead_s)) = scratch.lane(at, out_dir).first() {
        let dist_to_exit = (1.0 - u) * arc_len;
        let gap = (dist_to_exit + lead_s - VEH_LEN_M).max(0.2);
        same_lane_gap = same_lane_gap.min(gap);
        if gap < best_gap {
            best_gap = gap;
            leader_speed = scratch.speeds[lead_idx];
        }
    }

    GapEval {
        v0,
        best_gap,
        leader_speed,
        same_lane_gap,
        legit_red_wait: false,
    }
}

fn rebuild_scratch_indices(fleet: &[VehicleAgent], scratch: &mut TrafficSimScratch) {
    for slot in scratch.active_lanes.drain(..) {
        scratch.lane_index[slot].clear();
    }
    for slot in scratch.active_junctions.drain(..) {
        scratch.junction_busy[slot].clear();
    }
    for (idx, v) in fleet.iter().enumerate() {
        match v.segment {
            Segment::Straight { from, dir, s, .. } => {
                if let Some(slot) = lane_slot(from, dir) {
                    let bucket = &mut scratch.lane_index[slot];
                    if bucket.is_empty() {
                        scratch.active_lanes.push(slot);
                    }
                    bucket.push((idx, s));
                }
            }
            Segment::Intersection {
                at,
                in_dir,
                out_dir,
                u,
                ..
            } => {
                if let Some(slot) = junction_slot(at) {
                    let bucket = &mut scratch.junction_busy[slot];
                    if bucket.is_empty() {
                        scratch.active_junctions.push(slot);
                    }
                    bucket.push((idx, in_dir, out_dir, u));
                }
            }
        }
    }
    for &slot in &scratch.active_lanes {
        scratch.lane_index[slot]
            .sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    }

    scratch.speeds.clear();
    scratch.positions.clear();
    for v in fleet.iter() {
        scratch.speeds.push(v.speed);
        scratch.positions.push(v.pos);
    }
}

fn compute_fleet_accels(
    fleet: &[VehicleAgent],
    board: &TrafficBoard,
    frame_id: u64,
    now: f64,
    scratch: &mut TrafficSimScratch,
) {
    scratch.accels.clear();
    scratch.accels.resize(fleet.len(), 0.0);
    scratch.legit_red_wait.clear();
    scratch.legit_red_wait.resize(fleet.len(), false);

    for (idx, v) in fleet.iter().enumerate() {
        let ctx = StepCtx {
            board,
            frame_id,
            now,
            scratch,
        };
        let eval = match v.segment {
            Segment::Straight {
                from,
                to,
                dir,
                next_out,
                s,
            } => eval_straight_gap(idx, v, from, to, (dir, next_out), s, &ctx),
            Segment::Intersection {
                at,
                in_dir,
                out_dir,
                u,
                arc_len,
            } => eval_intersection_gap(idx, v, at, (in_dir, out_dir), u, arc_len, &ctx),
        };
        scratch.legit_red_wait[idx] = eval.legit_red_wait;

        let dv = v.speed - eval.leader_speed;
        let s_star = MIN_GAP_M
            + (v.speed * TIME_HEADWAY_S
                + (v.speed * dv) / (2.0 * (MAX_ACCEL * COMFORT_DECEL).sqrt()))
            .max(0.0);
        let free_term = 1.0 - (v.speed / eval.v0.max(1.0)).powi(4);
        let int_term = if eval.best_gap < 1.0e5 {
            (s_star / eval.best_gap.max(0.15)).powi(2)
        } else {
            0.0
        };
        let mut accel = (MAX_ACCEL * (free_term - int_term)).clamp(-7.5, MAX_ACCEL);
        if v.stall_s > 1.5 && !eval.legit_red_wait && eval.same_lane_gap > 2.2 {
            accel = accel.max(1.8);
        }
        scratch.accels[idx] = accel;
    }
}

fn integrate_fleet(
    fleet: &mut [VehicleAgent],
    parked: &[ParkedObstacle],
    dt: f64,
    scratch: &TrafficSimScratch,
) {
    for (idx, v) in fleet.iter_mut().enumerate() {
        let a = scratch.accels[idx];
        v.speed = (v.speed + a * dt).clamp(0.0, v.desired_speed);
        if v.speed < 0.35 && !scratch.legit_red_wait[idx] {
            v.stall_s += dt;
        } else if v.speed >= 0.75 || scratch.legit_red_wait[idx] {
            v.stall_s = 0.0;
        }
        let step = v.speed * dt;

        let mut curvature = 0.0_f64;
        let (wx, wz, heading) = match v.segment {
            Segment::Straight {
                from,
                to,
                dir,
                next_out,
                mut s,
            } => {
                s += step;
                if s >= STRAIGHT_LEN_M {
                    let overflow = s - STRAIGHT_LEN_M;
                    let arc_len = intersection_arc_len(dir, next_out);
                    let u = (overflow / arc_len).clamp(0.0, 0.999);
                    v.segment = Segment::Intersection {
                        at: to,
                        in_dir: dir,
                        out_dir: next_out,
                        u,
                        arc_len,
                    };
                    let (x, z, h, curv) = intersection_pose(to, dir, next_out, u);
                    curvature = curv;
                    (x, z, h)
                } else {
                    v.segment = Segment::Straight {
                        from,
                        to,
                        dir,
                        next_out,
                        s,
                    };
                    let target_shift = parked_overtake_shift(from, dir, s, parked);
                    let blend = (dt * 4.5).min(1.0);
                    v.lateral_shift += (target_shift - v.lateral_shift) * blend;
                    straight_pose(from, dir, s, v.lateral_shift)
                }
            }
            Segment::Intersection {
                at,
                in_dir,
                out_dir,
                mut u,
                arc_len,
            } => {
                u += step / arc_len.max(1.0);
                if u >= 1.0 {
                    let overflow = (u - 1.0) * arc_len;
                    let (dx, dz) = out_dir.step_grid();
                    let next_to = (at.0 + dx, at.1 + dz);
                    let next_out = v.choose_next_dir(next_to, out_dir);
                    let s = overflow.min(STRAIGHT_LEN_M - 0.1);
                    v.segment = Segment::Straight {
                        from: at,
                        to: next_to,
                        dir: out_dir,
                        next_out,
                        s,
                    };
                    v.lateral_shift = parked_overtake_shift(at, out_dir, s, parked);
                    straight_pose(at, out_dir, s, v.lateral_shift)
                } else {
                    v.segment = Segment::Intersection {
                        at,
                        in_dir,
                        out_dir,
                        u,
                        arc_len,
                    };
                    let (x, z, h, curv) = intersection_pose(at, in_dir, out_dir, u);
                    curvature = curv;
                    (x, z, h)
                }
            }
        };

        v.pos = DVec3::new(wx, 0.011, wz);
        v.heading = heading;

        let target_pitch = (a as f32 * 0.0055).clamp(-0.032, 0.018);
        let lat_accel = (v.speed * v.speed * curvature) as f32;
        let target_roll = (lat_accel * 0.009).clamp(-0.055, 0.055);
        let susp_alpha = (dt as f32 * 8.0).min(1.0);
        v.pitch_rad += (target_pitch - v.pitch_rad) * susp_alpha;
        v.roll_rad += (target_roll - v.roll_rad) * susp_alpha;
    }
}

/// Advance all vehicles by one fixed/clamped simulation tick using IDM car-following,
/// exact directional intersection conflict filtering, acyclic right-of-way priority,
/// anti-spillback protection, and anti-stall clearance.
pub(in crate::traffic) fn step_fleet(
    fleet: &mut [VehicleAgent],
    parked: &[ParkedObstacle],
    board: &TrafficBoard,
    frame_id: u64,
    now: f64,
    dt: f64,
    scratch: &mut TrafficSimScratch,
) {
    rebuild_scratch_indices(fleet, scratch);
    compute_fleet_accels(fleet, board, frame_id, now, scratch);
    integrate_fleet(fleet, parked, dt, scratch);
}
