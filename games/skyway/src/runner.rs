use crate::{
    course,
    movement::{RUN_SPEED, Traversal},
};
use anyhow::{Context, Result, ensure};
use engine_sim::{
    AgentBehavior, AgentMotion, AgentPart, AgentUpdate, NpcAgent, SceneBuilder, SceneControls,
    authoring::*,
};
use glam::{Quat, Vec3};
use std::{path::Path, sync::Arc};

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
                look_dir: input.forward,
                actions: input.actions,
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

/// Measure the same model-space joints the skinned meshes consume. A changing
/// cursor alone cannot distinguish a successful run from a looping idle clip.
pub(super) struct RunnerRig {
    bank: Arc<MotionBank>,
    joints: [(usize, Vec3); 4],
}

impl RunnerRig {
    fn bind(bank: Arc<MotionBank>, rig: &SkeletonAsset) -> Result<Self> {
        let joint = |name: &str| -> Result<_> {
            let id = rig
                .joint_names
                .iter()
                .position(|n| n == name)
                .with_context(|| format!("runner is missing joint {name}"))?;
            let bind = rig.inverse_bind_matrices[id].inverse().w_axis.truncate();
            ensure!(bind.is_finite(), "runner has invalid bind pose for {name}");
            Ok((id, bind))
        };
        Ok(Self {
            bank,
            joints: [
                joint("foot_l")?,
                joint("foot_r")?,
                joint("hand_l")?,
                joint("hand_r")?,
            ],
        })
    }

    pub(super) fn inspect(&self, uaf: &UafInstance) -> serde_json::Value {
        let clip = self
            .bank
            .clips()
            .iter()
            .find(|(range, _)| range.contains(&uaf.current_sample))
            .map(|(_, name)| name);
        let [left, right, lh, rh] = self
            .joints
            .map(|(id, bind)| uaf.palette.get(id).map(|skin| skin.transform_point3(bind)));
        serde_json::json!({
            "state": uaf.graph.state,
            "base_clip": clip,
            "feet_dz_m": left.zip(right).map(|(l, r)| l.z - r.z),
            "ankles_y_m": left.zip(right).map(|(l, r)| [l.y, r.y]),
            "hands_dz_m": lh.zip(rh).map(|(l, r)| l.z - r.z),
        })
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
    let motion = root.join("skyway/runner");
    for name in ["jump", "dash", "slide", "mantle"] {
        let path = motion.join("traversal").join(format!("{name}.bin"));
        let file = std::fs::metadata(&path)
            .with_context(|| format!("runner needs the {name} track at {}", path.display()))?;
        ensure!(file.is_file(), "expected a file at {}", path.display());
    }
    let bank = Arc::new(MotionBank::load_from_dir(&motion)?);
    let profile = bank
        .profile
        .as_ref()
        .context("runner needs a motion profile")?;
    ensure!(
        profile
            .actions
            .get("mantle")
            .is_some_and(|a| a.motion.is_some())
            && profile
                .actions
                .get("jump")
                .is_some_and(|a| a.flight.is_some()),
        "runner needs a mantle root track and a jump flight window"
    );
    for family in ["idle", "walk", "run"] {
        ensure!(
            bank.sample_range_by_prefix(family).is_some(),
            "runner needs a {family} clip"
        );
    }
    let bones = bank.bone_names.len();
    let skeleton = assets.get(rig).context("missing runner skeleton")?;
    ensure!(
        skeleton.joint_names.len() == bones
            && bank
                .bone_names
                .iter()
                .all(|n| skeleton.joint_names.contains(n)),
        "runner skeleton does not match motion bank"
    );
    builder
        .world()
        .insert_resource(RunnerRig::bind(Arc::clone(&bank), &skeleton)?);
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
    let mover = movement_controller(entity, feet);
    let mut uaf = UafInstance::new(entity, bones, 0., false);
    // Scale the baked stride to the mover, including partial analogue stick input.
    uaf.wanted_play_rate = Some((0.45, 1.65));
    builder.add_agent(NpcAgent {
        entity,
        mover,
        mesh_root_rot: Quat::IDENTITY,
        uaf,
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

pub(super) fn movement_controller(entity: EntityId, feet: glam::DVec3) -> MoverComponent {
    let mut mover = MoverComponent::new(entity, feet, Quat::from_rotation_y(std::f32::consts::PI));
    mover.capsule_radius = 0.33;
    mover.capsule_half_height = 0.49;
    mover.set_speeds(RUN_SPEED, RUN_SPEED);
    mover.jump_speed = 6.4;
    mover.set_policy(Some(Box::<Traversal>::default()));
    mover.set_gravity(-18.);
    mover
}
