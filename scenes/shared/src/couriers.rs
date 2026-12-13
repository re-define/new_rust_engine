use super::*;
use engine_mover::MoverComponent;
use engine_runtime::{AgentPolicy, NpcAgent, runtime::AgentBehavior};
use engine_uaf::{MotionBank, MotionWarpingTrait, TraitStack, UafInstance, WarpMode, WarpWindow};
use std::sync::Arc;

use engine_physics::JointLink;
pub struct Courier {
    pub home: DVec3,
    pub jade: bool,
    pub behavior: Box<dyn AgentBehavior>,
}

pub fn spawn(
    engine: &mut SceneBuilder,
    assets: &Path,
    count: usize,
    plan: impl Fn(usize) -> Courier,
) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    let reg = engine.assets();
    let bank = Arc::new(MotionBank::load_from_dir(&assets.join("motion"))?);
    let (skeleton, shells) = super::mannequin::mannequin(&bank)?;
    let bind: Vec<_> = skeleton
        .inverse_bind_matrices
        .iter()
        .map(|m| m.inverse())
        .collect();
    let rig = reg.insert_named("Courier skeleton", skeleton);
    let mut warper = MotionWarpingTrait::default();
    warper
        .windows
        .push(WarpWindow::new("VaultApex", 0.28, 0.78, WarpMode::SkewWarp));
    engine.set_locomotion(
        bank.clone(),
        Some(rig),
        TraitStack::default_locomotion(warper),
    );
    let shell: Vec<_> = shells
        .into_iter()
        .enumerate()
        .map(|(i, m)| reg.insert_named(&format!("courier-{i}"), m).id)
        .collect();
    let iron = paint(&reg, "Iron", [0.02, 0.03, 0.046, 1.], 0.4);
    let copper = paint(&reg, "Copper", [0.91, 0.34, 0.055, 1.], 0.38);
    let jade = paint(&reg, "Jade", [0.035, 0.32, 0.29, 1.], 0.3);
    let chalk = paint(&reg, "Chalk", [0.71, 0.69, 0.54, 1.], 0.12);
    let mount = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    for i in 0..count {
        let Courier {
            home,
            jade: wears_jade,
            behavior,
        } = plan(i);
        let mut root = None;
        for (&mesh, material) in
            shell
                .iter()
                .zip([if wears_jade { jade } else { chalk }, iron, copper, jade])
        {
            let id = engine.world().spawn(EntitySpawnDesc {
                name: format!("Courier {i}"),
                world_position: home,
                rotation: mount,
                mesh,
                material,
                skeleton: rig.id,
                tags: T::SPATIALLY_LOADED
                    | T::VISIBLE
                    | T::MOVABLE
                    | T::CAST_SHADOW
                    | T::HAS_SKELETON,
                bounds_radius: 1.7,
                ..Default::default()
            })?;
            if let Some(parent) = root {
                engine.world().attach(id, parent);
                engine.world().insert_bundle(
                    id,
                    (
                        engine_runtime::AgentPart(parent),
                        engine_world::SkinComponent {
                            pose_source: parent,
                        },
                    ),
                );
            } else {
                root = Some(id);
            }
        }
        let entity = root.unwrap();
        engine.add_agent(NpcAgent {
            entity,
            mover: MoverComponent::new(entity, home, Quat::IDENTITY),
            mesh_root_rot: mount,
            uaf: UafInstance::new(entity, bank.bone_names.len(), i as f32 * 0.07, false),
            warp_targets: vec![],
            behavior,
        });
        if i == 0 {
            let mut parent = None;
            for joint in [6usize, 7] {
                let (_, q, t) = bind[joint].to_scale_rotation_translation();
                let position = home + (mount * t).as_dvec3();
                let (kind, tag) = if parent.is_some() {
                    (BodyKind::Dynamic, T::DYNAMIC_BODY)
                } else {
                    (BodyKind::Kinematic, T::KINEMATIC)
                };
                let bone = engine.world().spawn(EntitySpawnDesc {
                    name: format!("Courier arm {joint}"),
                    world_position: position,
                    rotation: mount * q,
                    tags: T::PERSISTENT | T::MOVABLE | tag,
                    ..Default::default()
                })?;
                let mut proxy = body(
                    bone,
                    kind,
                    position,
                    ColliderShape::Sphere { radius: 0.078 },
                );
                proxy.rotation = mount * q;
                engine.register_physics_body(proxy);
                engine.world().insert_component(
                    bone,
                    engine_runtime::BoneCollider {
                        owner: entity,
                        joint,
                        weight: 0.32,
                        stiffness: 85.,
                        damping: 13.,
                    },
                );
                if let Some(id) = parent {
                    let anchor = bind[6].inverse().transform_point3(t);
                    engine.world().insert_component(
                        bone,
                        JointLink {
                            parent: id,
                            parent_anchor: anchor,
                            child_anchor: Vec3::ZERO,
                            angular_limit: None,
                        },
                    );
                }
                parent = Some(bone);
            }
        }
        if i >= 24 {
            engine.world().insert_component(
                entity,
                AgentPolicy {
                    enabled: true,
                    max_pose_hz: 30.,
                },
            );
        }
    }
    Ok(())
}
