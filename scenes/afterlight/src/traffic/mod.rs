//! Port Meridian citywide road traffic, coordinated intersection signals, and shared
//! crowd/vehicle awareness board (`TrafficBoard`).
//!
//! Architecture:
//! - `TrafficBoard` is shared via `Arc`, with atomic crosswalk bits and read-locked grids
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
use engine_sim::authoring::{
    AssetId, DrawDistance, EntityId, EntitySpawnDesc, EntityTags as T, KeepResident,
    LightComponent, LightKind,
};
use engine_sim::scene::SceneBuilder;
use glam::{DVec3, Quat, Vec3};
use std::sync::Arc;

/// Distance between adjacent street junctions in Port Meridian (`streets.py`).
pub(super) const BLOCK_PITCH_M: f64 = 96.0;
/// World Z coordinate of junction row `iz = 0` (Blender `y = +36`).
pub(super) const Z_ORIGIN_M: f64 = -36.0;
/// Active road grid half-extent in junctions (`ix, iz in -GRID_HALF..=GRID_HALF`).
pub(super) const GRID_HALF: i32 = 4;
pub(super) const GRID_DIM: usize = (GRID_HALF * 2 + 1) as usize;
const JUNCTION_COUNT: usize = GRID_DIM * GRID_DIM;
const LANE_COUNT: usize = JUNCTION_COUNT * 4;

/// Right-hand lane centerline offset from road center (matches `streets.py` painted arrows).
const LANE_OFFSET_M: f64 = 2.16;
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
enum SignalPhase {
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

#[inline]
fn junction_slot((ix, iz): (i32, i32)) -> Option<usize> {
    if !(-GRID_HALF..=GRID_HALF).contains(&ix) || !(-GRID_HALF..=GRID_HALF).contains(&iz) {
        return None;
    }
    Some((iz + GRID_HALF) as usize * GRID_DIM + (ix + GRID_HALF) as usize)
}

#[inline]
fn lane_slot(from: (i32, i32), dir: Dir) -> Option<usize> {
    junction_slot(from).map(|j| j * 4 + dir as usize)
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
fn vehicle_signal(ix: i32, iz: i32, dir: Dir, time_s: f64) -> SignalPhase {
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
fn paths_conflict(in_a: Dir, out_a: Dir, in_b: Dir, out_b: Dir) -> bool {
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

mod board;
mod sim;
#[cfg(test)]
mod tests;
pub(super) use board::{PedProbe, TrafficBoard};
pub(super) use sim::ParkedObstacle;
use sim::{
    ParkedLanes, TrafficSimScratch, VehicleAgent, build_initial_segments,
    register_vehicle_assemblies, step_fleet, vehicle_quat,
};

fn spawn_vehicle_headlights(
    builder: &mut SceneBuilder,
    vehicle_idx: usize,
    world_pos: DVec3,
    rot: Quat,
    info: &mut Inventory,
) -> Result<Vec<(EntityId, Vec3, Quat)>> {
    let mut lights = Vec::with_capacity(2);
    for side in [-1.0f32, 1.0f32] {
        let local_pos = Vec3::new(0.587 * side, 0.814, -2.565);
        let local_dir = Vec3::new(0.0, -0.163, -0.987).normalize();
        let local_rot = LightComponent::aiming_rotation(local_dir);
        let l_desc = EntitySpawnDesc {
            name: format!("TrafficHeadlight {vehicle_idx:03}"),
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
        // VehicleAgent holds this handle and updates the headlight on every traffic step.
        builder.world().insert_component(lid, KeepResident);
        lights.push((lid, local_pos, local_rot));
    }
    Ok(lights)
}

fn spawn_vehicle_fleet(
    builder: &mut SceneBuilder,
    model: &library::Model,
    parked: &ParkedLanes,
    vehicle_count: usize,
    info: &mut Inventory,
) -> Result<Vec<VehicleAgent>> {
    let (livery_assemblies, model_tris) = register_vehicle_assemblies(builder, model)?;
    let draw = DrawDistance::new(260.0, 380.0).unwrap();
    let chunk_size = builder.world().config().chunk_size_m as f64;

    let initial = build_initial_segments(vehicle_count, parked);
    let mut agents = Vec::with_capacity(vehicle_count);
    let mut hero_lights_spawned = 0usize;

    for (i, (segment, world_pos, heading, shift, desired_speed, rng_state, use_hero)) in
        initial.into_iter().enumerate()
    {
        let rot = vehicle_quat(heading, 0.0, 0.0);
        let asm_id = livery_assemblies[i % livery_assemblies.len()];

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
        // The traffic simulation owns the root even when a vehicle is off camera.
        world.insert_component(root, KeepResident);
        world.insert_component(root, draw);

        let lights = if use_hero && hero_lights_spawned < HERO_LIGHT_VEHICLE_COUNT {
            hero_lights_spawned += 1;
            spawn_vehicle_headlights(builder, i, world_pos, rot, info)?
        } else {
            Vec::new()
        };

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
            pitch_rad: 0.0,
            roll_rad: 0.0,
            lateral_shift: shift,
            rng_state,
            pos: world_pos,
            heading,
            last_chunk,
            stall_s: 0.0,
        });
    }
    Ok(agents)
}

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
    let parked = ParkedLanes::new(&parked);
    let mut fleet = spawn_vehicle_fleet(builder, model, &parked, vehicle_count, info)?;

    // Publish initial vehicle positions so frame 0 pedestrian awareness has live data.
    board.publish_vehicles(&fleet);
    let mut scratch = TrafficSimScratch::with_capacity(vehicle_count);

    use engine_sim::{GraphProduct, GraphSystem, wprod, wsys};
    builder.world_graph().add(
        engine_sim::SystemSpec::new("AfterlightTraffic")
            .after(&[wsys::StreamingCommit::NAME])
            .before(&[wsys::PreSimulation::NAME])
            .reads(&[wprod::FrameTime::NAME])
            .writes(&["TrafficTransform"]),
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
            for v in &mut fleet {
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
                    let rot = vehicle_quat(v.heading, v.pitch_rad, v.roll_rad);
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
            }

            board.publish_vehicles(&fleet);
        },
    );

    Ok(())
}
