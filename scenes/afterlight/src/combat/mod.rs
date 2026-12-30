//! Hero Combat Animation & UE6 Niagara Skill VFX Showcase (`--scene combat`).
//!
//! Demonstrates:
//! - Procedural 30-fps 15-bone keyframe combat animations appended directly into a real UAF `MotionBank`
//!   (evaluated by `UafInstance` + `InertializationTrait` + `FullBodyRig` + `BoneSocketAttachment`).
//! - Procedural glowing Plasma Greatswords attached to `hand_r` via `BoneSocketAttachment`.
//! - UE6 Niagara `VfxWorld` + `VfxDataChannel` driving 4 distinct multi-emitter combat skills:
//!   1. Blazing Horizon Slash (Fire blade ribbon + flying crescent wave + bouncing sparks + orange light)
//!   2. Volt Dash-Blink & Lightning Chain (Mover dash + cyan ribbon + crackling multi-branch lightning)
//!   3. Arcane Nova Charge & Orbital Ground Slam (Rotating 5.4m ground sigil + Vortex/Attractor motes +
//!      airborne leap slam + triple shockwaves + vertical pillar + 420 bouncing sparks + volumetric dust)
//!   4. Twin-Spiral Ultimate Finisher (360° dual-helix fire + plasma ribbons + rising GPU vortex spiral).

mod choreography;
mod clips;
mod director;
mod vfx_presets;
mod weapons;

use super::{Inventory, library};
use anyhow::{Context, Result};
use choreography::{CombatHeroBehavior, CombatRivalBehavior, SharedClock};
use clips::append_combat_clips;
use director::CombatVfxDirector;
use engine_sim::authoring::{
    AssetHandle, AssetId, BodyKind, BoneSocketAttachment, ColliderShape, DrawDistance, EntityId,
    EntitySpawnDesc, EntityTags as T, MaterialAsset, MotionBank, MoverComponent, Phase,
    PhysicsBodySpawn, ShadingModel, SkinComponent, TraitStack, UafInstance, VfxWorld,
};
use engine_sim::{AgentBehavior, AgentPart, NpcAgent, scene::SceneBuilder};
use glam::{DVec3, Quat, Vec3};
use std::{path::Path, sync::Arc};
use vfx_presets as presets;
use weapons::{build_sword_blade_mesh, build_sword_hilt_mesh};

/// Arena center on Port Meridian's rain-slicked asphalt avenue directly in front of `东岸商会 SAFFRON`.
const ARENA_CENTER: DVec3 = DVec3::new(0.5, 0.0, -70.0);
const HERO_START: DVec3 = DVec3::new(0.5, 0.0, -71.8);
const RIVAL_START: DVec3 = DVec3::new(0.5, 0.0, -67.8);
const CYCLE_SECONDS: f64 = 12.0;

#[derive(Clone, Copy)]
struct WarriorSpec<'a> {
    name: &'a str,
    rig_id: AssetId,
    home: DVec3,
    yaw: Quat,
    scale: f32,
    armor_albedo: [f32; 4],
    blade_emissive: [f32; 3],
    blade_len: f32,
    hand_joint_idx: u16,
}

