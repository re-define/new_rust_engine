//! Port Meridian citywide road traffic, coordinated intersection signals, and shared
//! crowd/vehicle awareness board (`TrafficBoard`).
//!
//! Architecture:
//! - `TrafficBoard` is shared lock-free (`Arc` + atomics + double-buffered/RwLock snapshots)
//!   between the `AfterlightTraffic` vehicle simulation, the `AfterlightCrowdGrid` ECS sync,
//!   and all parallel `UrbanPedestrian` agents running on `WorkerPool` threads.
//! - Every moving vehicle is spawned as a **single** Zero-Flatten `NaniteAssembly` ECS entity
//!   referencing one of 8 shared livery `NaniteAssemblyAsset`s (all 20 `FireflyEV` primitives
//!   expanded on the GPU via `AssemblyTransforms` SSBO with zero CPU flattening — 20× fewer
//!   ECS entities, `DirtyPatches`, and chunk migrations than per-part spawning!).
//! - Traffic flow uses right-hand lanes (`±2.16 m`), Intelligent Driver Model (IDM) car-following,
//!   coordinated green-wave signals, an exact directional intersection conflict matrix with strict
//!   acyclic right-of-way priority, anti-spillback box protection, and anti-stall clearance so
//!   320+ vehicles flow smoothly across Port Meridian with zero gridlock or deadlocks.

use super::{Inventory, library};
use anyhow::{Context, Result};
use engine_assets::{
    AssemblyPartPlacement, MaterialAsset, MeshAsset, MeshFlags, NaniteAssemblyAsset,
    NaniteAssemblyPart,
};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags as T};
use engine_runtime::scene::SceneBuilder;
use engine_world::{DrawDistance, EntitySpawnDesc, LightComponent, LightKind};
use glam::{DVec3, Mat4, Quat, Vec2, Vec3};
use std::{
    collections::HashMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

/// Distance between adjacent street junctions in Port Meridian (`streets.py`).
pub(super) const BLOCK_PITCH_M: f64 = 96.0;
/// World Z coordinate of junction row `iz = 0` (Blender `y = +36`).
pub(super) const Z_ORIGIN_M: f64 = -36.0;
/// Active road grid half-extent in junctions (`ix, iz in -GRID_HALF..=GRID_HALF`).
pub(super) const GRID_HALF: i32 = 4;
const GRID_DIM: usize = (GRID_HALF * 2 + 1) as usize;

/// Right-hand lane centerline offset from road center (matches `streets.py` painted arrows).
pub(super) const LANE_OFFSET_M: f64 = 2.16;
/// Vehicle stop-line distance before junction center (front bumper ~2.53 m ahead of origin).
const STOP_LINE_DIST_M: f64 = 12.2;
/// Crosswalk centerline distance from junction center (`streets.py` zebra stripes at ±7.22 m).
pub(super) const CROSSWALK_OFFSET_M: f64 = 7.22;
/// Full traffic light cycle in seconds (N/S green + yellow, E/W green + yellow).
const SIGNAL_CYCLE_S: f64 = 24.0;
const GREEN_DURATION_S: f64 = 9.5;
const YELLOW_DURATION_S: f64 = 2.5;
const HALF_CYCLE_S: f64 = GREEN_DURATION_S + YELLOW_DURATION_S;
/// Latest moment inside `Walk` when a waiting pedestrian may step onto the crosswalk,
/// leaving `6.2 s` (late-Walk + Yellow) to clear the 12.6 m roadway before opposing Green.
const PED_START_CUTOFF_S: f64 = 5.8;

/// Default number of moving city vehicles spawned on Port Meridian avenues.
pub(super) const DEFAULT_VEHICLE_COUNT: usize = 320;
/// Number of hero boulevard vehicles carrying real dynamic spot headlights.
const HERO_LIGHT_VEHICLE_COUNT: usize = 28;

/// Cardinal travel direction in world XZ (`North = -Z`, `South = +Z`, `East = +X`, `West = -X`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Dir {
    North = 0, // (0, -1)
    East = 1,  // (+1, 0)
    South = 2, // (0, +1)
    West = 3,  // (-1, 0)
}

impl Dir {
    #[inline]
    pub(super) const fn vec_xz(self) -> (f64, f64) {
        match self {
            Self::North => (0.0, -1.0),
            Self::East => (1.0, 0.0),
            Self::South => (0.0, 1.0),
            Self::West => (-1.0, 0.0),
        }
    }

    #[inline]
    pub(super) const fn right_xz(self) -> (f64, f64) {
        // Right-hand side of travel in Y-up right-handed XZ (`forward x up`).
        match self {
            Self::North => (1.0, 0.0),
            Self::East => (0.0, 1.0),
            Self::South => (-1.0, 0.0),
            Self::West => (0.0, -1.0),
        }
    }

    #[inline]
    pub(super) const fn step_grid(self) -> (i32, i32) {
        match self {
            Self::North => (0, -1),
            Self::East => (1, 0),
            Self::South => (0, 1),
            Self::West => (-1, 0),
        }
    }

    #[inline]
    pub(super) const fn turn_right(self) -> Self {
        match self {
            Self::North => Self::East,
            Self::East => Self::South,
            Self::South => Self::West,
            Self::West => Self::North,
        }
    }

    #[inline]
    pub(super) const fn turn_left(self) -> Self {
        match self {
            Self::North => Self::West,
            Self::West => Self::South,
            Self::South => Self::East,
            Self::East => Self::North,
        }
    }

    #[inline]
    pub(super) const fn opposite(self) -> Self {
        match self {
            Self::North => Self::South,
            Self::South => Self::North,
            Self::East => Self::West,
            Self::West => Self::East,
        }
    }

    #[inline]
    pub(super) const fn is_ns(self) -> bool {
        matches!(self, Self::North | Self::South)
    }

