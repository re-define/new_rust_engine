//! A small, repeatable movement course. Both manifests use this same builder.
mod course;
mod runner;

use anyhow::Result;
use engine_assets::{ColliderShape, MaterialAsset, primitives};
use engine_core::{AssetId, EntityId, EntityTags as T};
use engine_mover::MoverComponent;
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_runtime::{
    NpcAgent,
    scene::{SceneBuilder, SceneRegistry},
};
use engine_uaf::{MotionBank, UafInstance};
use engine_world::{EntitySpawnDesc, LightComponent};
use glam::{DVec3, Quat, Vec3};
use scene_shared::{SceneLightRig, actors::install_locomotion};
use std::{path::Path, sync::Arc};

pub fn register(registry: &mut SceneRegistry<SceneLightRig>) -> Result<()> {
    registry.register("mover-lab", build, |eye| eye)
}

fn box_body(entity: EntityId, kind: BodyKind, position: DVec3, size: Vec3) -> PhysicsBodySpawn {
    PhysicsBodySpawn {
        entity,
        kind,
        position,
        rotation: Quat::IDENTITY,
        shape: ColliderShape::Box {
            half_extents: (size * 0.5).to_array(),
        },
        mass: if kind == BodyKind::Dynamic { 2. } else { 0. },
        friction: 0.55,
        restitution: 0.18,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    }
}

fn contact_ball(entity: EntityId, position: DVec3) -> PhysicsBodySpawn {
    PhysicsBodySpawn {
        entity,
        kind: BodyKind::Dynamic,
        position,
        rotation: Quat::IDENTITY,
        shape: ColliderShape::Sphere { radius: 0.16 },
        mass: 1.3,
        friction: 0.4,
        restitution: 0.55,
        linear_velocity: Vec3::new(4.25, 0., -0.25),
        angular_velocity: Vec3::ZERO,
    }
}
const SPACING: f32 = 2.1;
fn lane(i: usize, count: usize) -> f32 {
    (i as f32 - (count as f32 - 1.) * 0.5) * SPACING
}

