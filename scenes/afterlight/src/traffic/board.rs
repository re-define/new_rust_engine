//! Spatial snapshots for parallel readers and double-buffered crosswalk occupancy.

use super::{Dir, GRID_DIM, GRID_HALF, sim::VehicleAgent};
use engine_sim::authoring::EntityId;
use glam::{DVec3, Vec2};
use std::collections::HashMap;
use std::sync::{
    RwLock,
    atomic::{AtomicU64, Ordering},
};

/// Lightweight snapshot of one active moving vehicle used by pedestrians for awareness/dodging.
struct VehicleProbe {
    x: f32,
    z: f32,
    vx: f32,
    vz: f32,
}

/// Lightweight snapshot of one pedestrian (including stationary bystanders) used for parallel social-force crowd avoidance.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PedProbe {
    pub id: EntityId,
    pub x: f32,
    pub z: f32,
    pub vx: f32,
    pub vz: f32,
}

/// Cell keys live for a single publication. Dense buckets retain capacity
/// as the city moves, without keeping a map entry for every cell ever visited.
struct ProbeGrid<T> {
    cells: HashMap<(i32, i32), usize>,
    buckets: Vec<Vec<T>>,
}

impl<T> Default for ProbeGrid<T> {
    fn default() -> Self {
        Self {
            cells: HashMap::new(),
            buckets: Vec::new(),
        }
    }
}

impl<T> ProbeGrid<T> {
    fn rebuild(&mut self, probes: impl IntoIterator<Item = T>, cell_of: impl Fn(&T) -> (i32, i32)) {
        self.cells.clear();
        for probe in probes {
            let next = self.cells.len();
            let index = *self.cells.entry(cell_of(&probe)).or_insert_with(|| {
                if next == self.buckets.len() {
                    self.buckets.push(Vec::new());
                } else {
                    self.buckets[next].clear();
                }
                next
            });
            self.buckets[index].push(probe);
        }
    }

    fn bucket(&self, cell: (i32, i32)) -> &[T] {
        self.cells
            .get(&cell)
            .map_or(&[], |&i| self.buckets[i].as_slice())
    }
}

#[derive(Default)]
struct SpatialSnapshot {
    peds: ProbeGrid<PedProbe>,
    vehicles: ProbeGrid<VehicleProbe>,
}

const CROSSWALK_WORDS: usize = (GRID_DIM * GRID_DIM * 4).div_ceil(64);
const CROWD_CELL_M: f32 = 4.0;
const VEHICLE_CELL_M: f32 = 12.0;

#[inline]
fn cell_of(x: f32, z: f32, size: f32) -> (i32, i32) {
    ((x / size).floor() as i32, (z / size).floor() as i32)
}

/// Shared read-mostly coordination board bridging traffic signals, vehicle positions,
/// pedestrian crowd separation, and crosswalk occupancy.
pub(crate) struct TrafficBoard {
    snapshot: RwLock<SpatialSnapshot>,
    /// Per-junction crosswalk occupancy bits written atomically by parallel pedestrians and
    /// consumed by vehicles approaching crosswalks (`4` bits per junction: N/E/S/W crosswalks).
    /// Double-buffered by frame parity so parallel readers/writers never race or flicker.
    crosswalk_bits: [[AtomicU64; CROSSWALK_WORDS]; 2],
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
        if !(-GRID_HALF..=GRID_HALF).contains(&ix) || !(-GRID_HALF..=GRID_HALF).contains(&iz) {
            return None;
        }
        let j = ((iz + GRID_HALF) as usize) * GRID_DIM + (ix + GRID_HALF) as usize;
        let bit_idx = j * 4 + (side as usize);
        let word = bit_idx / 64;
        Some((word, 1u64 << (bit_idx % 64)))
    }

    /// Clear the upcoming write buffer at the start of a frame before `NpcMover` runs.
    pub(crate) fn begin_crosswalk_frame(&self, frame_id: u64) {
        let write_buf = (frame_id & 1) as usize;
        for w in &self.crosswalk_bits[write_buf] {
            w.store(0, Ordering::Relaxed);
        }
    }

    /// Mark a junction crosswalk side as currently occupied by a crossing pedestrian on the asphalt.
    pub(crate) fn mark_crosswalk_occupied(&self, frame_id: u64, ix: i32, iz: i32, side: Dir) {
        if let Some((word, mask)) = Self::crosswalk_slot(ix, iz, side) {
            let write_buf = (frame_id & 1) as usize;
            self.crosswalk_bits[write_buf][word].fetch_or(mask, Ordering::Relaxed);
        }
    }

    /// Query whether pedestrians occupied the specified crosswalk on the previous completed tick.
    pub(crate) fn is_crosswalk_occupied(&self, frame_id: u64, ix: i32, iz: i32, side: Dir) -> bool {
        if let Some((word, mask)) = Self::crosswalk_slot(ix, iz, side) {
            let read_buf = ((frame_id.wrapping_sub(1)) & 1) as usize;
            (self.crosswalk_bits[read_buf][word].load(Ordering::Relaxed) & mask) != 0
        } else {
            false
        }
    }

    pub(super) fn publish_vehicles(&self, fleet: &[VehicleAgent]) {
        let probes = fleet.iter().map(|v| VehicleProbe {
            x: v.pos.x as f32,
            z: v.pos.z as f32,
            vx: v.heading.x * v.speed as f32,
            vz: v.heading.y * v.speed as f32,
        });
        self.snapshot
            .write()
            .unwrap()
            .vehicles
            .rebuild(probes, |v| cell_of(v.x, v.z, VEHICLE_CELL_M));
    }

    pub(crate) fn publish_pedestrians(&self, probes: impl IntoIterator<Item = PedProbe>) {
        self.snapshot
            .write()
            .unwrap()
            .peds
            .rebuild(probes, |p| cell_of(p.x, p.z, CROWD_CELL_M));
    }

    /// Compute smooth social-force crowd separation + vehicle avoidance impulse in XZ for one
    /// pedestrian running inside a parallel `NpcMover` worker thread.
    /// Returns `(separation_xz, vehicle_hazard_urgency)` where urgency in `[0, 1]` triggers hurrying.
    pub(crate) fn crowd_and_vehicle_avoidance(
        &self,
        self_id: EntityId,
        pos: DVec3,
        heading: Vec2,
    ) -> (Vec2, f32) {
        let px = pos.x as f32;
        let pz = pos.z as f32;
        let guard = self.snapshot.read().unwrap();

        // 1. Pedestrian-pedestrian Helbing social-force separation (radius 2.0 m).
        let mut steer = Vec2::ZERO;
        let (cx, cz) = cell_of(px, pz, CROWD_CELL_M);
        let mut neighbors = 0u32;
        for dz in -1..=1 {
            for dx in -1..=1 {
                for other in guard.peds.bucket((cx + dx, cz + dz)) {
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
                for v in guard.vehicles.bucket((vcx + dx, vcz + dz)) {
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