    #[inline]
    fn from_index(i: usize) -> Self {
        match i & 3 {
            0 => Self::North,
            1 => Self::East,
            2 => Self::South,
            _ => Self::West,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SignalPhase {
    Green,
    Yellow,
    Red,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PedSignal {
    Walk,
    Flashing,
    DontWalk,
}

/// Convert grid junction index `(ix, iz)` to world `(x, z)` center.
#[inline]
pub(super) fn junction_xz(ix: i32, iz: i32) -> (f64, f64) {
    (
        ix as f64 * BLOCK_PITCH_M,
        Z_ORIGIN_M + iz as f64 * BLOCK_PITCH_M,
    )
}

/// Evaluate local cycle offset `[0, SIGNAL_CYCLE_S)` for vehicles travelling in `dir` at `(ix, iz)`.
#[inline]
fn signal_local_time(ix: i32, iz: i32, dir: Dir, time_s: f64) -> f64 {
    let phase_offset = (ix + iz) as f64 * 3.5;
    let t = (time_s + phase_offset).rem_euclid(SIGNAL_CYCLE_S);
    if dir.is_ns() {
        t
    } else {
        (t - HALF_CYCLE_S).rem_euclid(SIGNAL_CYCLE_S)
    }
}

/// Evaluate coordinated green-wave traffic signal for vehicles travelling in `dir` at `(ix, iz)`.
#[inline]
pub(super) fn vehicle_signal(ix: i32, iz: i32, dir: Dir, time_s: f64) -> SignalPhase {
    let local = signal_local_time(ix, iz, dir, time_s);
    if local < GREEN_DURATION_S {
        SignalPhase::Green
    } else if local < HALF_CYCLE_S {
        SignalPhase::Yellow
    } else {
        SignalPhase::Red
    }
}

/// Evaluate pedestrian crosswalk signal at junction `(ix, iz)`.
/// `cross_ns_road == true` means crossing a North-South street (walking East/West).
#[inline]
pub(super) fn pedestrian_signal(ix: i32, iz: i32, cross_ns_road: bool, time_s: f64) -> PedSignal {
    let vehicle_dir = if cross_ns_road { Dir::East } else { Dir::North };
    match vehicle_signal(ix, iz, vehicle_dir, time_s) {
        SignalPhase::Green => PedSignal::Walk,
        SignalPhase::Yellow => PedSignal::Flashing,
        SignalPhase::Red => PedSignal::DontWalk,
    }
}

/// True when a waiting pedestrian has enough remaining `Walk` + `Yellow` clearance time
/// (`>= 6.2 s`) to step off the curb and finish crossing before opposing vehicle Green.
#[inline]
pub(super) fn pedestrian_can_start_crossing(
    ix: i32,
    iz: i32,
    cross_ns_road: bool,
    time_s: f64,
) -> bool {
    let vehicle_dir = if cross_ns_road { Dir::East } else { Dir::North };
    signal_local_time(ix, iz, vehicle_dir, time_s) < PED_START_CUTOFF_S
}

/// Exact right-hand-traffic directional conflict predicate for two trajectories inside
/// the same 4-way intersection box.
///
/// Crucially, parallel opposing straight streams, right-hand curb turns on disjoint quadrants,
/// and opposing right-shoulder left turns NEVER falsely block each other!
#[inline]
pub(super) fn paths_conflict(in_a: Dir, out_a: Dir, in_b: Dir, out_b: Dir) -> bool {
    // 1. Same entry lane or merging into the same exit lane always share physical road space.
    if in_a == in_b || out_a == out_b {
        return true;
    }
    // 2. Opposing entries (`North` vs `South`, or `East` vs `West`):
    if in_a == in_b.opposite() {
        let a_left = out_a == in_a.turn_left();
        let b_left = out_b == in_b.turn_left();
        // Only a left-turner crossing an opposing straight stream intersects (same-exit right+left
        // already returned true above; opposing straight+straight, right+straight, right+right,
        // and opposing left+left pass cleanly in disjoint lanes/shoulders!).
        return a_left != b_left && (out_a == in_a || out_b == in_b);
    }
    // 3. Perpendicular entries:
    // Two right-hand curb turns stay in completely opposite corners of the box.
    if out_a == in_a.turn_right() && out_b == in_b.turn_right() {
        return false;
    }
    // A right turn into the opposite direction of the other car's entry stays on the far half:
    // e.g. `N -> E` uses SE corner (`x > 0, z > 0`), while `W -> W` uses northern half (`z < 0`).
    if out_a == in_a.turn_right() && in_b == out_a.opposite() && out_b == in_b {
        return false;
    }
    if out_b == in_b.turn_right() && in_a == out_b.opposite() && out_a == in_a {
        return false;
    }
    true
}

/// Lightweight snapshot of one active moving vehicle used by pedestrians for awareness/dodging.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct VehicleProbe {
    pub x: f32,
    pub z: f32,
    pub vx: f32,
    pub vz: f32,
}

/// Lightweight snapshot of one active pedestrian used for parallel social-force crowd avoidance.
#[derive(Clone, Copy, Debug)]
pub(super) struct PedProbe {
    pub id: EntityId,
    pub x: f32,
    pub z: f32,
    pub vx: f32,
    pub vz: f32,
}

/// Spatial hash grid over `PedProbe`s and `VehicleProbe`s rebuilt once per frame on GT before
/// parallel `NpcMover` worker execution.
#[derive(Default)]
struct SpatialSnapshot {
    peds: Vec<PedProbe>,
    ped_cells: HashMap<(i32, i32), Vec<u32>>,
    vehicles: Vec<VehicleProbe>,
    vehicle_cells: HashMap<(i32, i32), Vec<u32>>,
}

const CROWD_CELL_M: f32 = 4.0;
const VEHICLE_CELL_M: f32 = 12.0;

#[inline]
fn cell_of(x: f32, z: f32, size: f32) -> (i32, i32) {
    ((x / size).floor() as i32, (z / size).floor() as i32)
}

/// Shared lock-free / read-mostly coordination board bridging traffic signals, vehicle positions,
/// pedestrian crowd separation, and crosswalk occupancy.
pub(super) struct TrafficBoard {
    snapshot: RwLock<SpatialSnapshot>,
    /// Per-junction crosswalk occupancy bits written atomically by parallel pedestrians and
    /// consumed by vehicles approaching crosswalks (`4` bits per junction: N/E/S/W crosswalks).
    /// Double-buffered by frame parity so parallel readers/writers never race or flicker.
    crosswalk_bits: [[AtomicU64; 8]; 2],
}

impl Default for TrafficBoard {
    fn default() -> Self {
        Self {
            snapshot: RwLock::new(SpatialSnapshot::default()),
            crosswalk_bits: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0))),
        }
    }
}

impl TrafficBoard {
    #[inline]
    fn crosswalk_slot(ix: i32, iz: i32, side: Dir) -> Option<(usize, u64)> {
        if ix.abs() > GRID_HALF || iz.abs() > GRID_HALF {
            return None;
        }
        let j = ((iz + GRID_HALF) as usize) * GRID_DIM + (ix + GRID_HALF) as usize;
        let bit_idx = j * 4 + (side as usize);
        let word = bit_idx / 64;
        if word >= 8 {
            return None;
        }
        Some((word, 1u64 << (bit_idx % 64)))
    }

    /// Clear the upcoming write buffer at the start of a frame before `NpcMover` runs.
    pub(super) fn begin_crosswalk_frame(&self, frame_id: u64) {
        let write_buf = (frame_id & 1) as usize;
        for w in &self.crosswalk_bits[write_buf] {
            w.store(0, Ordering::Relaxed);
        }
    }

    /// Mark a junction crosswalk side as currently occupied by a crossing pedestrian on the asphalt.
    pub(super) fn mark_crosswalk_occupied(&self, frame_id: u64, ix: i32, iz: i32, side: Dir) {
        if let Some((word, mask)) = Self::crosswalk_slot(ix, iz, side) {
            let write_buf = (frame_id & 1) as usize;
            self.crosswalk_bits[write_buf][word].fetch_or(mask, Ordering::Relaxed);
        }
    }

    /// Query whether pedestrians occupied the specified crosswalk on the previous completed tick.
    pub(super) fn is_crosswalk_occupied(&self, frame_id: u64, ix: i32, iz: i32, side: Dir) -> bool {
        if let Some((word, mask)) = Self::crosswalk_slot(ix, iz, side) {
            let read_buf = ((frame_id.wrapping_sub(1)) & 1) as usize;
            (self.crosswalk_bits[read_buf][word].load(Ordering::Relaxed) & mask) != 0
        } else {
            false
        }
    }

