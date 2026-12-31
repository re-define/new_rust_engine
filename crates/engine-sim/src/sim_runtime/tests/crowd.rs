//! Drive the production animation, publication and attachment stages with
//! exact clocks and ground contacts, independently of physics variability.
use super::*;
use engine_world::{BoneSocketAttachment, EntitySpawnDesc, SkeletonComponent};

#[test]
fn scene_radius_gates_throttling_without_overriding_screen_size_or_critical_moves() -> Result<()> {
    use engine_physics::{BodyKind, PhysicsShape};
    let (mut sim, mut camera) = mixed_actor_scene()?;
    let id = sim.agent_ids()[0];
    camera.world_pos = DVec3::Z * 24.;
    camera.height = 128;
    let floor = sim.world.spawn(EntitySpawnDesc {
        world_position: DVec3::NEG_Y * 0.5,
        tags: EntityTags::PERSISTENT | EntityTags::PHYSICS_CAPABLE,
        ..Default::default()
    })?;
    sim.register_physics_body(PhysicsBodySpawn {
        entity: floor,
        kind: BodyKind::Static,
        position: DVec3::NEG_Y * 0.5,
        rotation: Quat::IDENTITY,
        shape: PhysicsShape::cuboid([20., 0.5, 20.]),
        mass: 0.,
        friction: 0.8,
        restitution: 0.,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    let mut policy = sim.simulation();
    for (radius, expected) in [(32., 0.), (12., 1. / 15.), (32., 0.)] {
        policy.animation.reduced_rate_m = radius;
        sim.set_simulation(policy)?;
        for _ in 0..5 {
            let out = sim.step_cpu(camera.clone(), FrameInput::BENCHMARK)?;
            sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
        }
        let actor = sim.agent(id).unwrap();
        assert!(actor.mover.state.grounded);
        assert_eq!(actor.uaf.cadence_interval(), expected, "radius {radius}");
    }
    let mid = 1. / 30.;
    let slow = 1. / 15.;
    assert_eq!(pose_interval(10., 32., 32., false, slow), 0.);
    assert_eq!(pose_interval(10., 32.01, 32., true, slow), 0.);
    for (height, previous, expected) in [
        (49., slow, 0.),
        (45., 0., 0.),
        (45., mid, mid),
        (18., mid, mid),
        (18., slow, slow),
        (16., mid, slow),
    ] {
        assert_eq!(pose_interval(height, 32.01, 32., false, previous), expected);
    }
    Ok(())
}

fn actors(custom: bool) -> Result<(SimRuntime, CameraSnapshot, [EntityId; 3])> {
    let (mut sim, mut camera) = mixed_actor_scene()?;
    camera.world_pos = DVec3::Z * 72.;
    let dir = tempfile::tempdir()?;
    let bones = ["hips", "spine", "shoulder", "elbow", "hand"];
    std::fs::write(
        dir.path().join("bank.json"),
        serde_json::json!({"version":1,"fps":30,"bones":bones,
            "clips":[{"name":"walk_01","frames":192,"looped":true}]})
        .to_string(),
    )?;
    let mut bytes = Vec::new();
    for i in 0..192 {
        bytes.extend([0u8; 28 * 4]);
        for rotation in [
            Quat::from_rotation_y(i as f32 * 0.01),
            Quat::IDENTITY,
            Quat::IDENTITY,
            Quat::from_rotation_z(0.4),
            Quat::from_rotation_x(0.6),
        ] {
            bytes.extend(rotation.to_array().into_iter().flat_map(f32::to_le_bytes));
        }
    }
    std::fs::write(dir.path().join("poses.bin"), bytes)?;
    let mut bank = MotionBank::load_from_dir(dir.path())?;
    // Zero binary samples otherwise count as permanently planted feet.
    for pose in &mut bank.poses {
        pose.planted = [false; 2];
    }
    bank.poses[11].planted = [true, false];
    if custom {
        bank.set_evaluation_graph(
            br#"{"root":"gesture","nodes":[
            {"id":"gesture","op":"sequence","clip":"walk_01",
             "timeline":{"notifies":[{"name":"signal","phase":0.003}]}}
        ]}"#,
        )?;
    }
    let skeleton = sim.assets.insert_named(
        "crowd/arm",
        SkeletonAsset {
            name: "arm".into(),
            joint_names: bank.bone_names.clone(),
            parents: vec![None, Some(0), Some(1), Some(2), Some(3)],
            bind_local_transforms: vec![Mat4::IDENTITY; 5],
            inverse_bind_matrices: vec![Mat4::IDENTITY; 5],
        },
    );
    sim.locomotion_sets
        .insert(skeleton.id, (Arc::new(bank), TraitStack::default()));
    let ids = [0, 2, 4].map(|i| sim.agent_ids()[i]);
    for (index, id) in [0, 2, 4].into_iter().zip(ids) {
        sim.world.component_mut::<SkeletonComponent>(id).unwrap().0 = skeleton.id;
        *sim.world.component_mut::<UafInstance>(id).unwrap() = UafInstance::new(id, 5, 0., false);
        sim.animation.inputs.push(ActorInput {
            index,
            position: sim.world.world_position(id).unwrap(),
            rotation: Quat::IDENTITY,
            mesh_rotation: Quat::IDENTITY,
            clip: Some(("walk", 1.28)),
            cold: false,
            mover_active: true,
            skeleton: skeleton.id,
            prediction: Default::default(),
            physics: PhysicsAnimFeedback {
                grounded: true,
                velocity: Vec3::Z * 1.28,
                ..Default::default()
            },
            targets: 0..0,
            interval: 1. / 30.,
            reset: false,
        });
    }
    tick(&mut sim, &camera)?;
    Ok((sim, camera, ids))
}

