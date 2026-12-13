use super::*;
use engine_mover::{ModeId, MoverComponent, MoverInputCmd};
use engine_runtime::{
    AgentPolicy, NpcAgent,
    runtime::{AgentBehavior, AgentMotion, AgentUpdate},
};
use engine_uaf::{MotionBank, MotionWarpingTrait, TraitStack, UafInstance, WarpMode, WarpWindow};
use std::sync::Arc;

pub const GATES: [(f32, f32, f32); 3] = [(-3., 0.43, 0.38), (6., 1.24, 0.44), (17., 0.84, 0.46)];

struct Patrol {
    lane: f32,
    direction: f32,
    second: bool,
    home: DVec3,
}
impl AgentBehavior for Patrol {
    fn parallel_safe(&self) -> bool {
        true
    }
    fn update(&mut self, a: AgentUpdate<'_>) -> AgentMotion {
        let state = &a.mover.state;
        if state.position.y < -2.5 {
            return AgentMotion {
                teleport: Some(self.home),
                ..Default::default()
            };
        }
        let z = state.position.z as f32;
        if z > 216. {
            self.direction = -1.;
        }
        if z < -47. {
            self.direction = 1.;
        }
        let heading = Vec3::Z * self.direction;
        let distance = |i: usize| (GATES[i].0 - z) * self.direction;
        let mut jump = false;
        if state.grounded && state.active_mode == ModeId::Walking {
            self.second = (0.3..2.05).contains(&distance(1));
            jump = self.second || (0.3..1.18).contains(&distance(0));
        } else if self.second && state.jumps == 1 && state.mode_time >= 0.28 {
            jump = true;
            self.second = false;
        }
        let steer = Vec3::X * (self.lane - state.position.x as f32).clamp(-0.5, 0.5);
        AgentMotion {
            input: MoverInputCmd {
                move_intent: (heading + steer).normalize(),
                look_dir: heading,
                sprint_down: true,
                jump_pressed: jump,
                vault_pressed: state.grounded && (1.22..1.68).contains(&distance(2)),
                ..Default::default()
            },
            speeds: Some((1.35, 3.15)),
            ..Default::default()
        }
    }
}

pub fn build(engine: &mut SceneBuilder, assets: &Path, count: usize) -> Result<()> {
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
        let column = i % 6;
        let x = (column as f32 - 2.5) * 1.45;
        let row = i / 6;
        let z = if row < 5 {
            -9. - row as f32 * 3.6
        } else {
            25. + (row - 5) as f32
                * (183. / count.div_ceil(6).saturating_sub(5).max(1) as f32).min(3.05)
        };
        let home = Vec3::new(x, 0., z + 0.25 * (column % 3) as f32).as_dvec3();
        let mut root = None;
        for (&mesh, material) in shell.iter().zip([
            if column % 2 == 0 { jade } else { chalk },
            iron,
            copper,
            jade,
        ]) {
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
            behavior: Box::new(Patrol {
                lane: x,
                direction: 1.,
                second: false,
                home,
            }),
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
