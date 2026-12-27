//! Large-scale urban pedestrian crowd simulation on Port Meridian's sidewalks, plazas,
//! storefronts, and signal-controlled crosswalks.
//!
//! - Uses real `MoverComponent` + `PhysicsSceneQuery` grounding (continuous city asphalt at
//!   `y = 0.0` + raised `y = 0.161` city-block sidewalk slabs so pedestrians smoothly step
//!   off curbs onto zebra crosswalks and back up onto opposite sidewalks).
//! - Runs `UrbanPedestrian` controllers in parallel across `WorkerPool` threads, reading
//!   crowds & moving vehicles from `TrafficBoard` (rebuilt each frame in `AfterlightCrowdGrid`)
//!   for Helbing social-force personal-space separation, traffic-signal waiting, flashing-yellow
//!   hurrying/jogging, vehicle avoidance, storefront browsing pauses, and multi-block migrations.
//! - Preserves exact index-0 `review.json` choreography support when present.

mod review;
mod route;
mod steering;
#[cfg(test)]
mod tests;

pub(super) use route::Route;

use super::{
    Inventory, library,
    traffic::{BLOCK_PITCH_M, CROSSWALK_OFFSET_M, Dir, GRID_HALF, PedProbe, TrafficBoard, Z_ORIGIN_M},
    yup,
};
use anyhow::{Context, Result, ensure};
use engine_assets::{ColliderShape, MaterialAsset};
use engine_core::{AssetHandle, AssetId, EntityTags as T};
use engine_mover::MoverComponent;
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_sim::{AgentPart, NpcAgent, scene::SceneBuilder};
use engine_uaf::{MotionBank, TraitStack, UafInstance};
use engine_world::{DrawDistance, EntitySpawnDesc, SkinComponent};
use glam::{DVec3, Quat, Vec3};
use route::{INNER_LANE_M, OUTER_LANE_M, PedMode, SIDEWALK_Y, UrbanPedestrian};
use std::{path::Path, sync::Arc};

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
/// - Raised city-block sidewalk slabs at `y = 0.161` matching `streets.py` (`42.84 m` half-size)
/// - Extra narrow pavement strips for any authored `walks` outside the `±384 m` core.
fn install_city_ground(builder: &mut SceneBuilder, paths: &[Route], count: usize) -> Result<()> {
    spawn_static_box(
        builder,
        DVec3::new(0.0, -0.25, 0.0),
        Quat::IDENTITY,
        [640.0, 0.25, 640.0],
    )?;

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

    let crowd_board = Arc::clone(&board);
    let mut ped_probes_scratch: Vec<PedProbe> = Vec::with_capacity(count);
    use engine_sim::{GraphProduct, GraphSystem, wprod, wsys};
    builder.world_graph().add(
        engine_sim::SystemSpec::new("AfterlightCrowdGrid")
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
            crowd_board.publish_pedestrians(&ped_probes_scratch);
        },
    );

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
