//! Dual-skeleton actor spawning for Kovir:
//! 1. Hero KelpieRider (26-joint warhorse + mounted Witcher) galloping down the Kovir pine trail into Valdrest.
//! 2. Bustling Valdrest Villagers & Merchants (13-joint humanoid IK skeleton) patrolling the market & piers.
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
pub(super) struct Ride {
    points: Vec<[f32; 3]>,
    speed: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WalkRoute {
    a: [f32; 3],
    b: [f32; 3],
    #[serde(default)]
    merchant: bool,
}

struct HorseRide {
    points: Vec<DVec3>,
    target: usize,
    forward: bool,
    wait: f64,
    speed: f32,
}

impl AgentBehavior for HorseRide {
    fn parallel_safe(&self) -> bool {
        true
    }
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let pos = agent.mover.state.position;
        let now = agent.time.game_end_s;
        let goal = self.points[self.target];
        let mut to_goal = (goal - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let dist = to_goal.length();
        if dist < 1.15 {
            if self.forward {
                if self.target + 1 < self.points.len() {
                    self.target += 1;
                } else {
                    self.forward = false;
                    self.wait = now + 2.2;
                }
            } else if self.target > 0 {
                self.target -= 1;
            } else {
                self.forward = true;
                self.wait = now + 1.8;
            }
            to_goal = (self.points[self.target] - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        }
        let dir = to_goal.normalize_or_zero();
        let moving = now >= self.wait;
        // Slow to a controlled trot inside Valdrest market plaza (z > -20), gallop in the open pine forest!
        let in_town = pos.z > -20.0;
        let cur_speed = if !moving {
            0.0
        } else if in_town {
            3.0
        } else {
            self.speed
        };
        let clip = if !moving {
            "idle"
        } else if in_town {
            "trot"
        } else {
            "gallop"
        };
        AgentMotion {
            input: MoverInputCmd {
                move_intent: if moving { dir } else { Vec3::ZERO },
                look_dir: dir,
                ..Default::default()
            },
            speeds: Some((cur_speed.max(1.0), cur_speed.max(1.0))),
            clip: Some((clip, 1.0)),
            ..Default::default()
        }
    }
}

struct MarketWalker {
    from: DVec3,
    to: DVec3,
    wait: f64,
    speed: f32,
}

impl AgentBehavior for MarketWalker {
    fn parallel_safe(&self) -> bool {
        true
    }
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let pos = agent.mover.state.position;
        let now = agent.time.game_end_s;
        let direction = (self.to - self.from).normalize();
        if (self.to - pos).dot(direction) < 0.24 {
            std::mem::swap(&mut self.from, &mut self.to);
            self.wait = now + 1.8;
        }
        let delta = (self.to - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let look = delta.normalize_or_zero();
        let walking = now >= self.wait;
        let stride = agent.mover.state.velocity.length_squared() > 0.01 || walking;
        AgentMotion {
            input: MoverInputCmd {
                move_intent: if walking { look } else { Vec3::ZERO },
                look_dir: look,
                ..Default::default()
            },
            speeds: Some((self.speed, self.speed)),
            clip: Some((if stride { "walk" } else { "idle" }, 1.0)),
            ..Default::default()
        }
    }
}

fn static_strip(builder: &mut SceneBuilder, a: DVec3, b: DVec3, half_width: f32) -> Result<()> {
    let delta = b - a;
    let len = delta.length() as f32;
    if len < 0.2 {
        return Ok(());
    }
    let yaw = Quat::from_rotation_y(delta.x.atan2(delta.z) as f32);
    let position = a.lerp(b, 0.5) - DVec3::Y * 0.12;
    let entity = builder.world().spawn(EntitySpawnDesc {
        world_position: position,
        rotation: yaw,
        tags: T::PERSISTENT | T::PHYSICS_CAPABLE | T::STATIC_COLLIDER,
        ..Default::default()
    })?;
    builder.register_physics_body(PhysicsBodySpawn {
        entity,
        position,
        rotation: yaw,
        kind: BodyKind::Static,
        shape: ColliderShape::Box {
            half_extents: [half_width, 0.12, 0.5 * len + 1.2],
        }
        .into(),
        mass: 0.0,
        friction: 0.80,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    Ok(())
}

struct SkinnedSpawn<'a> {
    name: &'a str,
    home: DVec3,
    yaw: Quat,
    bounds_radius: f32,
    draw: DrawDistance,
}

fn spawn_skinned_actor(
    builder: &mut SceneBuilder,
    model: &library::Model,
    rig_id: engine_core::AssetId,
    spawn: SkinnedSpawn<'_>,
    info: &mut Inventory,
) -> Result<engine_core::EntityId> {
    let mut owner = None;
    for part in &model.parts {
        let row = EntitySpawnDesc {
            name: spawn.name.to_owned(),
            world_position: spawn.home,
            rotation: spawn.yaw,
            mesh: part.mesh,
            material: part.material,
            skeleton: rig_id,
            tags: part.tags | T::MOVABLE,
            bounds_radius: spawn.bounds_radius,
            ..Default::default()
        };
        info.record(&row, part.triangles);
        let world = builder.world();
        let id = world.spawn(row)?;
        world.insert_component(id, spawn.draw);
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
    owner.context("empty skinned model")
}

pub(super) fn install(
    builder: &mut SceneBuilder,
    root: &Path,
    library: &library::Library,
    rides: &[Ride],
    walks: &[WalkRoute],
    count: usize,
    info: &mut Inventory,
) -> Result<()> {
    let draw = DrawDistance::new(280.0, 380.0).unwrap();

    // 1. Spawn Hero KelpieRider(s) on their own quadruped+rider MotionBank
    if let Some(model) = library.get("KelpieRider")
        && !rides.is_empty()
    {
        let rig = model.rig.context("missing KelpieRider armature")?;
        let bank = Arc::new(MotionBank::load_from_dir(&root.join("kelpie"))?);
        builder.set_locomotion_for_skeleton(rig, bank.clone(), TraitStack::default());

        for (i, ride) in rides.iter().enumerate() {
            ensure!(ride.points.len() >= 2, "horse ride needs >= 2 waypoints");
            let pts: Vec<DVec3> = ride.points.iter().map(|&p| yup(p).as_dvec3()).collect();
            for seg in pts.windows(2) {
                static_strip(builder, seg[0], seg[1], 2.2)?;
            }
            // Start Kelpie along the sunlit pine valley road right in front of Act 1's hero camera!
            let start_idx = 3.min(pts.len() - 2);
            let home = pts[start_idx];
            let delta = pts[start_idx + 1] - home;
            let yaw = Quat::from_rotation_y(delta.x.atan2(delta.z) as f32);
            let entity = spawn_skinned_actor(
                builder,
                model,
                rig.id,
                SkinnedSpawn {
                    name: &format!("KelpieRider {i}"),
                    home,
                    yaw,
                    bounds_radius: 2.85,
                    draw,
                },
                info,
            )?;
            let mut mover = MoverComponent::new(entity, home, yaw);
            mover.capsule_radius = 0.55;
            mover.capsule_half_height = 0.72;
            builder.add_agent(NpcAgent {
                entity,
                mover,
                mesh_root_rot: Quat::IDENTITY,
                uaf: UafInstance::new(entity, bank.bone_names.len(), 0.0, false),
                warp_targets: Vec::new(),
                behavior: Box::new(HorseRide {
                    points: pts,
                    target: start_idx + 1,
                    forward: true,
                    wait: 0.0,
                    speed: ride.speed,
                }),
            });
        }
    }

    // 2. Spawn Valdrest Villagers & Merchants on shared humanoid IK MotionBank
    if count == 0 || walks.is_empty() {
        return Ok(());
    }
    let villager_model = library
        .get("NordicVillager")
        .context("missing NordicVillager model")?;
    let merchant_model = library.get("NordicMerchant").unwrap_or(villager_model);
    let bank = Arc::new(MotionBank::load_from_dir(&root.join("villager"))?);
    for model in [villager_model, merchant_model] {
        if let Some(rig) = model.rig {
            builder.set_locomotion_for_skeleton(rig, bank.clone(), TraitStack::default());
        }
    }

    // Broad static ground deck covering entire Valdrest plaza & piers for villager movers
    static_strip(
        builder,
        DVec3::new(-22.0, 1.60, 0.0),
        DVec3::new(22.0, 1.60, 0.0),
        18.0,
    )?;
    static_strip(
        builder,
        DVec3::new(-3.5, 1.48, 10.0),
        DVec3::new(-3.5, 1.48, 25.0),
        3.2,
    )?;
    static_strip(
        builder,
        DVec3::new(13.0, 1.48, 10.0),
        DVec3::new(13.0, 1.48, 25.0),
        3.2,
    )?;

    for (i, route) in walks.iter().cycle().take(count).enumerate() {
        let a = yup(route.a).as_dvec3();
        let b = yup(route.b).as_dvec3();
        let delta = b - a;
        if delta.length() < 1.0 {
            continue;
        }
        let yaw = Quat::from_rotation_y(delta.x.atan2(delta.z) as f32);
        let phase = (0.19 + i as f64 * 0.61803398875).fract();
        let home = a.lerp(b, 0.08 + 0.84 * phase);
        let model = if route.merchant {
            merchant_model
        } else {
            villager_model
        };
        let rig = model.rig.context("missing villager armature")?;
        let entity = spawn_skinned_actor(
            builder,
            model,
            rig.id,
            SkinnedSpawn {
                name: &format!("ValdrestNPC {i:03}"),
                home,
                yaw,
                bounds_radius: 1.85,
                draw,
            },
            info,
        )?;
        let mut mover = MoverComponent::new(entity, home, yaw);
        mover.capsule_radius = 0.34;
        mover.capsule_half_height = 0.56;
        builder.add_agent(NpcAgent {
            entity,
            mover,
            mesh_root_rot: Quat::IDENTITY,
            uaf: UafInstance::new(entity, bank.bone_names.len(), phase as f32, false),
            warp_targets: Vec::new(),
            behavior: Box::new(MarketWalker {
                from: a,
                to: b,
                wait: 0.0,
                speed: 1.05 + 0.38 * phase as f32,
            }),
        });
    }
    Ok(())
}