fn spawn_combat_warrior(
    builder: &mut SceneBuilder,
    model: &library::Model,
    spec: WarriorSpec<'_>,
    info: &mut Inventory,
) -> Result<(EntityId, EntityId)> {
    let WarriorSpec {
        name,
        rig_id,
        home,
        yaw,
        scale,
        armor_albedo,
        ..
    } = spec;
    let assets = builder.assets();
    let draw = DrawDistance::new(160.0, 260.0).unwrap();

    // Clone & tint paintable armor material for distinct cyber-warrior look
    let mut owner = None;
    for part in &model.parts {
        let mat_id = if part.paintable {
            let base = assets
                .get(AssetHandle::<MaterialAsset>::new(part.material))
                .context("missing warrior base material")?;
            let mut m = (*base).clone();
            let mat_name = format!("{name}_Armor");
            m.name = mat_name.clone();
            m.base_color = armor_albedo;
            m.metallic = 0.78;
            m.roughness = 0.28;
            assets.insert_named(&mat_name, m).id
        } else {
            part.material
        };
        let row = EntitySpawnDesc {
            name: name.to_owned(),
            world_position: home,
            rotation: yaw,
            scale: Vec3::splat(scale),
            mesh: part.mesh,
            material: mat_id,
            skeleton: rig_id,
            tags: part.tags | T::MOVABLE | T::PERSISTENT,
            bounds_radius: 1.5 * scale,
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
    let warrior = owner.context("empty warrior mesh")?;
    let sword_blade = attach_plasma_sword(builder, warrior, spec, draw)?;
    Ok((warrior, sword_blade))
}

/// Build & attach glowing Plasma Greatsword to `hand_r` via UE6-style `BoneSocketAttachment`.
fn attach_plasma_sword(
    builder: &mut SceneBuilder,
    warrior: EntityId,
    spec: WarriorSpec<'_>,
    draw: DrawDistance,
) -> Result<EntityId> {
    let WarriorSpec {
        name,
        home,
        yaw,
        scale,
        blade_emissive,
        blade_len,
        hand_joint_idx,
        ..
    } = spec;
    let assets = builder.assets();
    let hilt_mesh = assets.insert_named(&format!("{name}_HiltMesh"), build_sword_hilt_mesh());
    let blade_mesh = assets.insert_named(
        &format!("{name}_BladeMesh"),
        build_sword_blade_mesh(blade_len),
    );
    let hilt_mat = assets.insert_named(
        &format!("{name}_HiltMat"),
        MaterialAsset {
            name: format!("{name}_HiltMat"),
            shading: ShadingModel::PBR,
            base_color: [0.06, 0.07, 0.09, 1.0],
            metallic: 0.92,
            roughness: 0.24,
            ..Default::default()
        },
    );
    let blade_mat = assets.insert_named(
        &format!("{name}_BladeMat"),
        MaterialAsset {
            name: format!("{name}_BladeMat"),
            shading: ShadingModel::EMITTER,
            base_color: [1.0, 1.0, 1.0, 1.0],
            emissive: blade_emissive,
            roughness: 0.15,
            ..Default::default()
        },
    );

    let socket = BoneSocketAttachment {
        parent: warrior,
        bone_index: hand_joint_idx,
        local_transform: glam::Mat4::from_translation(Vec3::new(0.0, -0.04, 0.04)),
    };

    let world = builder.world();
    let sword_blade = world.spawn(EntitySpawnDesc {
        name: format!("{name}_PlasmaBlade"),
        world_position: home + DVec3::Y * 1.0,
        rotation: yaw,
        scale: Vec3::splat(scale),
        mesh: blade_mesh.id,
        material: blade_mat.id,
        tags: T::VISIBLE | T::CLUSTER_LOD | T::MOVABLE | T::PERSISTENT,
        bounds_radius: blade_len * scale,
        ..Default::default()
    })?;
    world.insert_component(sword_blade, draw);
    world.insert_component(sword_blade, socket);

    let sword_hilt = world.spawn(EntitySpawnDesc {
        name: format!("{name}_SwordHilt"),
        world_position: home + DVec3::Y * 1.0,
        rotation: yaw,
        scale: Vec3::splat(scale),
        mesh: hilt_mesh.id,
        material: hilt_mat.id,
        tags: T::VISIBLE | T::CLUSTER_LOD | T::CAST_SHADOW | T::MOVABLE | T::PERSISTENT,
        bounds_radius: 1.0 * scale,
        ..Default::default()
    })?;
    world.insert_component(sword_hilt, draw);
    world.insert_component(sword_hilt, socket);

    Ok(sword_blade)
}

fn spawn_combat_agent(
    builder: &mut SceneBuilder,
    entity: EntityId,
    home: DVec3,
    yaw: Quat,
    bone_count: usize,
    behavior: Box<dyn AgentBehavior>,
) {
    let mut mover = MoverComponent::new(entity, home, yaw);
    mover.capsule_radius = 0.36;
    mover.capsule_half_height = 0.50;
    builder.add_agent(NpcAgent {
        entity,
        mover,
        mesh_root_rot: Quat::IDENTITY,
        uaf: UafInstance::new(entity, bone_count, 0.0, false),
        warp_targets: Vec::new(),
        behavior,
    });
}

fn install_arena_ground(builder: &mut SceneBuilder) -> Result<()> {
    // Ground static collider across the entire avenue (`y = 0.0`) so Movers stay rock-solid.
    let ground_ent = builder.world().spawn(EntitySpawnDesc {
        name: "CombatArenaAsphalt".into(),
        world_position: DVec3::new(ARENA_CENTER.x, -0.25, ARENA_CENTER.z),
        tags: T::PERSISTENT | T::PHYSICS_CAPABLE | T::STATIC_COLLIDER,
        ..Default::default()
    })?;
    builder.register_physics_body(PhysicsBodySpawn {
        entity: ground_ent,
        position: DVec3::new(ARENA_CENTER.x, -0.25, ARENA_CENTER.z),
        rotation: Quat::IDENTITY,
        kind: BodyKind::Static,
        shape: ColliderShape::Box {
            half_extents: [120.0, 0.25, 120.0],
        }
        .into(),
        mass: 0.0,
        friction: 0.85,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    Ok(())
}

fn register_combat_vfx(
    builder: &mut SceneBuilder,
    clock: Arc<SharedClock>,
    hero: (EntityId, EntityId),
    rival: (EntityId, EntityId),
) {
    // Register UE6 Niagara VFX System presets in `VfxWorld` resource
    let mut vfx = VfxWorld::new();
    let vfx_slash = vfx.register_system(presets::blazing_slash_impact(0.0));
    let vfx_volt = vfx.register_system(presets::volt_dash_burst(0.0));
    let vfx_charge = vfx.register_system(presets::arcane_charge_aura());
    let vfx_slam = vfx.register_system(presets::arcane_nova_slam(0.0));
    let vfx_spiral = vfx.register_system(presets::twin_spiral_vortex(0.0));
    builder.world().insert_resource(vfx);

    // Register Combat VFX Director in ECS `Phase::LateTransform` (right after `BoneSockets`,
    // so post-socket blade world transforms are already live!)
    let mut director = CombatVfxDirector {
        clock,
        hero_entity: hero.0,
        rival_entity: rival.0,
        hero_sword_entity: hero.1,
        rival_sword_entity: rival.1,
        vfx_slash,
        vfx_volt,
        vfx_charge,
        vfx_slam,
        vfx_spiral,
        last_cycle: u32::MAX,
        fired_mask: 0,
        last_lightning_t: -1.0,
        was_hero_ribbon_active: false,
        was_spiral_ribbon_active: false,
    };
    let sys_id = builder.systems().add(move |world, ctx, _cmds| {
        director.tick(world, ctx.time.game_end_s);
    });
    builder.systems().set_name(sys_id, "CombatVfxDirector");
    builder.systems().set_phase(sys_id, Phase::LateTransform);
}

pub(super) fn install(
    builder: &mut SceneBuilder,
    root: &Path,
    library: &library::Library,
    info: &mut Inventory,
) -> Result<()> {
    install_arena_ground(builder)?;

    let model = library.get("Pico").context("missing Pico model")?;
    let rig = model.rig.context("missing Pico armature")?;
    let mut bank = MotionBank::load_from_dir(&root.join("dispatch"))?;
    append_combat_clips(&mut bank);
    let hand_r_idx = builder
        .assets()
        .get(rig)
        .and_then(|sk| sk.joint_names.iter().position(|n| n == "hand_r"))
        .unwrap_or(8) as u16;
    let bone_count = bank.bone_names.len();
    let bank = Arc::new(bank);
    builder.set_locomotion_for_skeleton(rig, bank, TraitStack::default());

    let clock = Arc::new(SharedClock::default());

    // 1. Spawn Hero Cyber-Blademaster (Crimson-Gold Armor + Molten Gold/Orange Plasma Blade)
    let (hero_ent, hero_sword) = spawn_combat_warrior(
        builder,
        model,
        WarriorSpec {
            name: "HeroBlademaster",
            rig_id: rig.id,
            home: HERO_START,
            yaw: Quat::IDENTITY,
            scale: 1.22,
            armor_albedo: [0.72, 0.09, 0.14, 1.0],
            blade_emissive: [12.0, 3.0, 0.35],
            blade_len: 1.55,
            hand_joint_idx: hand_r_idx,
        },
        info,
    )?;
    spawn_combat_agent(
        builder,
        hero_ent,
        HERO_START,
        Quat::IDENTITY,
        bone_count,
        Box::new(CombatHeroBehavior {
            clock: Arc::clone(&clock),
            home: HERO_START,
            rival_pos: RIVAL_START,
        }),
    );

    // 2. Spawn Rival Neon Guardian (Cobalt Armor + Electric Cyan Plasma Blade)
    let rival_yaw = Quat::from_rotation_y(std::f32::consts::PI);
    let (rival_ent, rival_sword) = spawn_combat_warrior(
        builder,
        model,
        WarriorSpec {
            name: "RivalGuardian",
            rig_id: rig.id,
            home: RIVAL_START,
            yaw: rival_yaw,
            scale: 1.20,
            armor_albedo: [0.08, 0.38, 0.82, 1.0],
            blade_emissive: [0.8, 6.8, 16.0],
            blade_len: 1.42,
            hand_joint_idx: hand_r_idx,
        },
        info,
    )?;
    spawn_combat_agent(
        builder,
        rival_ent,
        RIVAL_START,
        rival_yaw,
        bone_count,
        Box::new(CombatRivalBehavior {
            clock: Arc::clone(&clock),
            home: RIVAL_START,
            hero_home: HERO_START,
        }),
    );

    register_combat_vfx(
        builder,
        clock,
        (hero_ent, hero_sword),
        (rival_ent, rival_sword),
    );
    Ok(())
}
