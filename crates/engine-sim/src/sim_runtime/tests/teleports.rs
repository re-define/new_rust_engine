use super::*;
use engine_physics::{BodyKind, PhysicsSceneQuery, PhysicsShape};

#[test]
fn paused_teleport_releases_world_anchors_without_advancing_the_pose() -> Result<()> {
    let (mut sim, cam) = mixed_actor_scene()?;
    let ordinary = sim.agent_ids()[0];
    let fixed = sim.agent_ids()[2];
    sim.world
        .component_mut::<UafInstance>(fixed)
        .unwrap()
        .enable_simulation(engine_uaf::GraphDrive::FollowMover);
    sim.step_cpu(cam.clone(), FrameInput::BENCHMARK)?;
    let actors = [ordinary, fixed];
    let before = actors.map(|id| sim.agent(id).unwrap().uaf.palette.clone());
    for id in actors {
        let feet = sim.agent(id).unwrap().mover.state.position;
        let pose = sim.world.component_mut::<UafInstance>(id).unwrap();
        pose.foot_lock_world[0] = Some(feet + DVec3::X * 0.1);
        pose.foot_lock_blend[0] = 1.;
        pose.contacts.weights[0] = 0.75;
        // A short correction stays within the normal IK reach limit.
        sim.world
            .component_mut::<MoverComponent>(id)
            .unwrap()
            .teleport(feet + DVec3::X * 0.04);
    }
    let out = sim.step_cpu(cam, FrameInput::interactive(0.1, 0.))?;
    assert_eq!(out.time.steps.count, 0);
    assert_eq!(sim.evaluated_poses, 0);
    for (id, palette) in actors.into_iter().zip(before) {
        let pose = sim.agent(id).unwrap().uaf;
        assert!(!palette.is_empty());
        assert_eq!(pose.palette, palette);
        assert_eq!(pose.foot_lock_world, [None; 2]);
        assert_eq!(pose.foot_lock_blend, [0.; 2]);
        assert_eq!(pose.contacts.weights, [0.; 4]);
    }
    Ok(())
}

pub(super) fn add_bone(sim: &mut SimRuntime, owner: EntityId, kind: BodyKind) -> Result<EntityId> {
    let position = sim.world.world_position(owner).unwrap();
    let rotation = Quat::from_rotation_z(0.73);
    let tag = if kind == BodyKind::Kinematic {
        EntityTags::KINEMATIC
    } else {
        EntityTags::DYNAMIC_BODY
    };
    let entity = sim.world.spawn(engine_world::EntitySpawnDesc {
        world_position: position,
        rotation,
        tags: EntityTags::SPATIALLY_LOADED | EntityTags::MOVABLE | tag,
        ..Default::default()
    })?;
    sim.world.insert_component(
        entity,
        crate::BoneCollider {
            owner,
            joint: 0,
            weight: 1.,
            stiffness: 0.,
            damping: 0.,
        },
    );
    sim.register_physics_body(PhysicsBodySpawn {
        entity,
        kind,
        position,
        rotation,
        shape: PhysicsShape::cuboid([0.08; 3]),
        mass: 1.,
        friction: 0.5,
        restitution: 0.,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    Ok(entity)
}

#[test]
fn paused_teleport_carries_frozen_bone_colliders_through_the_next_solve() -> Result<()> {
    let (mut sim, cam) = mixed_actor_scene()?;
    let owners = [sim.agent_ids()[0], sim.agent_ids()[2]];
    let bones = [
        add_bone(&mut sim, owners[0], BodyKind::Kinematic)?,
        add_bone(&mut sim, owners[1], BodyKind::Dynamic)?,
    ];
    let paused = FrameInput::interactive(0.1, 0.);
    for _ in 0..2 {
        let out = sim.step_cpu(cam.clone(), paused)?;
        sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
    }
    let old = bones.map(|id| sim.world.spatial_sample(id).unwrap());
    assert!(old[1].rotation.dot(Quat::IDENTITY).abs() < 0.99);
    // Cross the x=0 cell boundary without leaving either activation band.
    let shift = DVec3::NEG_X * 8.;
    for id in owners {
        let mover = sim.world.component_mut::<MoverComponent>(id).unwrap();
        mover.teleport(mover.state.position + shift);
    }
    for migrations in [2, 0] {
        let out = sim.step_cpu(cam.clone(), paused)?;
        assert_eq!(sim.evaluated_poses, 0);
        assert_eq!(out.stream.migrations_this_frame, migrations);
        let view = sim.world.resource::<SceneQueries>().unwrap().spatial.view();
        for (bone, from) in bones.into_iter().zip(old) {
            let target = from.position + shift;
            let mut hits = Vec::new();
            view.overlap_sphere(target, 0.02, None, &mut hits);
            assert!(hits.contains(&bone), "bone {bone:?} missing at {target}");
            view.overlap_sphere(from.position, 0.02, None, &mut hits);
            assert!(!hits.contains(&bone), "old collider for {bone:?}");
            let current = sim.world.spatial_sample(bone).unwrap();
            assert!(current.position.distance(target) < 1e-5);
            assert!(current.rotation.dot(from.rotation).abs() > 0.99999);
            assert_eq!(
                sim.world.location(bone).unwrap().chunk_coord(),
                sim.world.chunk_coord_for_pos(target)
            );
        }
        sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
    }
    // The first resumed blend reads the previous asynchronous solve. Express
    // it relative to the relocated root, or the entire shift leaks into skinning.
    let out = sim.step_cpu(cam, FrameInput::BENCHMARK)?;
    assert!(out.time.steps.count > 0);
    let hip = sim.animation.physical[&owners[1]].previous[0];
    assert!(hip.w_axis.x.abs() < 0.1, "incorrect local hip {hip:?}");
    Ok(())
}
