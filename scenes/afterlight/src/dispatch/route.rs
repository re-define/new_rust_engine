//! Urban pedestrian sidewalk geometry, navigation states (`PedMode`), and junction routing.

use crate::traffic::{CROSSWALK_OFFSET_M, Dir, GRID_HALF, TrafficBoard, junction_xz};
use glam::{DVec3, Vec3};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    pub(super) a: [f32; 3],
    pub(super) b: [f32; 3],
}

/// Sidewalk elevation matching `streets.py` raised block paving (`0.066 + 0.19/2 = 0.161 m`).
pub(super) const SIDEWALK_Y: f64 = 0.161;
/// Outer sidewalk lane offset from street centerline (between `GuidePost` 5.62 m and trees 7.22 m).
pub(super) const OUTER_LANE_M: f64 = 6.50;
/// Inner storefront lane offset from street centerline (between trees 7.22 m and podiums 9.1 m).
pub(super) const INNER_LANE_M: f64 = 8.12;
/// Curbs sit at `±5.32 m`; pedestrians stop at `±6.25 m` while waiting for WALK signal.
pub(super) const CURB_WAIT_M: f64 = 6.25;

/// Current multi-block navigation & social state for an `UrbanPedestrian`.
#[derive(Clone, Copy, Debug)]
pub(super) enum PedMode {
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
        crosswalk_side: Dir,
        cross_dir: Dir,
        target_pos: DVec3,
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

pub(super) struct UrbanPedestrian {
    pub(super) board: Arc<TrafficBoard>,
    pub(super) mode: PedMode,
    pub(super) walk_speed: f32,
    pub(super) hurry_speed: f32,
    pub(super) is_jogger: bool,
    pub(super) rng_state: u64,
    pub(super) last_progress_pos: DVec3,
    pub(super) stuck_s: f32,
}

impl UrbanPedestrian {
    #[inline]
    pub(super) fn next_rand(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    #[inline]
    pub(super) fn rand_unit(&mut self) -> f64 {
        ((self.next_rand() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    /// World position on the sidewalk corner near junction `j`, offset along `dir` by
    /// `along_from_j` and laterally by `side * lane`.
    #[inline]
    pub(super) fn sidewalk_point(
        j: (i32, i32),
        dir: Dir,
        along_from_j: f64,
        side: i8,
        lane: f64,
    ) -> DVec3 {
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
    pub(super) fn advance_at_junction(&mut self, at: (i32, i32), dir: Dir, side: i8, lane: f64) {
        let (dx, dz) = dir.step_grid();
        let ahead = (at.0 + dx, at.1 + dz);
        let can_go_straight = ahead.0.abs() <= GRID_HALF && ahead.1.abs() <= GRID_HALF;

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
            let cross_dir = if side > 0 {
                dir.turn_left()
            } else {
                dir.turn_right()
            };
            let crosswalk_side = dir.opposite();
            let new_side = -side;
            let (next_dir, next_side) = if can_go_straight && self.rand_unit() < 0.45 {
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

    pub(super) fn begin_next_sidewalk(
        &mut self,
        at: (i32, i32),
        next_dir: Dir,
        next_side: i8,
        lane: f64,
    ) {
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