fn tick(sim: &mut SimRuntime, camera: &CameraSnapshot) -> Result<Vec<Mat4>> {
    sim.animation.events.clear();
    let input = if sim.animation.inputs.is_empty() {
        FrameInput::interactive(0.1, 0.)
    } else {
        FrameInput::offline(30)?
    };
    let ctx = SystemContext {
        time: sim.clock.advance(input),
        step_id: None,
        simulation_origin: DVec3::ZERO,
    };
    let mut prepare = |_: &mut CameraSnapshot, _: u64| {};
    let mut frame = Frame::new(
        ctx,
        camera,
        Default::default(),
        None,
        false,
        Default::default(),
        &mut prepare,
    );
    sim.evaluate_animation(&mut frame)?;
    sim.publish_poses(&mut frame)?;
    sim.attach_sockets(&mut frame)?;
    Ok(frame.skins)
}

#[test]
fn shared_stride_keeps_per_actor_footsteps_phase_and_history_on_exit() -> Result<()> {
    let (mut sim, camera, [leader, opposite, follower]) = actors(false)?;
    for (id, sample, fraction) in [(leader, 10, 0.), (opposite, 16, 0.), (follower, 10, 0.1)] {
        let actor = sim.world.component_mut::<UafInstance>(id).unwrap();
        actor.current_sample = sample;
        actor.sample_fraction = fraction;
    }
    let skins = tick(&mut sim, &camera)?;
    let published = &sim.animation.publication;
    assert_eq!(published.stats.crowd_aliased, 1);
    assert_ne!(
        published.current.get(&leader).unwrap(),
        published.current.get(&opposite).unwrap()
    );
    assert_eq!(
        published.current.get(&leader).unwrap(),
        published.current.get(&follower).unwrap()
    );
    let offset = published.current.get(&leader).unwrap().0 as usize;
    let displayed = &skins[offset..offset + 5];
    let actor = sim.agent(follower).unwrap().uaf;
    assert_eq!(actor.palette, displayed);
    assert_eq!(actor.current_sample, 11);
    assert!((actor.sample_fraction - 0.1).abs() < 1e-5);
    assert_eq!(actor.cadence_interval(), 1. / 30.);
    let events = &sim.world.resource::<AnimationEvents>().unwrap().entries;
    assert_eq!(events.len(), 2);
    for ((id, event), (expected, fraction)) in events.iter().zip([(leader, 1.), (follower, 0.9)]) {
        assert_eq!(*id, expected);
        assert_eq!(event.name.as_ref(), "foot_r");
        assert!((event.fraction - fraction).abs() < 1e-5);
    }
    sim.world
        .component_mut::<UafInstance>(follower)
        .unwrap()
        .upper_body_overlay = true;
    let skins = tick(&mut sim, &camera)?;
    let published = &sim.animation.publication;
    assert_eq!(published.stats.crowd_aliased, 0);
    let offset = published.previous.get(&follower).unwrap().0 as usize;
    assert_eq!(&skins[offset..offset + 5], displayed);
    assert!(
        sim.world
            .resource::<AnimationEvents>()
            .unwrap()
            .entries
            .is_empty()
    );
    Ok(())
}

