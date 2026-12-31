//! Vehicle agent state machine, kinematic poses, IDM car-following, intersection conflict
//! resolution, and zero-flatten NaniteAssembly fleet registration.

mod spawn;
mod step;

pub(super) use spawn::{build_initial_segments, register_vehicle_assemblies};
pub(super) use step::{TrafficSimScratch, step_fleet};

use super::{BLOCK_PITCH_M, Dir, GRID_HALF, LANE_COUNT, LANE_OFFSET_M, junction_xz, lane_slot};
use engine_sim::authoring::EntityId;
use glam::{DVec3, Quat, Vec2, Vec3};

#[derive(Clone, Copy, Debug)]
pub(super) enum Segment {
    /// Driving straight from junction `from` toward junction `to` in direction `dir`,
    /// with the maneuver `next_out` already selected for exact conflict checking at `to`.
    /// `s` ranges from `0.0` (junction `from` exit) to `STRAIGHT_LEN_M` (junction `to` entry).
    Straight {
        from: (i32, i32),
        to: (i32, i32),
        dir: Dir,
        next_out: Dir,
        s: f64,
    },
    /// Smooth quarter-circle or straight traversal inside junction `at`, entering from `in_dir`
    /// and exiting in `out_dir`. `u` ranges from `0.0..=1.0`.
    Intersection {
        at: (i32, i32),
        in_dir: Dir,
        out_dir: Dir,
        u: f64,
        arc_len: f64,
    },
}

pub(super) const INTERSECTION_HALF_M: f64 = 10.5;
pub(super) const STRAIGHT_LEN_M: f64 = BLOCK_PITCH_M - 2.0 * INTERSECTION_HALF_M;

pub(super) struct VehicleAgent {
    pub(super) root: EntityId,
    pub(super) lights: Vec<(EntityId, Vec3, Quat)>,
    pub(super) segment: Segment,
    pub(super) speed: f64,
    pub(super) desired_speed: f64,
    pub(super) pitch_rad: f32,
    pub(super) roll_rad: f32,
    pub(super) lateral_shift: f64,
    pub(super) rng_state: u64,
    pub(super) pos: DVec3,
    pub(super) heading: Vec2,
    pub(super) last_chunk: (i32, i32),
    /// Continuous time (s) spent nearly stationary when not legitimately waiting on a red signal.
    pub(super) stall_s: f64,
}

pub(super) fn choose_next_dir(rng_state: &mut u64, at: (i32, i32), in_dir: Dir) -> Dir {
    let candidates = [
        (in_dir, 60u32),
        (in_dir.turn_right(), 24u32),
        (in_dir.turn_left(), 16u32),
    ];
    let mut valid = [(in_dir, 0u32); 3];
    let mut count = 0usize;
    let mut total_w = 0u32;
    for (d, w) in candidates {
        let (dx, dz) = d.step_grid();
        let nx = at.0 + dx;
        let nz = at.1 + dz;
        if nx.abs() <= GRID_HALF && nz.abs() <= GRID_HALF {
            valid[count] = (d, w);
            count += 1;
            total_w += w;
        }
    }
    if count == 0 {
        return in_dir.opposite();
    }
    let roll = (crate::splitmix64(rng_state) as u32) % total_w;
    let mut acc = 0u32;
    for &(d, w) in &valid[..count] {
        acc += w;
        if roll < acc {
            return d;
        }
    }
    valid[0].0
}

impl VehicleAgent {
    #[inline]
    pub(super) fn choose_next_dir(&mut self, at: (i32, i32), in_dir: Dir) -> Dir {
        choose_next_dir(&mut self.rng_state, at, in_dir)
    }
}

/// Evaluate world XZ position and unit heading along a straight road segment.
#[inline]
pub(super) fn straight_pose(
    from: (i32, i32),
    dir: Dir,
    s: f64,
    lateral_shift: f64,
) -> (f64, f64, Vec2) {
    let (jx, jz) = junction_xz(from.0, from.1);
    let (fx, fz) = dir.vec_xz();
    let (rx, rz) = dir.right_xz();
    let along = INTERSECTION_HALF_M + s;
    let lane = LANE_OFFSET_M + lateral_shift;
    let x = jx + fx * along + rx * lane;
    let z = jz + fz * along + rz * lane;
    (x, z, Vec2::new(fx as f32, fz as f32))
}