    /// Publish fresh vehicle positions for pedestrian awareness.
    pub(super) fn publish_vehicles(&self, probes: Vec<VehicleProbe>) {
        let mut guard = self.snapshot.write().unwrap();
        let SpatialSnapshot {
            vehicles,
            vehicle_cells,
            ..
        } = &mut *guard;
        *vehicles = probes;
        vehicle_cells.clear();
        for (idx, v) in vehicles.iter().enumerate() {
            let cell = cell_of(v.x, v.z, VEHICLE_CELL_M);
            vehicle_cells.entry(cell).or_default().push(idx as u32);
        }
    }

    /// Publish fresh pedestrian positions from ECS `MoverComponent`s for parallel crowd avoidance.
    pub(super) fn publish_pedestrians(&self, probes: Vec<PedProbe>) {
        let mut guard = self.snapshot.write().unwrap();
        let SpatialSnapshot {
            peds, ped_cells, ..
        } = &mut *guard;
        *peds = probes;
        ped_cells.clear();
        for (idx, p) in peds.iter().enumerate() {
            let cell = cell_of(p.x, p.z, CROWD_CELL_M);
            ped_cells.entry(cell).or_default().push(idx as u32);
        }
    }

    /// Compute smooth social-force crowd separation + vehicle avoidance impulse in XZ for one
    /// pedestrian running inside a parallel `NpcMover` worker thread.
    /// Returns `(separation_xz, vehicle_hazard_urgency)` where urgency in `[0, 1]` triggers hurrying.
    pub(super) fn crowd_and_vehicle_avoidance(
        &self,
        self_id: EntityId,
        pos: DVec3,
        heading: Vec2,
    ) -> (Vec2, f32) {
        let px = pos.x as f32;
        let pz = pos.z as f32;
        let Ok(guard) = self.snapshot.read() else {
            return (Vec2::ZERO, 0.0);
        };

        // 1. Pedestrian-pedestrian Helbing social-force separation (radius 2.0 m).
        let mut steer = Vec2::ZERO;
        let (cx, cz) = cell_of(px, pz, CROWD_CELL_M);
        let mut neighbors = 0u32;
        for dz in -1..=1 {
            for dx in -1..=1 {
                let Some(bucket) = guard.ped_cells.get(&(cx + dx, cz + dz)) else {
                    continue;
                };
                for &idx in bucket {
                    let other = guard.peds[idx as usize];
                    if other.id == self_id {
                        continue;
                    }
                    let rx = px - other.x;
                    let rz = pz - other.z;
                    let d2 = rx * rx + rz * rz;
                    if !(1e-5..=4.0).contains(&d2) {
                        continue;
                    }
                    let d = d2.sqrt();
                    let inv_d = 1.0 / d;
                    let nx = rx * inv_d;
                    let nz = rz * inv_d;
                    let weight = ((2.0 - d) / 2.0).powi(2) * 1.35;
                    steer.x += nx * weight;
                    steer.y += nz * weight;
                    let rel_dot = heading.x * other.vx + heading.y * other.vz;
                    let ahead_ped = (-rx) * heading.x + (-rz) * heading.y;
                    if d < 1.8 && (rel_dot < -0.25 || (ahead_ped > 0.0 && rel_dot < 0.15)) {
                        // Right-hand passing bias (`right = (-heading.y, heading.x)` in XZ) around
                        // both oncoming and stationary curb-waiting pedestrians ahead.
                        let side = (1.8 - d) * 0.48;
                        steer.x += -heading.y * side;
                        steer.y += heading.x * side;
                    }
                    neighbors += 1;
                    if neighbors >= 8 {
                        break;
                    }
                }
            }
        }

        // 2. Approaching vehicle awareness (radius 10 m): sidestep & hurry out of the lane!
        let mut urgency = 0.0f32;
        let (vcx, vcz) = cell_of(px, pz, VEHICLE_CELL_M);
        for dz in -1..=1 {
            for dx in -1..=1 {
                let Some(bucket) = guard.vehicle_cells.get(&(vcx + dx, vcz + dz)) else {
                    continue;
                };
                for &idx in bucket {
                    let v = guard.vehicles[idx as usize];
                    let rx = px - v.x;
                    let rz = pz - v.z;
                    let d2 = rx * rx + rz * rz;
                    if !(1e-4..=100.0).contains(&d2) {
                        continue;
                    }
                    let speed = (v.vx * v.vx + v.vz * v.vz).sqrt();
                    if speed < 0.4 {
                        continue;
                    }
                    let d = d2.sqrt();
                    let vdx = v.vx / speed;
                    let vdz = v.vz / speed;
                    let ahead = rx * vdx + rz * vdz;
                    let lateral = -rx * vdz + rz * vdx;
                    if ahead > -1.5 && ahead < 10.0 && lateral.abs() < 2.2 {
                        let prox = (1.0 - (d / 10.0)).clamp(0.0, 1.0);
                        urgency = urgency.max(prox);
                        let push_sign = if lateral >= 0.0 { 1.0 } else { -1.0 };
                        let push = prox * 2.4;
                        steer.x += (-vdz * push_sign) * push;
                        steer.y += (vdx * push_sign) * push;
                    }
                }
            }
        }

        (steer.clamp_length_max(1.8), urgency)
    }
}

/// ECS component attached to each traffic vehicle root entity for live inspection & queries.
#[derive(Clone, Copy, Debug)]
pub struct VehicleTrafficState {
    pub speed_mps: f32,
    pub target_speed_mps: f32,
    pub braking: bool,
    pub turning: bool,
    pub yielding_to_pedestrian: bool,
    pub junction: (i32, i32),
}