#[test]
fn custom_sequence_notifies_are_not_elided_by_the_locomotion_bucket() -> Result<()> {
    let (mut sim, camera, ids) = actors(true)?;
    tick(&mut sim, &camera)?;
    assert_eq!(sim.animation.publication.stats.crowd_aliased, 0);
    let events = &sim.world.resource::<AnimationEvents>().unwrap().entries;
    assert_eq!(events.len(), ids.len());
    for ((id, event), expected) in events.iter().zip(ids) {
        assert_eq!(*id, expected);
        assert_eq!(event.name.as_ref(), "signal");
    }
    Ok(())
}

#[test]
fn attaching_to_a_sleeping_follower_completes_its_hand_without_waking_the_graph() -> Result<()> {
    let (mut sim, camera, [leader, owner, sibling]) = actors(false)?;
    tick(&mut sim, &camera)?;
    assert_eq!(sim.animation.publication.stats.crowd_aliased, 2);
    let frozen_state = |a: &UafInstance| {
        (
            a.last_update.revision,
            a.last_evaluation.revision,
            a.notify_serial(),
            a.current_sample,
            a.sample_fraction,
        )
    };
    let before = frozen_state(sim.agent(owner).unwrap().uaf);
    let inputs = std::mem::take(&mut sim.animation.inputs);
    let weapon = sim.world.spawn(EntitySpawnDesc::default())?;
    sim.world.insert_component(
        weapon,
        BoneSocketAttachment {
            parent: owner,
            bone_index: 4,
            local_transform: Mat4::from_translation(Vec3::Y),
        },
    );
    tick(&mut sim, &camera)?;
    let actor = sim.agent(owner).unwrap().uaf;
    assert_eq!(frozen_state(actor), before);
    assert_eq!(actor.solved_joints, 5);
    for other in [leader, sibling] {
        assert_eq!(sim.agent(other).unwrap().uaf.displayed_joint_count(), 3);
    }
    let expected = actor.palette[2] * Mat4::from_rotation_z(0.4) * Mat4::from_rotation_x(0.6);
    assert!(actor.palette[4].abs_diff_eq(expected, 1e-5));
    let position =
        sim.world.world_position(owner).unwrap() + expected.transform_point3(Vec3::Y).as_dvec3();
    assert!(
        sim.world
            .world_position(weapon)
            .unwrap()
            .abs_diff_eq(position, 1e-5)
    );
    sim.animation.inputs = inputs;
    tick(&mut sim, &camera)?;
    let published = &sim.animation.publication;
    assert_eq!(published.stats.crowd_aliased, 1);
    assert_eq!(
        published.current.get(&leader).unwrap(),
        published.current.get(&sibling).unwrap()
    );
    assert_ne!(
        published.current.get(&owner).unwrap(),
        published.current.get(&sibling).unwrap()
    );
    assert_eq!(sim.agent(owner).unwrap().uaf.solved_joints, 5);
    assert_eq!(sim.agent(leader).unwrap().uaf.solved_joints, 3);
    sim.world.despawn(weapon);
    tick(&mut sim, &camera)?;
    assert_eq!(sim.animation.publication.stats.crowd_aliased, 2);
    assert_eq!(
        sim.animation.publication.current.get(&owner).unwrap(),
        sim.animation.publication.current.get(&leader).unwrap()
    );
    Ok(())
}
