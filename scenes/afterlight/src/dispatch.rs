//! Optional activity on the market pavement. The artist owns the clear
//! corridors. The default controller supplies intent. A staged review can
//! also queue actions on an actor-local animation graph.
mod review;
use super::{Inventory, library, yup};
use anyhow::{Context, Result, ensure};
use engine_assets::ColliderShape;
use engine_core::EntityTags as T;
use engine_mover::{MoverComponent, MoverInputCmd};
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_runtime::{
    AgentPart, NpcAgent,
    runtime::{AgentBehavior, AgentMotion, AgentUpdate},
    scene::SceneBuilder,
};
use engine_uaf::{MotionBank, TraitStack, UafInstance};
use engine_world::{DrawDistance, EntitySpawnDesc, SkinComponent};
use glam::{DVec3, Quat, Vec3};
use serde::Deserialize;
use std::{path::Path, sync::Arc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Route {
    a: [f32; 3],
    b: [f32; 3],
}

struct Delivery {
    from: DVec3,
    to: DVec3,
    wait: f64,
    speed: f32,
}

impl AgentBehavior for Delivery {
    fn parallel_safe(&self) -> bool {
        true
    }
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let position = agent.mover.state.position;
        let now = agent.time.game_end_s;
        let direction = (self.to - self.from).normalize();
        if (self.to - position).dot(direction) < 0.19 {
            std::mem::swap(&mut self.from, &mut self.to);
            self.wait = now + 1.4;
        }
        let vector = (self.to - position).as_vec3() * Vec3::new(1., 0., 1.);
        let look = vector.normalize_or_zero();
        let walking = now >= self.wait;
        let stride = agent.mover.state.velocity.length_squared() > 0.01 || walking;
        AgentMotion {
            input: MoverInputCmd {
                move_intent: if walking { look } else { Vec3::ZERO },
                look_dir: look,
                ..Default::default()
            },
            speeds: Some((self.speed, self.speed)),
            clip: Some((if stride { "walk" } else { "idle" }, 1.)),
            ..Default::default()
        }
    }
}

fn pavement(builder: &mut SceneBuilder, a: DVec3, b: DVec3, rotation: Quat) -> Result<()> {
    let position = a.lerp(b, 0.5) - DVec3::Y * 0.08;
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
        shape: ColliderShape::Box {
            half_extents: [0.53, 0.08, 0.5 * a.distance(b) as f32 + 0.55],
        }
        .into(),
        mass: 0.,
        friction: 0.78,
        restitution: 0.,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    Ok(())
}

pub(super) fn install(
    builder: &mut SceneBuilder,
    root: &Path,
    library: &library::Library,
    paths: &[Route],
    count: usize,
    info: &mut Inventory,
) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    ensure!(
        count <= paths.len(),
        "requested {count} couriers but the district has {} routes",
        paths.len()
    );
    // Keep the entire shell through the approach. At 1080p, an upright
    // courier is about five pixels high when this fade starts. The body
    // and its simulation can stay alive beyond the last visible sidewalk.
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
    let mut review = review::Review::load(root)?;
    for (i, route) in paths.iter().take(count).enumerate() {
        let a = yup(route.a).as_dvec3();
        let b = yup(route.b).as_dvec3();
        let delta = b - a;
        ensure!(
            a.is_finite() && b.is_finite() && delta.length() > 1. && delta.y.abs() < 0.001,
            "invalid pavement {i}"
        );
        let yaw = Quat::from_rotation_y(delta.x.atan2(delta.z) as f32);
        pavement(builder, a, b, yaw)?;
        let phase = (0.28 + i as f64 * 0.61803398875).fract();
        let script = review.take();
        let home = a.lerp(
            b,
            script
                .as_ref()
                .map_or(0.10 + 0.8 * phase, |recording| recording.start),
        );
        let mut owner = None;
        for part in &model.parts {
            let row = EntitySpawnDesc {
                name: format!("Pico {i:03}"),
                world_position: home,
                rotation: yaw,
                mesh: part.mesh,
                material: part.material,
                skeleton: rig.id,
                tags: part.tags | T::MOVABLE,
                bounds_radius: 1.72,
                ..Default::default()
            };
            info.record(&row, part.triangles);
            let world = builder.world();
            let id = world.spawn(row)?;
            world.insert_component(id, draw);
            if let Some(parent) = owner {
                world.attach(id, parent);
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
        let mut agent = NpcAgent {
            entity,
            mover,
            mesh_root_rot: Quat::IDENTITY,
            uaf: UafInstance::new(entity, bank.bone_names.len(), phase as f32, false),
            warp_targets: Vec::new(),
            behavior: Box::new(Delivery {
                from: a,
                to: b,
                wait: 0.,
                speed: 0.89 + 0.32 * phase as f32,
            }),
        };
        if let Some(review) = script {
            review.install(&mut agent, &bank, yaw * Vec3::Z)?;
        }
        builder.add_agent(agent);
    }

    install_dynamic_props(builder, library, paths, count, draw, info)?;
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
        // Place grounded resting props flush on the sidewalk edge so still shots remain cleanly
        // grounded while Rapier gravity and micro-slip emit live narrow-phase contacts every tick.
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