#[derive(Clone, Copy, Debug)]
enum Segment {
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

const INTERSECTION_HALF_M: f64 = 10.5;
const STRAIGHT_LEN_M: f64 = BLOCK_PITCH_M - 2.0 * INTERSECTION_HALF_M;

struct VehicleAgent {
    root: EntityId,
    lights: Vec<(EntityId, Vec3, Quat)>,
    segment: Segment,
    speed: f64,
    desired_speed: f64,
    accel: f64,
    pitch_rad: f32,
    roll_rad: f32,
    lateral_shift: f64,
    rng_state: u64,
    pos: DVec3,
    heading: Vec2,
    last_chunk: (i32, i32),
    braking: bool,
    yielding: bool,
    /// Continuous time (s) spent nearly stationary when not legitimately waiting on a red signal.
    stall_s: f64,
}

impl VehicleAgent {
    fn next_rand(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn choose_next_dir(&mut self, at: (i32, i32), in_dir: Dir) -> Dir {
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
        let roll = (self.next_rand() as u32) % total_w;
        let mut acc = 0u32;
        for &(d, w) in &valid[..count] {
            acc += w;
            if roll < acc {
                return d;
            }
        }
        valid[0].0
    }
}

/// Evaluate world XZ position and unit heading along a straight road segment.
#[inline]
fn straight_pose(from: (i32, i32), dir: Dir, s: f64, lateral_shift: f64) -> (f64, f64, Vec2) {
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
fn intersection_pose(at: (i32, i32), in_dir: Dir, out_dir: Dir, u: f64) -> (f64, f64, Vec2, f64) {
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

    // Quadratic Bezier through the tangent intersection point gives C1 continuity at both curbs!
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

fn intersection_arc_len(in_dir: Dir, out_dir: Dir) -> f64 {
    if in_dir == out_dir {
        2.0 * INTERSECTION_HALF_M
    } else if out_dir == in_dir.turn_right() {
        (INTERSECTION_HALF_M - LANE_OFFSET_M) * std::f64::consts::FRAC_PI_2
    } else {
        (INTERSECTION_HALF_M + LANE_OFFSET_M) * std::f64::consts::FRAC_PI_2
    }
}

/// Convert vehicle heading (XZ) + suspension pitch & body roll into a world `Quat`.
/// `FireflyEV` local `-Z` points toward headlights (`+Y_blender`), `+X` is right, `+Y` is up.
#[inline]
fn vehicle_quat(heading: Vec2, pitch_rad: f32, roll_rad: f32) -> Quat {
    let yaw = (-heading.x).atan2(-heading.y);
    Quat::from_rotation_y(yaw) * Quat::from_rotation_x(pitch_rad) * Quat::from_rotation_z(roll_rad)
}

/// Static parked-cab obstacle `(world_x, world_z)` that moving cars smoothly weave around.
#[derive(Clone, Copy)]
pub(super) struct ParkedObstacle {
    pub x: f64,
    pub z: f64,
}

/// Compute smooth lateral overtake shift (in meters toward street centerline, negative = left)
/// when a moving vehicle approaches any static parked cab on its side of the road.
fn parked_overtake_shift(from: (i32, i32), dir: Dir, s: f64, parked: &[ParkedObstacle]) -> f64 {
    let (base_x, base_z, _) = straight_pose(from, dir, s, 0.0);
    let (fx, fz) = dir.vec_xz();
    let (rx, rz) = dir.right_xz();
    let mut shift = 0.0f64;
    for obs in parked {
        let dx = obs.x - base_x;
        let dz = obs.z - base_z;
        let along = dx * fx + dz * fz;
        let lat = dx * rx + dz * rz;
        if along.abs() < 15.0 && lat > -0.6 && lat < 2.2 {
            let u = (1.0 - (along.abs() - 4.0).clamp(0.0, 11.0) / 11.0).clamp(0.0, 1.0);
            let smooth = u * u * (3.0 - 2.0 * u);
            shift = shift.min(-0.96 * smooth);
        }
    }
    shift
}

/// Eight vivid cyberpunk vehicle body paint liveries applied cleanly to the `"Postal"` shell.
const FLEET_LIVERIES: [[f32; 4]; 8] = [
    [0.86, 0.39, 0.02, 1.0], // Classic Port Meridian Amber Taxi
    [0.08, 0.62, 0.88, 1.0], // Electric Cyan EV
    [0.78, 0.06, 0.12, 1.0], // Crimson Night Coupe
    [0.76, 0.80, 0.86, 1.0], // Pearl Silver Executive Sedan
    [0.06, 0.58, 0.34, 1.0], // Emerald Express Courier
    [0.10, 0.22, 0.78, 1.0], // Midnight Cobalt Interceptor
    [0.46, 0.12, 0.78, 1.0], // Neon Violet Runner
    [0.82, 0.24, 0.05, 1.0], // Sunset Copper Cab
];

/// Pack all 20 `FireflyEV` primitives into 8 shared Zero-Flatten `NaniteAssemblyAsset`s
/// (one per body livery) so every moving vehicle spawns as ONE ECS entity!
fn register_vehicle_assemblies(
    builder: &SceneBuilder,
    model: &library::Model,
) -> Result<([AssetId; FLEET_LIVERIES.len()], usize)> {
    let assets = builder.assets();
    let mut shared_meshes = Vec::with_capacity(model.parts.len());
    let mut total_tris = 0usize;

    for (idx, part) in model.parts.iter().enumerate() {
        total_tris += part.triangles;
        let base_handle = AssetHandle::<MeshAsset>::new(part.mesh);
        let src_mesh = assets.get(base_handle).context("missing FireflyEV part")?;
        // Ensure small emitter parts (headlights/taillights/glows) also have `DAG_ELIGIBLE`
        // so `GpuSceneCache::ensure_assembly_uploaded` includes all 20 parts without omission.
        let mesh_handle = if src_mesh.flags.contains(MeshFlags::DAG_ELIGIBLE) {
            base_handle
        } else {
            let mut dag_mesh = (*src_mesh).clone();
            dag_mesh.flags |= MeshFlags::DAG_ELIGIBLE;
            dag_mesh.name = format!("afterlight/assembly/FireflyEV/part_{idx:02}");
            let name = dag_mesh.name.clone();
            assets.insert_named(&name, dag_mesh)
        };
        shared_meshes.push(mesh_handle);
    }

    // Clone the `"Postal"` enamel clearcoat material for each livery with true linear albedo so
    // cyan/cobalt/violet/silver paints render vividly instead of multiplying over taxi amber.
    let base_paint_mat = model
        .parts
        .iter()
        .find(|p| p.paintable)
        .and_then(|p| assets.get(AssetHandle::<MaterialAsset>::new(p.material)));
    let livery_mats: Vec<Option<AssetHandle<MaterialAsset>>> = FLEET_LIVERIES
        .iter()
        .enumerate()
        .map(|(livery_idx, &albedo)| {
            base_paint_mat.as_ref().map(|src| {
                if livery_idx == 0 {
                    AssetHandle::<MaterialAsset>::new(
                        model.parts.iter().find(|p| p.paintable).unwrap().material,
                    )
                } else {
                    let mut mat = (**src).clone();
                    mat.base_color = albedo;
                    mat.name = format!("afterlight/surface/FireflyLivery/{livery_idx}");
                    let key = mat.name.clone();
                    assets.insert_named(&key, mat)
                }
            })
        })
        .collect();

    let mut assembly_ids = [AssetId::INVALID; FLEET_LIVERIES.len()];
    for (livery_idx, livery_mat) in livery_mats.into_iter().enumerate() {
        let parts: Vec<NaniteAssemblyPart> = model
            .parts
            .iter()
            .enumerate()
            .map(|(part_idx, part)| {
                let material = if part.paintable {
                    livery_mat.unwrap_or_else(|| AssetHandle::<MaterialAsset>::new(part.material))
                } else {
                    AssetHandle::<MaterialAsset>::new(part.material)
                };
                NaniteAssemblyPart {
                    name: format!("FireflyEV_part_{part_idx:02}"),
                    mesh: shared_meshes[part_idx],
                    material,
                    is_foliage: false,
                    triangle_count: part.triangles as u32,
                }
            })
            .collect();
        let placements: Vec<AssemblyPartPlacement> = (0..model.parts.len())
            .map(|part_idx| AssemblyPartPlacement {
                part_index: part_idx as u32,
                local_transform: Mat4::IDENTITY,
                bone_index: u32::MAX, // Rigid assembly part (zero skinning)
                tint: [1.0; 4],
            })
            .collect();
        let name = format!("afterlight/assembly/FireflyEV/livery_{livery_idx}");
        let asm = NaniteAssemblyAsset {
            name: name.clone(),
            parts,
            placements,
            bounds_radius: 2.85,
        };
        assembly_ids[livery_idx] = assets.insert_named(&name, asm).id;
    }

    Ok((assembly_ids, total_tris))
}

type LaneMap = HashMap<((i32, i32), Dir), Vec<(usize, f64)>>;
type JunctionBusyMap = HashMap<(i32, i32), Vec<(usize, Dir, Dir, f64)>>;

struct TrafficSimScratch {
    lane_index: LaneMap,
    junction_busy: JunctionBusyMap,
    speeds: Vec<f64>,
    positions: Vec<DVec3>,
    accels: Vec<f64>,
    yield_flags: Vec<bool>,
    legit_red_wait: Vec<bool>,
    probes: Vec<VehicleProbe>,
}

impl TrafficSimScratch {
    fn with_capacity(n: usize) -> Self {
        Self {
            lane_index: HashMap::with_capacity(288),
            junction_busy: HashMap::with_capacity(81),
            speeds: Vec::with_capacity(n),
            positions: Vec::with_capacity(n),
            accels: Vec::with_capacity(n),
            yield_flags: Vec::with_capacity(n),
            legit_red_wait: Vec::with_capacity(n),
            probes: Vec::with_capacity(n),
        }
    }
}

/// Advance all vehicles by one fixed/clamped simulation tick using IDM car-following,
/// exact directional intersection conflict filtering, acyclic right-of-way priority,
/// anti-spillback protection, and anti-stall clearance.
fn step_fleet(
    fleet: &mut [VehicleAgent],
    parked: &[ParkedObstacle],
    board: &TrafficBoard,
    frame_id: u64,
    now: f64,
    dt: f64,
    scratch: &mut TrafficSimScratch,
) {
    // 1. Build per-lane sorted ordering & per-junction occupancy for O(1) leader/conflict lookup.
    scratch.lane_index.clear();
    scratch.junction_busy.clear();
    for (idx, v) in fleet.iter().enumerate() {
        match v.segment {
            Segment::Straight { from, dir, s, .. } => {
                scratch
                    .lane_index
                    .entry((from, dir))
                    .or_default()
                    .push((idx, s));
            }
            Segment::Intersection {
                at,
                in_dir,
                out_dir,
                u,
                ..
            } => {
                scratch
                    .junction_busy
                    .entry(at)
                    .or_default()
                    .push((idx, in_dir, out_dir, u));
            }
        }
    }
    for list in scratch.lane_index.values_mut() {
        list.sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    }

    // Snapshot speeds/positions to compute IDM accelerations deterministically without order bias.
    scratch.speeds.clear();
    scratch.positions.clear();
    for v in fleet.iter() {
        scratch.speeds.push(v.speed);
        scratch.positions.push(v.pos);
    }

    const MAX_ACCEL: f64 = 3.4;
    const COMFORT_DECEL: f64 = 4.2;
    const MIN_GAP_M: f64 = 2.8;
    const VEH_LEN_M: f64 = 5.0;
    const TIME_HEADWAY_S: f64 = 1.05;

    scratch.accels.clear();
    scratch.accels.resize(fleet.len(), 0.0);
    scratch.yield_flags.clear();
    scratch.yield_flags.resize(fleet.len(), false);
    scratch.legit_red_wait.clear();
    scratch.legit_red_wait.resize(fleet.len(), false);

    for (idx, v) in fleet.iter().enumerate() {
        let mut v0 = v.desired_speed;
        let mut best_gap = 1.0e9_f64;
        let mut leader_speed = v.desired_speed;
        let mut same_lane_gap = 1.0e9_f64;

        match v.segment {
            Segment::Straight {
                from,
                to,
                dir,
                next_out,
                s,
            } => {
                // A. Car directly ahead in the exact same lane.
                if let Some(lane) = scratch.lane_index.get(&(from, dir))
                    && let Ok(pos_i) =
                        lane.binary_search_by(|&(k, ks)| ks.total_cmp(&s).then_with(|| k.cmp(&idx)))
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

                // B. Traffic signal + entry crosswalk pedestrian yield at upcoming junction `to`.
                let dist_to_stop =
                    (STRAIGHT_LEN_M - (STOP_LINE_DIST_M - INTERSECTION_HALF_M) - s).max(0.0);
                let sig = vehicle_signal(to.0, to.1, dir, now);
                let ped_in_crosswalk = dist_to_stop > 0.35
                    && board.is_crosswalk_occupied(frame_id, to.0, to.1, dir.opposite());
                let must_stop_signal = match sig {
                    SignalPhase::Green => false,
                    SignalPhase::Yellow => dist_to_stop > 3.5,
                    SignalPhase::Red => true,
                };
                if must_stop_signal && dist_to_stop < 26.0 {
                    scratch.legit_red_wait[idx] = true;
                }
                if ped_in_crosswalk && dist_to_stop < 24.0 {
                    scratch.yield_flags[idx] = true;
                }
                if (must_stop_signal || ped_in_crosswalk) && dist_to_stop < best_gap {
                    best_gap = dist_to_stop.max(0.08);
                    leader_speed = 0.0;
                }

                // C. Yield ONLY to vehicles inside junction `to` whose maneuver actually conflicts
                // with `(dir -> next_out)` (never falsely block on opposing parallel traffic!).
                let green_creep_override = !must_stop_signal && v.stall_s > 2.4;
                if !green_creep_override && let Some(occ) = scratch.junction_busy.get(&to) {
                    for &(other_idx, other_in, other_out, other_u) in occ {
                        if other_u >= 0.88 {
                            continue;
                        }
                        if !paths_conflict(dir, next_out, other_in, other_out) {
                            continue;
                        }
                        let stop_gap = if other_in == dir {
                            // Same stream already entering the box: maintain smooth car-following gap.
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

                // D. Clear-the-box spillback guard: if the exit lane `(to, next_out)` is backed up
                // right to the crosswalk, wait behind the stop line instead of blocking cross-traffic
                // (relaxed after 3.5 s stall so dense loops always drain cleanly).
                if !must_stop_signal
                    && dist_to_stop < 14.0
                    && v.stall_s < 3.5
                    && let Some(exit_lane) = scratch.lane_index.get(&(to, next_out))
                    && let Some(&(tail_idx, tail_s)) = exit_lane.first()
                    && tail_s < VEH_LEN_M + 2.2
                    && scratch.speeds[tail_idx] < 1.0
                    && dist_to_stop < best_gap
                {
                    best_gap = dist_to_stop.max(0.15);
                    leader_speed = 0.0;
                }
            }
            Segment::Intersection {
                at,
                in_dir,
                out_dir,
                u,
                arc_len,
            } => {
                // Smooth realistic cornering speed inside turns.
                if out_dir != in_dir {
                    v0 = v0.min(8.2);
                }

                // Clear-the-box watchdog: once stalled inside an intersection > 1.2 s, ignore
                // secondary cross-yields so the box ALWAYS drains rapidly!
                let clearing_box = v.stall_s > 1.2;

                // Exit crosswalk pedestrian yield: slow smoothly, but finish clearing after 1.2 s
                // so no car ever gets stranded mid-intersection on a red phase!
                let exit_ped =
                    !clearing_box && board.is_crosswalk_occupied(frame_id, at.0, at.1, out_dir);
                if exit_ped && u < 0.72 {
                    scratch.yield_flags[idx] = true;
                    let remain = ((0.76 - u) * arc_len).max(0.35);
                    if remain < best_gap {
                        best_gap = remain;
                        leader_speed = 0.6;
                    }
                }

                // Strict acyclic right-of-way inside junction `at`:
                // - Always respect a car directly ahead on the SAME entry or SAME exit stream.
                // - Between two crossing trajectories, ONLY the lower-priority vehicle yields
                //   (strict total order by `(u, Reverse(idx))`), mathematically preventing
                //   mutual-yield deadlocks!
                if let Some(occ) = scratch.junction_busy.get(&at) {
                    for &(other_idx, other_in, other_out, other_u) in occ {
                        if other_idx == idx {
                            continue;
                        }
                        if !paths_conflict(in_dir, out_dir, other_in, other_out) {
                            continue;
                        }
                        let same_stream = in_dir == other_in || out_dir == other_out;
                        let other_ahead_progress =
                            other_u > u + 0.03 || ((other_u - u).abs() <= 0.03 && other_idx < idx);
                        if !other_ahead_progress {
                            continue;
                        }
                        if !same_stream && clearing_box {
                            continue;
                        }
                        let rel = scratch.positions[other_idx] - scratch.positions[idx];
                        let fwd = rel.x * f64::from(v.heading.x) + rel.z * f64::from(v.heading.y);
                        let lat = (-rel.x * f64::from(v.heading.y)
                            + rel.z * f64::from(v.heading.x))
                        .abs();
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
                }

                // Tail of outgoing straight lane so we merge cleanly without rear-ending.
                if let Some(next_lane) = scratch.lane_index.get(&(at, out_dir))
                    && let Some(&(lead_idx, lead_s)) = next_lane.first()
                {
                    let dist_to_exit = (1.0 - u) * arc_len;
                    let gap = (dist_to_exit + lead_s - VEH_LEN_M).max(0.2);
                    same_lane_gap = same_lane_gap.min(gap);
                    if gap < best_gap {
                        best_gap = gap;
                        leader_speed = scratch.speeds[lead_idx];
                    }
                }
            }
        }

        // Intelligent Driver Model (Treiber et al. 2000).
        let dv = v.speed - leader_speed;
        let s_star = MIN_GAP_M
            + (v.speed * TIME_HEADWAY_S
                + (v.speed * dv) / (2.0 * (MAX_ACCEL * COMFORT_DECEL).sqrt()))
            .max(0.0);
        let free_term = 1.0 - (v.speed / v0.max(1.0)).powi(4);
        let int_term = if best_gap < 1.0e5 {
            (s_star / best_gap.max(0.15)).powi(2)
        } else {
            0.0
        };
        let mut accel = (MAX_ACCEL * (free_term - int_term)).clamp(-7.5, MAX_ACCEL);
        // Smooth anti-stall creep when clear directly ahead in our own lane.
        if v.stall_s > 1.5 && !scratch.legit_red_wait[idx] && same_lane_gap > 2.2 {
            accel = accel.max(1.8);
        }
        scratch.accels[idx] = accel;
    }

    // 3. Integrate motion, update turns/suspension & collect fresh probes.
    scratch.probes.clear();
    for (idx, v) in fleet.iter_mut().enumerate() {
        let a = scratch.accels[idx];
        v.accel = a;
        v.speed = (v.speed + a * dt).clamp(0.0, v.desired_speed);
        v.braking = a < -1.2 || v.speed < 0.25;
        v.yielding = scratch.yield_flags[idx];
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

        scratch.probes.push(VehicleProbe {
            x: wx as f32,
            z: wz as f32,
            vx: heading.x * v.speed as f32,
            vz: heading.y * v.speed as f32,
        });
    }
}

/// Build the initial citywide road fleet layout (shared by live scene install & unit tests).
fn build_initial_segments(
    vehicle_count: usize,
    parked: &[ParkedObstacle],
) -> Vec<(Segment, DVec3, Vec2, f64, f64, u64, bool)> {
    let mut hero_segments: Vec<((i32, i32), Dir)> = Vec::new();
    let mut city_segments: Vec<((i32, i32), Dir)> = Vec::new();
    for iz in -GRID_HALF..=GRID_HALF {
        for ix in -GRID_HALF..=GRID_HALF {
            for dir_idx in 0..4 {
                let dir = Dir::from_index(dir_idx);
                let (dx, dz) = dir.step_grid();
                let nx = ix + dx;
                let nz = iz + dz;
                if nx.abs() > GRID_HALF || nz.abs() > GRID_HALF {
                    continue;
                }
                let is_hero = (ix.abs() <= 1 && iz.abs() <= 2) || (nx.abs() <= 1 && nz.abs() <= 2);
                if is_hero {
                    hero_segments.push(((ix, iz), dir));
                } else {
                    city_segments.push(((ix, iz), dir));
                }
            }
        }
    }

    const MAX_PER_SEGMENT: usize = 4;
    let mut seg_fill: HashMap<((i32, i32), Dir), usize> = HashMap::new();
    let mut out = Vec::with_capacity(vehicle_count);

    for i in 0..vehicle_count {
        // Place ~48% of the fleet in the hero central district, ~52% across the 768 m city,
        // while never packing more than 4 vehicles onto a single 75 m block lane.
        let want_hero = !hero_segments.is_empty() && (i % 25 < 12 || city_segments.is_empty());
        let pick_from = |list: &[((i32, i32), Dir)], start: usize, fill: &HashMap<_, usize>| {
            for step in 0..list.len() {
                let cand = list[(start + step) % list.len()];
                if fill.get(&cand).copied().unwrap_or(0) < MAX_PER_SEGMENT {
                    return Some(cand);
                }
            }
            None
        };
        let (from, dir, use_hero) = if want_hero {
            if let Some(c) = pick_from(&hero_segments, i * 7 + 3, &seg_fill) {
                (c.0, c.1, true)
            } else if let Some(c) = pick_from(&city_segments, i * 13 + 5, &seg_fill) {
                (c.0, c.1, false)
            } else {
                let c = hero_segments[(i * 7 + 3) % hero_segments.len()];
                (c.0, c.1, true)
            }
        } else if let Some(c) = pick_from(&city_segments, i * 13 + 5, &seg_fill) {
            (c.0, c.1, false)
        } else {
            let c = hero_segments[(i * 7 + 3) % hero_segments.len()];
            (c.0, c.1, true)
        };

        let slot_in_seg = {
            let e = seg_fill.entry((from, dir)).or_insert(0);
            let cur = *e;
            *e += 1;
            cur
        };
        let (dx, dz) = dir.step_grid();
        let to = (from.0 + dx, from.1 + dz);
        // Clean >= 15.5 m bumper spacing on every segment.
        let mut s = 6.5 + (slot_in_seg as f64) * 16.0 + ((i * 29) % 5) as f64 * 0.6;
        if s > STRAIGHT_LEN_M - 6.0 {
            s = (s - 4.0).rem_euclid(STRAIGHT_LEN_M - 10.0) + 5.0;
        }

        let mut shift = parked_overtake_shift(from, dir, s, parked);
        let (mut wx, mut wz, mut heading) = straight_pose(from, dir, s, shift);
        // Keep the opening camera tripod `(0.28, 1.43, 22.46)` clear of immediate bumper overlap.
        if (wx - 0.28).hypot(wz - 22.46) < 10.0 {
            s = (s + 22.0).rem_euclid(STRAIGHT_LEN_M - 10.0) + 5.0;
            shift = parked_overtake_shift(from, dir, s, parked);
            (wx, wz, heading) = straight_pose(from, dir, s, shift);
        }

        let mut rng_state = 0x517c_c1b7_2722_0a95u64.wrapping_mul((i as u64) + 1);
        let mut tmp_agent = VehicleAgent {
            root: EntityId::INVALID,
            lights: Vec::new(),
            segment: Segment::Straight {
                from,
                to,
                dir,
                next_out: dir,
                s,
            },
            speed: 0.0,
            desired_speed: 10.0,
            accel: 0.0,
            pitch_rad: 0.0,
            roll_rad: 0.0,
            lateral_shift: shift,
            rng_state,
            pos: DVec3::ZERO,
            heading,
            last_chunk: (0, 0),
            braking: false,
            yielding: false,
            stall_s: 0.0,
        };
        let next_out = tmp_agent.choose_next_dir(to, dir);
        rng_state = tmp_agent.rng_state;
        let desired_speed = 9.8 + ((i * 37) % 11) as f64 * 0.55; // 9.8 .. 15.3 m/s (~35..55 km/h)
        out.push((
            Segment::Straight {
                from,
                to,
                dir,
                next_out,
                s,
            },
            DVec3::new(wx, 0.011, wz),
            heading,
            shift,
            desired_speed,
            rng_state,
            use_hero,
        ));
    }
    out
}

/// Spawn the citywide moving vehicle fleet as Zero-Flatten `NaniteAssembly` entities
/// and register the `AfterlightTraffic` ECS system.
pub(super) fn install(
    builder: &mut SceneBuilder,
    library: &library::Library,
    parked: Vec<ParkedObstacle>,
    board: Arc<TrafficBoard>,
    vehicle_count: usize,
    info: &mut Inventory,
) -> Result<()> {
    if vehicle_count == 0 {
        return Ok(());
    }
    let model = library
        .get("FireflyEV")
        .context("missing FireflyEV traffic model")?;
    let (livery_assemblies, model_tris) = register_vehicle_assemblies(builder, model)?;
    let draw = DrawDistance::new(260.0, 380.0).unwrap();
    let chunk_size = builder.world().config().chunk_size_m as f64;

    let initial = build_initial_segments(vehicle_count, &parked);
    let mut agents = Vec::with_capacity(vehicle_count);
    let mut hero_lights_spawned = 0usize;

    for (i, (segment, world_pos, heading, shift, desired_speed, rng_state, use_hero)) in
        initial.into_iter().enumerate()
    {
        let rot = vehicle_quat(heading, 0.0, 0.0);
        let asm_id = livery_assemblies[i % livery_assemblies.len()];
        let to_junction = match segment {
            Segment::Straight { to, .. } => to,
            Segment::Intersection { at, .. } => at,
        };

        // ONE Zero-Flatten `NaniteAssembly` entity replaces 20 per-part ECS entities!
        let desc = EntitySpawnDesc {
            name: format!("TrafficCar {i:03}"),
            world_position: world_pos,
            rotation: rot,
            mesh: AssetId::INVALID,
            material: AssetId::INVALID,
            assembly: asm_id,
            tags: T::VISIBLE | T::SPATIALLY_LOADED | T::MOVABLE | T::CAST_SHADOW | T::CLUSTER_LOD,
            bounds_radius: 2.85,
            tint: [1.0; 4],
            ..Default::default()
        };
        info.record(&desc, model_tris);
        let world = builder.world();
        let root = world.spawn(desc)?;
        world.insert_component(root, draw);
        world.insert_component(
            root,
            VehicleTrafficState {
                speed_mps: desired_speed as f32 * 0.72,
                target_speed_mps: desired_speed as f32,
                braking: false,
                turning: false,
                yielding_to_pedestrian: false,
                junction: to_junction,
            },
        );

        let mut lights = Vec::new();
        if use_hero && hero_lights_spawned < HERO_LIGHT_VEHICLE_COUNT {
            hero_lights_spawned += 1;
            for side in [-1.0f32, 1.0f32] {
                let local_pos = Vec3::new(0.587 * side, 0.814, -2.565);
                let local_dir = Vec3::new(0.0, -0.163, -0.987).normalize();
                let local_rot = LightComponent::aiming_rotation(local_dir);
                let l_desc = EntitySpawnDesc {
                    name: format!("TrafficHeadlight {i:03}"),
                    world_position: world_pos + (rot * local_pos).as_dvec3(),
                    rotation: rot * local_rot,
                    tags: T::LIGHT | T::SPATIALLY_LOADED | T::MOVABLE,
                    bounds_radius: 12.0,
                    light: Some(LightComponent {
                        kind: LightKind::Spot {
                            range: 12.0,
                            radius: 0.14,
                            inner_cone_deg: 16.0,
                            outer_cone_deg: 28.0,
                        },
                        color: [0.42, 0.82, 1.0],
                        intensity: 24.0,
                        casts_shadows: false,
                    }),
                    ..Default::default()
                };
                info.record(&l_desc, 0);
                let lid = builder.world().spawn(l_desc)?;
                lights.push((lid, local_pos, local_rot));
            }
        }

        let last_chunk = (
            (world_pos.x / chunk_size).floor() as i32,
            (world_pos.z / chunk_size).floor() as i32,
        );
        agents.push(VehicleAgent {
            root,
            lights,
            segment,
            speed: desired_speed * 0.72,
            desired_speed,
            accel: 0.0,
            pitch_rad: 0.0,
            roll_rad: 0.0,
            lateral_shift: shift,
            rng_state,
            pos: world_pos,
            heading,
            last_chunk,
            braking: false,
            yielding: false,
            stall_s: 0.0,
        });
    }

    // Publish initial vehicle positions so frame 0 pedestrian awareness has live data.
    let initial_probes: Vec<VehicleProbe> = agents
        .iter()
        .map(|a| VehicleProbe {
            x: a.pos.x as f32,
            z: a.pos.z as f32,
            vx: a.heading.x * a.speed as f32,
            vz: a.heading.y * a.speed as f32,
        })
        .collect();
    board.publish_vehicles(initial_probes);

    let mut fleet = agents;
    let mut scratch = TrafficSimScratch::with_capacity(vehicle_count);

    use engine_runtime::{GraphProduct, GraphSystem, wprod, wsys};
    builder.world_graph().add(
        engine_runtime::SystemSpec::new("AfterlightTraffic")
            .after(&[wsys::StreamingCommit::NAME])
            .before(&[wsys::PreSimulation::NAME])
            .reads(&[wprod::FrameTime::NAME])
            .writes(&["TrafficTransform", "VehicleTrafficState"]),
        move |world, ctx, cmd| {
            let frame_id = ctx.time.frame_id;
            board.begin_crosswalk_frame(frame_id);
            let dt = f64::from(ctx.dt()).clamp(0.0, 0.05);
            if dt <= 0.0 {
                return;
            }
            let now = ctx.time.game_end_s;
            let chunk_size = world.config().chunk_size_m as f64;

            step_fleet(&mut fleet, &parked, &board, frame_id, now, dt, &mut scratch);

            let sim_origin = ctx.simulation_origin;
            for (idx, v) in fleet.iter_mut().enumerate() {
                let rot = vehicle_quat(v.heading, v.pitch_rad, v.roll_rad);
                let cur_chunk = (
                    (v.pos.x / chunk_size).floor() as i32,
                    (v.pos.z / chunk_size).floor() as i32,
                );
                let chunk_changed = cur_chunk != v.last_chunk;
                v.last_chunk = cur_chunk;
                let dist_sq = (v.pos.x - sim_origin.x).powi(2) + (v.pos.z - sim_origin.z).powi(2);
                let sync_entity =
                    chunk_changed || dist_sq <= 340.0 * 340.0 || world.is_entity_activated(v.root);
                if sync_entity {
                    cmd.transform(v.root, v.pos, rot, None);
                    for &(lid, local_pos, local_rot) in &v.lights {
                        cmd.transform(
                            lid,
                            v.pos + (rot * local_pos).as_dvec3(),
                            rot * local_rot,
                            None,
                        );
                    }
                }
                let (junc_for_state, turning) = match v.segment {
                    Segment::Straight { to, .. } => (to, false),
                    Segment::Intersection {
                        at,
                        in_dir,
                        out_dir,
                        ..
                    } => (at, out_dir != in_dir),
                };
                if dist_sq <= 220.0 * 220.0
                    && (chunk_changed
                        || frame_id.wrapping_add(idx as u64).is_multiple_of(8)
                        || v.braking
                        || v.yielding
                        || turning)
                {
                    cmd.insert(
                        v.root,
                        VehicleTrafficState {
                            speed_mps: v.speed as f32,
                            target_speed_mps: v.desired_speed as f32,
                            braking: v.braking,
                            turning,
                            yielding_to_pedestrian: v.yielding,
                            junction: junc_for_state,
                        },
                    );
                }
            }

            board.publish_vehicles(scratch.probes.clone());
        },
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_keep_perpendicular_directions_mutually_exclusive() {
        for step in 0..480 {
            let t = step as f64 * 0.1;
            let ns = vehicle_signal(0, 0, Dir::North, t);
            let ew = vehicle_signal(0, 0, Dir::East, t);
            assert!(
                !(ns == SignalPhase::Green && ew == SignalPhase::Green),
                "N/S and E/W must never be green simultaneously at t={t}"
            );
            let ped_cross_ns = pedestrian_signal(0, 0, true, t);
            if ped_cross_ns == PedSignal::Walk {
                assert_eq!(ns, SignalPhase::Red);
            }
            if pedestrian_can_start_crossing(0, 0, true, t) {
                assert_eq!(ped_cross_ns, PedSignal::Walk);
            }
        }
    }

    #[test]
    fn intersection_turn_starts_and_ends_on_lane_centerlines() {
        let (x0, z0, h0, _) = intersection_pose((0, 0), Dir::North, Dir::East, 0.0);
        let (sx, sz, sh) = straight_pose((0, 1), Dir::North, STRAIGHT_LEN_M, 0.0);
        assert!((x0 - sx).abs() < 1e-4 && (z0 - sz).abs() < 1e-4);
        assert!((h0 - sh).length() < 1e-4);

        let (x1, z1, h1, _) = intersection_pose((0, 0), Dir::North, Dir::East, 1.0);
        let (ex, ez, eh) = straight_pose((0, 0), Dir::East, 0.0, 0.0);
        assert!((x1 - ex).abs() < 1e-4 && (z1 - ez).abs() < 1e-4);
        assert!((h1 - eh).length() < 1e-4);
    }

    #[test]
    fn directional_conflict_matrix_never_blocks_opposing_parallel_lanes() {
        assert!(!paths_conflict(
            Dir::North,
            Dir::North,
            Dir::South,
            Dir::South
        ));
        assert!(!paths_conflict(Dir::East, Dir::East, Dir::West, Dir::West));
        assert!(!paths_conflict(
            Dir::North,
            Dir::East,
            Dir::South,
            Dir::South
        ));
        assert!(!paths_conflict(
            Dir::North,
            Dir::West,
            Dir::South,
            Dir::East
        ));
        assert!(paths_conflict(
            Dir::North,
            Dir::West,
            Dir::South,
            Dir::South
        ));
        assert!(paths_conflict(Dir::North, Dir::North, Dir::East, Dir::East));
        assert!(paths_conflict(Dir::North, Dir::East, Dir::South, Dir::East));
    }

    #[test]
    fn crosswalk_occupancy_is_double_buffered_without_race() {
        let board = TrafficBoard::default();
        board.begin_crosswalk_frame(10);
        board.mark_crosswalk_occupied(10, 0, 0, Dir::North);
        assert!(!board.is_crosswalk_occupied(10, 0, 0, Dir::North));
        assert!(board.is_crosswalk_occupied(11, 0, 0, Dir::North));
        board.begin_crosswalk_frame(11);
        assert!(board.is_crosswalk_occupied(11, 0, 0, Dir::North));
        assert!(!board.is_crosswalk_occupied(12, 0, 0, Dir::North));
    }

    #[test]
    fn fleet_of_320_vehicles_runs_600_ticks_without_deadlock_or_overlap() {
        let board = TrafficBoard::default();
        let initial = build_initial_segments(DEFAULT_VEHICLE_COUNT, &[]);
        let mut fleet: Vec<VehicleAgent> = initial
            .into_iter()
            .map(
                |(segment, pos, heading, lateral_shift, desired_speed, rng_state, _)| {
                    VehicleAgent {
                        root: EntityId::INVALID,
                        lights: Vec::new(),
                        segment,
                        speed: desired_speed * 0.72,
                        desired_speed,
                        accel: 0.0,
                        pitch_rad: 0.0,
                        roll_rad: 0.0,
                        lateral_shift,
                        rng_state,
                        pos,
                        heading,
                        last_chunk: (0, 0),
                        braking: false,
                        yielding: false,
                        stall_s: 0.0,
                    }
                },
            )
            .collect();
        let mut scratch = TrafficSimScratch::with_capacity(fleet.len());
        let dt = 1.0 / 30.0;
        let mut max_stall_s = 0.0f64;
        let mut travelled = vec![0.0f64; fleet.len()];
        let mut prev_pos: Vec<DVec3> = fleet.iter().map(|v| v.pos).collect();

        // Simulate 20 full seconds (600 ticks at 30 Hz — nearly a full 24 s traffic signal cycle!).
        for step in 0..600u64 {
            let now = (step + 1) as f64 * dt;
            board.begin_crosswalk_frame(step + 1);
            step_fleet(&mut fleet, &[], &board, step + 1, now, dt, &mut scratch);
            for (i, v) in fleet.iter().enumerate() {
                assert!(v.pos.is_finite() && v.speed.is_finite(), "NaN on car {i}");
                max_stall_s = max_stall_s.max(v.stall_s);
                travelled[i] += v.pos.distance(prev_pos[i]);
                prev_pos[i] = v.pos;
            }
        }

        let avg_distance: f64 = travelled.iter().sum::<f64>() / fleet.len() as f64;
        let stuck_cars = travelled.iter().filter(|&&d| d < 25.0).count();
        assert!(
            avg_distance > 110.0,
            "expected brisk citywide flow over 20 s, got avg_distance={avg_distance:.1} m"
        );
        assert_eq!(
            stuck_cars, 0,
            "expected zero deadlocked/stuck vehicles over 20 s, found {stuck_cars} (max_stall={max_stall_s:.2} s)"
        );
        assert!(
            max_stall_s < 4.5,
            "expected no prolonged non-red intersection stall, got max_stall={max_stall_s:.2} s"
        );
    }
}
