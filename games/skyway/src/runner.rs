use crate::course;
use anyhow::{Context, Result, ensure};
use engine_sim::{
    AgentBehavior, AgentMotion, AgentPart, AgentUpdate, NpcAgent, SceneBuilder, SceneControls,
    authoring::*,
};
use glam::{Quat, Vec3};
use std::{path::Path, sync::Arc};

/// Project-owned action slot in the actor's PlayerInput.
pub const JUMP: u32 = 0;

/// Player intent is written in PreMovement. The fixed-step controller consumes
/// it here, so collision and pose evaluation stay on the engine's normal path.
struct Controller;
impl AgentBehavior for Controller {
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let Some(input) = agent.player else {
            return AgentMotion::default();
        };
        let intent =
            input.forward * input.movement.y + input.forward.cross(Vec3::Y) * input.movement.x;
        AgentMotion {
            input: MoverInputCmd {
                move_intent: intent,
                look_dir: intent.normalize_or_zero(),
                jump_pressed: input.pressed(JUMP),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn spawn(builder: &mut SceneBuilder<'_>, root: &Path) -> Result<EntityId> {
    let assets = builder.assets();
    let model = load_gltf_scene(
        &assets,
        "relay/runner",
        &root.join("afterlight/dispatch.glb"),
        ShadingModel::PBR,
    )?;
    let rig = *model.skeletons.first().context("runner has no skeleton")?;
    let bank = Arc::new(MotionBank::load_from_dir(
        &root.join("afterlight/dispatch"),
    )?);
    let bones = bank.bone_names.len();
    ensure!(
        assets.get(rig).is_some_and(|s| s.joint_names.len() == bones
            && bank.bone_names.iter().all(|n| s.joint_names.contains(n))),
        "runner skeleton does not match motion bank"
    );
    builder.set_locomotion_for_skeleton(rig, bank, TraitStack::default());

    let feet = course::center(0);
    let mut actor = None;
    for part in model.instances {
        let id = builder.world().spawn(EntitySpawnDesc {
            name: part.name,
            world_position: feet,
            rotation: Quat::from_rotation_y(std::f32::consts::PI),
            mesh: part.mesh.id,
            material: part.material.id,
            skeleton: rig.id,
            tags: EntityTags::SPATIALLY_LOADED
                | EntityTags::VISIBLE
                | EntityTags::CLUSTER_LOD
                | EntityTags::CAST_SHADOW
                | EntityTags::HAS_SKELETON
                | EntityTags::MOVABLE,
            bounds_radius: 2.1,
            ..Default::default()
        })?;
        if let Some(parent) = actor {
            builder.world().insert_bundle(
                id,
                (
                    AgentPart(parent),
                    SkinComponent {
                        pose_source: parent,
                    },
                ),
            );
        } else {
            actor = Some(id);
        }
    }
    let entity = actor.context("empty runner model")?;
    let mut mover = MoverComponent::new(entity, feet, Quat::from_rotation_y(std::f32::consts::PI));
    mover.capsule_radius = 0.33;
    mover.capsule_half_height = 0.49;
    mover.set_speeds(7.5, 7.5);
    mover.jump_speed = 6.4;
    mover.set_gravity(-18.);
    builder.add_agent(NpcAgent {
        entity,
        mover,
        mesh_root_rot: Quat::IDENTITY,
        uaf: UafInstance::new(entity, bones, 0., false),
        warp_targets: vec![],
        behavior: Box::new(Controller),
    });
    let focus = feet + glam::DVec3::Y * 1.2;
    builder.world().insert_resource(SceneControls::new(
        entity,
        (focus + glam::DVec3::new(0., 2.45, 5.2), focus),
        ["WASD / LEFT STICK", "SPACE / A", "P / START"],
    ));
    Ok(entity)
}
