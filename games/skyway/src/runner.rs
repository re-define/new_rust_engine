use crate::{
    course,
    movement::{RUN_SPEED, Traversal},
};
use anyhow::{Context, Result, ensure};
use engine_sim::{
    AgentBehavior, AgentMotion, AgentPart, AgentUpdate, AnimationModule, NpcAgent, SceneBuilder,
    SceneControls, authoring::*,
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
    joints: [VariableHandle; 4],
}

impl RunnerRig {
    fn bind(
        bank: Arc<MotionBank>,
        rig: &SkeletonAsset,
        entity: EntityId,
    ) -> Result<(Self, AnimationModule)> {
        let names = ["foot_l", "foot_r", "hand_l", "hand_r"];
        let mut spec = UafModuleSpec::default_character();
        spec.name = "Runner".into();
        for name in names {
            spec.variables.insert(
                name.into(),
                VariableSpec {
                    scope: VariableScope::Output,
                    default: VariableValue::Vec3(Vec3::ZERO),
                },
            );
        }
        let module = Arc::new(UafModule::compile(spec)?);
        let joints = names.map(|name| module.variables().handle(name).expect("declared joint"));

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
        let [lf, rf, lh, rh] = names.map(joint);
        let sources = [lf?, rf?, lh?, rh?];
        let instance = UafModuleInstance::new(entity, module, ModuleInitMethod::InitializeAndRun);
        let tick = AnimationModule::new(instance, move |ctx, mut frame| {
            match ctx.event_name {
                ModuleEventKind::INITIALIZE => {
                    // Scale the baked stride to partial analogue stick input.
                    frame
                        .presentation_inputs()
                        .context("runner needs a presentation graph")?
                        .wanted_play_rate = Some((0.45, 1.65));
                }
                ModuleEventKind::POST_PHYSICS => {
                    let skin = frame.palette.context("runner needs a published skin")?;
                    for ((id, bind), handle) in sources.into_iter().zip(joints) {
                        let matrix = skin
                            .get(id)
                            .context("runner joint outside published skin")?;
                        ctx.set_var(handle, VariableValue::Vec3(matrix.transform_point3(bind)))?;
                    }
                }
                _ => {}
            }
            Ok(())
        });
        Ok((Self { bank, joints }, tick))
    }

    pub(super) fn inspect(&self, uaf: &UafInstance, tick: &AnimationModule) -> serde_json::Value {
        let clip = self
            .bank
            .clips()
            .iter()
            .find(|(range, _)| range.contains(&uaf.current_sample))
            .map(|(_, name)| name);
        let vars = tick.instance().variables();
        let [left, right, lh, rh] = self.joints.map(|handle| {
            tick.last_frame()?;
            if let VariableValue::Vec3(point) = vars.get_published(handle)? {
                Some(*point)
            } else {
                None
            }
        });
        serde_json::json!({
            "published_frame": tick.last_frame(),
            "module_ticks": vars.output_revision(),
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
    let motion = Path::new("skyway/runner");
    let bank = Arc::new(MotionBank::load_from_assets(root, motion)?);
    for name in ["jump", "dash", "slide", "mantle"] {
        let path = motion.join("traversal").join(format!("{name}.bin"));
        ensure!(
            bank.asset_inputs()?.any(|(input, _, _)| input == path),
            "runner needs the {name} track at {}",
            path.display()
        );
    }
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
    let (outputs, tick) = RunnerRig::bind(Arc::clone(&bank), &skeleton, entity)?;
    builder.set_locomotion_for_skeleton(rig, bank, TraitStack::default());
    builder.world().insert_resource(outputs);
    ensure!(
        builder.world().insert_component(entity, tick),
        "cannot install runner animation module"
    );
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
