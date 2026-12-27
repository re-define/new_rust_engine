//! Vehicle agent state machine, IDM car-following, intersection conflict resolution,
//! and zero-flatten NaniteAssembly fleet assembly registration.

use super::{
    BLOCK_PITCH_M, Dir, GRID_HALF, LANE_OFFSET_M, STOP_LINE_DIST_M, SignalPhase, TrafficBoard,
    VehicleProbe, junction_xz, paths_conflict, vehicle_signal,
};
use crate::library;
use anyhow::{Context, Result};
use engine_assets::{
    AssemblyPartPlacement, MaterialAsset, MeshAsset, MeshFlags, NaniteAssemblyAsset,
    NaniteAssemblyPart,
};
use engine_core::{AssetHandle, AssetId, EntityId};
use engine_sim::scene::SceneBuilder;
use glam::{DVec3, Mat4, Quat, Vec2, Vec3};
use std::collections::HashMap;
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

const INTERSECTION_HALF_M: f64 = 10.5;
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
pub(super) fn straight_pose(from: (i32, i32), dir: Dir, s: f64, lateral_shift: f64) -> (f64, f64, Vec2) {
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
pub(super) fn intersection_pose(at: (i32, i32), in_dir: Dir, out_dir: Dir, u: f64) -> (f64, f64, Vec2, f64) {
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
/// `FireflyEV` local `-Z` points toward headlights (`+Y_blender`), `+X` is right, `+Y` is up.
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
pub(super) fn register_vehicle_assemblies(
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

pub(super) struct TrafficSimScratch {
    lane_index: LaneMap,
    junction_busy: JunctionBusyMap,
    speeds: Vec<f64>,
    positions: Vec<DVec3>,
    accels: Vec<f64>,
    legit_red_wait: Vec<bool>,
    pub(super) probes: Vec<VehicleProbe>,
}

impl TrafficSimScratch {
    pub(super) fn with_capacity(n: usize) -> Self {
        Self {
            lane_index: HashMap::with_capacity(288),
            junction_busy: HashMap::with_capacity(81),
            speeds: Vec::with_capacity(n),
            positions: Vec::with_capacity(n),
            accels: Vec::with_capacity(n),
            legit_red_wait: Vec::with_capacity(n),
            probes: Vec::with_capacity(n),
        }
    }
}

/// Advance all vehicles by one fixed/clamped simulation tick using IDM car-following,
/// exact directional intersection conflict filtering, acyclic right-of-way priority,
/// anti-spillback protection, and anti-stall clearance.
pub(super) fn step_fleet(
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

        scratch.probes.push(VehicleProbe {
            x: wx as f32,
            z: wz as f32,
            vx: heading.x * v.speed as f32,
            vz: heading.y * v.speed as f32,
        });
    }
}

/// Build the initial citywide road fleet layout (shared by live scene install & unit tests).
pub(super) fn build_initial_segments(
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
            pitch_rad: 0.0,
            roll_rad: 0.0,
            lateral_shift: shift,
            rng_state,
            pos: DVec3::ZERO,
            heading,
            last_chunk: (0, 0),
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