fn build(engine: &mut SceneBuilder, assets: &Path, count: usize) -> Result<SceneLightRig> {
    let reg = engine.assets();
    let cube = reg.insert_named("relay/cube", primitives::unit_cube()).id;
    let color = |name: &str, base_color: [f32; 4], emissive| {
        reg.insert_named(
            name,
            MaterialAsset {
                name: name.into(),
                base_color,
                roughness: 0.53,
                metallic: 0.07,
                emissive,
                ..Default::default()
            },
        )
        .id
    };
    let navy = color("Track", [0.044, 0.105, 0.146, 1.], [0.; 3]);
    let ink = color("Graphite", [0.016, 0.026, 0.046, 1.], [0.; 3]);
    let teal = color("Lagoon", [0.015, 0.38, 0.38, 1.], [0.; 3]);
    let white = color("Porcelain", [0.86, 0.896, 0.85, 1.], [0.; 3]);
    let orange = color("Signal", [0.98, 0.185, 0.018, 1.], [0.; 3]);
    let cyan = color("Pulse", [0.065, 0.89, 0.94, 1.], [0.02, 0.87, 1.08]);
    let width = count.max(1) as f32 * SPACING;
    let mut block = |name: &str,
                     xyz: [f32; 3],
                     size: [f32; 3],
                     material: AssetId,
                     body: Option<BodyKind>|
     -> Result<()> {
        let scale = Vec3::from_array(size);
        let world_position = Vec3::from_array(xyz).as_dvec3();
        let mut tags = T::VISIBLE | T::CAST_SHADOW | T::SPATIALLY_LOADED;
        if body.is_some() {
            tags |= T::PHYSICS_CAPABLE | T::PHYSICS_ACTIVE;
        }
        let id = engine.world().spawn(EntitySpawnDesc {
            name: name.into(),
            world_position,
            scale,
            bounds_radius: scale.length() * 0.5,
            tags,
            mesh: cube,
            material,
            ..Default::default()
        })?;
        if let Some(kind) = body {
            engine.register_physics_body(box_body(id, kind, world_position, scale));
        }
        Ok(())
    };
    let solid = Some(BodyKind::Static);
    block("Deck", [0., -0.26, 0.], [width + 11., 0.5, 32.], ink, solid)?;
    block("Track", [0., -0.07, 0.], [width, 0.14, 29.], navy, solid)?;
    for i in 0..=count {
        let x = i as f32 * SPACING - width * 0.5;
        block("Lane", [x, 0.003, 0.], [0.036, 0.005, 29.], white, None)?;
    }
    for sign in [-1., 1.] {
        block(
            "Finish",
            [0., 0.004, 11. * sign],
            [width, 0.005, 0.1],
            orange,
            None,
        )?;
        block(
            "Shoulder",
            [sign * (width * 0.5 + 0.21), 0., 0.],
            [0.24, 0.025, 29.],
            teal,
            None,
        )?;
        for j in -13..=13 {
            block(
                "Metre",
                [sign * (width * 0.5 + 0.52), 0., j as f32],
                [if j % 5 == 0 { 0.3 } else { 0.12 }, 0.022, 0.04],
                white,
                None,
            )?;
        }
        block(
            "End strip",
            [0., 0., sign * 15.5],
            [width + 11., 0.25, 0.18],
            cyan,
            None,
        )?;
    }
    for (i, (z, h, d)) in course::GATES.into_iter().enumerate() {
        let mat = [teal, orange, teal][i];
        block("Gate", [0., h * 0.5, z], [width, h, d], mat, solid)?;
        block(
            "Coping",
            [0., h - 0.044, z],
            [width + 0.014, 0.09, d + 0.014],
            white,
            None,
        )?;
        block(
            "Footing",
            [0., 0.05, z],
            [width + 0.018, 0.1, d + 0.018],
            ink,
            None,
        )?;
        for k in 0..=i {
            block(
                "Gate index",
                [0., h - 0.18 - k as f32 * 0.094, z],
                [width + 0.024, 0.039, d + 0.023],
                ink,
                None,
            )?;
        }
    }
    for i in 0..4 {
        block(
            "Terrace",
            [-width * 0.5 - 3.75 - i as f32 * 1.1, -0.09, 0.],
            [1.12, 0.92 + i as f32 * 0.87, 36.],
            [teal, navy, teal, navy][i],
            None,
        )?;
    }
    // A free rigid ball strikes the outermost runner before launch. Only a
    // contact reported by the solver can drive the animation hit layer.
    if count > 0 {
        let x = lane(0, count);
        let position = DVec3::new(f64::from(x) - 1.74, 1.64, course::START as f64);
        let entity = engine.world().spawn(EntitySpawnDesc {
            name: "Contact test ball".into(),
            world_position: position,
            scale: Vec3::splat(0.32),
            bounds_radius: 0.16,
            mesh: reg
                .insert_named("relay/ball", primitives::uv_sphere(20, 16))
                .id,
            material: orange,
            tags: T::VISIBLE | T::CAST_SHADOW | T::SPATIALLY_LOADED | T::MOVABLE | T::DYNAMIC_BODY,
            ..Default::default()
        })?;
        engine.register_physics_body(contact_ball(entity, position));
    }
    let bank = Arc::new(MotionBank::load_from_dir(&assets.join("motion"))?);
    let (skeleton, meshes) = runner::runner(&bank)?;
    let rig = reg.insert_named("relay.skeleton", skeleton);
    let skel_id = rig.id;
    install_locomotion(engine, Arc::clone(&bank), Some(rig));
    let ids: Vec<_> = meshes
        .into_iter()
        .enumerate()
        .map(|(i, m)| reg.insert_named(&format!("relay-shell-{i}"), m).id)
        .collect();
    let mount = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    for i in 0..count {
        let x = lane(i, count);
        let pos = DVec3::new(x as f64, 0., course::START as f64);
        let mut root = None;
        for (&mesh, material) in ids.iter().zip([white, ink, orange, cyan]) {
            let id = engine.world().spawn(EntitySpawnDesc {
                name: format!("Relay {:02}", i + 1),
                world_position: pos,
                rotation: mount,
                tags: T::VISIBLE
                    | T::CAST_SHADOW
                    | T::MOVABLE
                    | T::SPATIALLY_LOADED
                    | T::HAS_SKELETON
                    | T::UAF_ACTIVE,
                mesh,
                material,
                skeleton: skel_id,
                bounds_radius: 1.6,
                ..Default::default()
            })?;
            if let Some(parent) = root {
                engine.world().scene_graph.attach(id, parent);
            } else {
                root = Some(id);
            }
        }
        let entity = root.unwrap();
        engine.add_agent(NpcAgent {
            entity,
            mover: MoverComponent::new(entity, pos, Quat::IDENTITY),
            uaf: UafInstance::new(entity, bank.bone_names.len(), i as f32 * 0.07, false),
            mesh_root_rot: mount,
            behavior: Box::new(course::Runner::new(x, (i % 6) as f32 * 0.20)),
            warp_targets: vec![],
        });
    }
    let tags = T::LIGHT | T::LIGHT_INFINITE | T::PERSISTENT;
    let sun_entity = engine.world().spawn(EntitySpawnDesc {
        tags,
        light: Some(
            LightComponent::directional([1., 0.95, 0.90], 2.20, 0.30, 0.).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;
    let sky_fill_entity = engine.world().spawn(EntitySpawnDesc {
        tags,
        rotation: LightComponent::aiming_rotation(Vec3::new(0.35, -0.86, -0.28).normalize()),
        light: Some(LightComponent::directional(
            [0.52, 0.72, 1.0],
            0.45,
            1.0,
            0.80,
        )),
        ..Default::default()
    })?;
    Ok(SceneLightRig {
        sun_entity,
        sky_fill_entity,
        uplight_entities: vec![],
        beacon_entities: vec![],
        audit_shots: scene_shared::DEFAULT_AUDIT_SHOTS,
        hour: 14.2,
        cycle_seconds: 99999.,
        video_cycle_multiplier: 999.,
        min_video_cycle_seconds: 99999.,
    })
}