/// Evaluate world XZ position, unit heading, and signed curvature (1/R) inside an intersection.
pub(super) fn intersection_pose(
    at: (i32, i32),
    in_dir: Dir,
    out_dir: Dir,
    u: f64,
) -> (f64, f64, Vec2, f64) {
    let (jx, jz) = junction_xz(at.0, at.1);
    let (ifx, ifz) = in_dir.vec_xz();
    let (irx, irz) = in_dir.right_xz();
    let (ofx, ofz) = out_dir.vec_xz();
    let (orx, orz) = out_dir.right_xz();

    let p0 = Vec2::new(
        (jx - ifx * INTERSECTION_HALF_M + irx * LANE_OFFSET_M) as f32,
        (jz - ifz * INTERSECTION_HALF_M + irz * LANE_OFFSET_M) as f32,
    );
    let p2 = Vec2::new(
        (jx + ofx * INTERSECTION_HALF_M + orx * LANE_OFFSET_M) as f32,
        (jz + ofz * INTERSECTION_HALF_M + orz * LANE_OFFSET_M) as f32,
    );

    if in_dir == out_dir {
        let t = u.clamp(0.0, 1.0) as f32;
        let p = p0.lerp(p2, t);
        return (
            f64::from(p.x),
            f64::from(p.y),
            Vec2::new(ifx as f32, ifz as f32),
            0.0,
        );
    }

    let p1 = if in_dir.is_ns() {
        Vec2::new(p0.x, p2.y)
    } else {
        Vec2::new(p2.x, p0.y)
    };
    let t = u.clamp(0.0, 1.0) as f32;
    let omt = 1.0 - t;
    let p = p0 * (omt * omt) + p1 * (2.0 * omt * t) + p2 * (t * t);
    let deriv = (p1 - p0) * (2.0 * omt) + (p2 - p1) * (2.0 * t);
    let heading = deriv.normalize_or_zero();
    let signed_turn = if out_dir == in_dir.turn_right() {
        1.0
    } else {
        -1.0
    };
    let curv = signed_turn / INTERSECTION_HALF_M.max(4.0);
    (f64::from(p.x), f64::from(p.y), heading, curv)
}

pub(super) fn intersection_arc_len(in_dir: Dir, out_dir: Dir) -> f64 {
    if in_dir == out_dir {
        2.0 * INTERSECTION_HALF_M
    } else if out_dir == in_dir.turn_right() {
        (INTERSECTION_HALF_M - LANE_OFFSET_M) * std::f64::consts::FRAC_PI_2
    } else {
        (INTERSECTION_HALF_M + LANE_OFFSET_M) * std::f64::consts::FRAC_PI_2
    }
}

/// Convert vehicle heading (XZ) + suspension pitch & body roll into a world `Quat`.
#[inline]
pub(super) fn vehicle_quat(heading: Vec2, pitch_rad: f32, roll_rad: f32) -> Quat {
    let yaw = (-heading.x).atan2(-heading.y);
    Quat::from_rotation_y(yaw) * Quat::from_rotation_x(pitch_rad) * Quat::from_rotation_z(roll_rad)
}

/// Static parked-cab obstacle `(world_x, world_z)` that moving cars smoothly weave around.
#[derive(Clone, Copy)]
pub(crate) struct ParkedObstacle {
    pub x: f64,
    pub z: f64,
}

const OVERTAKE_RANGE_M: f64 = 15.0;

/// Parked cabs never move. Index the swept lane once and leave the exact
/// longitudinal and lateral tests to the current vehicle pose.
pub(super) struct ParkedLanes {
    lanes: Vec<Vec<ParkedObstacle>>,
}

impl ParkedLanes {
    pub(super) fn new(parked: &[ParkedObstacle]) -> Self {
        let mut lanes = vec![Vec::new(); LANE_COUNT];
        let half = STRAIGHT_LEN_M * 0.5;
        for iz in -GRID_HALF..=GRID_HALF {
            for ix in -GRID_HALF..=GRID_HALF {
                let from = (ix, iz);
                for dir in [Dir::North, Dir::East, Dir::South, Dir::West] {
                    let slot = lane_slot(from, dir).expect("junction on the road grid");
                    let (x, z, _) = straight_pose(from, dir, half, 0.0);
                    let (fx, fz) = dir.vec_xz();
                    let reach_x = half * fx.abs() + OVERTAKE_RANGE_M;
                    let reach_z = half * fz.abs() + OVERTAKE_RANGE_M;
                    lanes[slot].extend(parked.iter().copied().filter(|cab| {
                        (cab.x - x).abs() <= reach_x && (cab.z - z).abs() <= reach_z
                    }));
                }
            }
        }
        Self { lanes }
    }

    pub(super) fn overtake_shift(&self, from: (i32, i32), dir: Dir, s: f64) -> f64 {
        let slot = lane_slot(from, dir).expect("vehicle on the road grid");
        let parked = &self.lanes[slot];
        if parked.is_empty() {
            return 0.0;
        }
        parked_overtake_shift(from, dir, s, parked)
    }
}

/// Compute smooth lateral overtake shift (in meters toward street centerline, negative = left)
/// when a moving vehicle approaches any static parked cab on its side of the road.
pub(super) fn parked_overtake_shift(
    from: (i32, i32),
    dir: Dir,
    s: f64,
    parked: &[ParkedObstacle],
) -> f64 {
    let (base_x, base_z, _) = straight_pose(from, dir, s, 0.0);
    let (fx, fz) = dir.vec_xz();
    let (rx, rz) = dir.right_xz();
    let mut shift = 0.0f64;
    for obs in parked {
        let dx = obs.x - base_x;
        let dz = obs.z - base_z;
        let along = dx * fx + dz * fz;
        let lat = dx * rx + dz * rz;
        if along.abs() < OVERTAKE_RANGE_M && lat > -0.6 && lat < 2.2 {
            let u = (1.0 - (along.abs() - 4.0).clamp(0.0, 11.0) / 11.0).clamp(0.0, 1.0);
            let smooth = u * u * (3.0 - 2.0 * u);
            shift = shift.min(-0.96 * smooth);
        }
    }
    shift
}
