use super::*;
use std::thread;

mod crowd;
mod resume;
mod teleports;

struct MoveOnce {
    parallel: bool,
    caller: thread::ThreadId,
    expect_worker: bool,
}
impl AgentBehavior for MoveOnce {
    fn parallel_safe(&self) -> bool {
        self.parallel
    }
    /// Low-rate planning for actors outside simulation. This callback has no
    /// mutable access to the Mover or to physics.
    fn background(&mut self, _feet: DVec3, _elapsed_s: f32, _dt: f32) {}
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        assert_eq!(thread::current().id() != self.caller, self.expect_worker);
        AgentMotion {
            teleport: Some(agent.mover.state.position + DVec3::X * f64::from(agent.impact)),
            ..Default::default()
        }
    }
}

#[test]
fn paired_checkpoint_restores_both_components_or_neither() {
    let id = EntityId::new(3, 1);
    let mut mover = MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY);
    let mut uaf = UafInstance::new(id, 1, 0., false);
    let checkpoint = AgentView {
        entity: id,
        mover: &mover,
        uaf: &uaf,
    }
    .checkpoint();
    mover.teleport(DVec3::Y);
    uaf.current_sample = 42;
    uaf.entity = EntityId::new(3, 2);
    assert!(!checkpoint.restore(&mut mover, &mut uaf));
    assert_eq!(mover.state.position, DVec3::Y);
    assert_eq!(uaf.current_sample, 42);
    // A public view can also be assembled from unrelated source rows. Returning
    // false must not depend on debug assertions in the paired restore.
    uaf.entity = id;
    let other = EntityId::new(id.index, id.generation + 1);
    let stale_mover = MoverComponent::new(other, DVec3::X, Quat::IDENTITY);
    let source_pose = UafInstance::new(id, 1, 0., false);
    let source_mover = MoverComponent::new(id, DVec3::X, Quat::IDENTITY);
    for (entity, source) in [(id, &stale_mover), (other, &source_mover)] {
        let invalid = AgentView {
            entity,
            mover: source,
            uaf: &source_pose,
        }
        .checkpoint();
        assert!(!invalid.can_restore(&mover, &uaf));
        assert!(!invalid.restore(&mut mover, &mut uaf));
        assert_eq!(mover.state.position, DVec3::Y);
        assert_eq!(uaf.current_sample, 42);
    }
    assert!(checkpoint.restore(&mut mover, &mut uaf));
    assert_eq!(mover.state.position, DVec3::ZERO);
    assert_eq!(uaf.current_sample, 0);
}

#[test]
fn controller_batch_preserves_actor_order_and_honors_serial_behaviors() {
    let pool = WorkerPool::new("controllers-test", 2);
    let simulate = |all_safe: bool| {
        let mut actors: Vec<_> = (0..128)
            .map(|i| {
                let entity = EntityId::new(i, 1);
                NpcAgent {
                    entity,
                    mover: MoverComponent::new(entity, DVec3::ZERO, Quat::IDENTITY),
                    uaf: UafInstance::new(entity, 1, 0., false),
                    mesh_root_rot: Quat::IDENTITY,
                    behavior: Box::new(MoveOnce {
                        parallel: all_safe || i != 1,
                        caller: thread::current().id(),
                        expect_worker: all_safe || i != 1,
                    }),
                    warp_targets: Vec::new(),
                }
            })
            .collect();
        let mut outputs: Vec<_> = (0..actors.len())
            .map(|npc_idx| MovementResult {
                npc_idx,
                skeleton: AssetId::INVALID,
                prediction: TrajectoryPrediction::default(),
                impact_now: npc_idx as f32,
                impact_end: None,
                active: npc_idx % 5 != 0,
                systems: engine_world::SystemActivity::ALL,
                pose_reset: false,
                reset: false,
                motion: AgentMotion::default(),
                ground_offset: 0.,
                fixed_targets: None,
                reactions: Vec::new(),
            })
            .collect();
        let mut smoothed = vec![0.0f32; actors.len()];
        let mut jobs: Vec<_> = actors
            .iter_mut()
            .zip(&mut outputs)
            .zip(&mut smoothed)
            .map(|((a, output), smoothed_ground_offset)| ControllerJob {
                mover: &mut a.mover,
                behavior: a.behavior.as_mut(),
                smoothed_ground_offset,
                motion_bank: None,
                fixed: None,
                output,
            })
            .collect();
        NpcMoverSystem::run(
            &pool,
            &mut jobs,
            engine_physics::QueryWorld::default().view(),
            EngineClock::default().advance(FrameInput::BENCHMARK),
            None,
        );
        jobs.into_iter()
            .map(|j| {
                assert_eq!(j.output.reset, j.output.active);
                (
                    j.mover.entity,
                    j.mover.state.position,
                    j.output.motion.teleport,
                )
            })
            .collect::<Vec<_>>()
    };
    let serial = simulate(false);
    assert_eq!(serial[1].1, DVec3::X);
    assert_eq!(serial[5].2, None);
    assert_eq!(serial, simulate(true));
}

#[test]
fn sim_runtime_steps_physics_mover_and_extracts_snapshot_pure_cpu() -> Result<()> {
    struct WalkForward;
    impl AgentBehavior for WalkForward {
        fn update(&mut self, _agent: AgentUpdate<'_>) -> AgentMotion {
            AgentMotion {
                input: engine_mover::MoverInputCmd {
                    move_intent: Vec3::Z,
                    look_dir: Vec3::Z,
                    ..Default::default()
                },
                ..Default::default()
            }
        }
    }

    let mut sim = SimRuntime::new(SimConfig {
        worker_threads: 2,
        world_arena_mib: 8,
        ..Default::default()
    })?;
    sim.synchronous_streaming = true;
    let floor_mesh = sim
        .assets
        .insert_named("cpu_floor", engine_assets::primitives::unit_cube());
    let floor = sim.world.spawn(engine_world::EntitySpawnDesc {
        mesh: floor_mesh.id,
        world_position: DVec3::new(0.0, -0.5, 0.0),
        scale: Vec3::new(40.0, 1.0, 40.0),
        tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE,
        ..Default::default()
    })?;
    sim.register_physics_body(PhysicsBodySpawn {
        entity: floor,
        kind: engine_physics::BodyKind::Static,
        position: DVec3::new(0.0, -0.5, 0.0),
        rotation: Quat::IDENTITY,
        shape: engine_physics::PhysicsShape::cuboid([20.0, 0.5, 20.0]),
        mass: 0.0,
        friction: 0.8,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });

    let actor = sim.world.spawn(engine_world::EntitySpawnDesc {
        mesh: floor_mesh.id,
        world_position: DVec3::new(0.0, 0.05, 0.0),
        tags: EntityTags::SPATIALLY_LOADED
            | EntityTags::VISIBLE
            | EntityTags::MOVABLE
            | EntityTags::PHYSICS_CAPABLE,
        ..Default::default()
    })?;
    assert!(sim.add_agent(NpcAgent {
        entity: actor,
        mover: MoverComponent::new(actor, DVec3::new(0.0, 0.05, 0.0), Quat::IDENTITY),
        uaf: UafInstance::new(actor, 1, 0.0, false),
        mesh_root_rot: Quat::IDENTITY,
        behavior: Box::new(WalkForward),
        warp_targets: Vec::new(),
    }));

    let cam = CameraSnapshot {
        world_pos: DVec3::new(0.0, 4.0, -8.0),
        target: DVec3::new(0.0, 1.0, 0.0),
        fov_y_rad: 1.0,
        near: 0.1,
        aspect: 16.0 / 9.0,
        width: 1280,
        height: 720,
        hour_of_day: 12.0,
        sun_toward_sky: Vec3::Y,
        moon_toward_sky: Vec3::NEG_Y,
        wind_strength: 0.25,
        exposure_ev: 0.0,
        jitter_ndc: [0.0, 0.0],
    };

    let mut last_instances = 0usize;
    for _ in 0..8 {
        let out = sim.step_cpu(cam.clone(), FrameInput::BENCHMARK)?;
        last_instances = out.snapshot.scene.instance_count();
        sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
    }
    let moved_z = sim.agent(actor).expect("live actor").mover.state.position.z;
    assert!(
        moved_z > 0.1,
        "pure-CPU SimRuntime must advance Mover forward on static floor, got z={moved_z}"
    );
    assert!(
        last_instances >= 2,
        "pure-CPU SimRuntime must emit extracted RenderSnapshot instances, got {last_instances}"
    );

    // Between simulation steps a project can move an ECS component directly.
    // Publish the final request even without elapsed time or an active domain.
    use engine_physics::PhysicsSceneQuery;
    let paused = FrameInput::interactive(0.1, 0.);
    for (enabled, x) in [(true, 4.), (false, 8.), (false, 9.), (true, 12.)] {
        let feet = DVec3::X * x;
        let policy = crate::AgentPolicy {
            enabled,
            ..Default::default()
        };
        if sim
            .world
            .component::<crate::AgentPolicy>(actor)
            .is_none_or(|a| a.enabled != enabled)
        {
            sim.world.insert_component(actor, policy);
        }
        let mover = sim.world.component_mut::<MoverComponent>(actor).unwrap();
        mover.teleport(DVec3::Y * 5.);
        mover.teleport(feet);
        // Resuming from a different activation band discards interpolation, not the warp.
        mover.reset_frame();
        for _ in 0..2 {
            let out = sim.step_cpu(cam.clone(), paused)?;
            assert_eq!(out.time.steps.count, 0);
            assert_eq!(sim.world.world_position(actor), Some(feet));
            assert_eq!(out.active_npcs, u32::from(enabled));
            let hit = sim
                .world
                .resource::<SceneQueries>()
                .unwrap()
                .spatial
                .view()
                .raycast(feet + DVec3::Y * 4., Vec3::NEG_Y, 6., None)
                .expect("collider in scene query");
            assert_eq!(hit.hit_entity, Some(if enabled { actor } else { floor }));
            sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
        }
    }
    let out = sim.step_cpu(cam.clone(), FrameInput::BENCHMARK)?;
    assert!(out.time.steps.count > 0);
    assert!(
        sim.world.world_position(actor).unwrap().z > 0.,
        "the teleport must only be consumed once"
    );
    sim.recycle_snapshot_buffers(out.snapshot.into_buffers());

    // A warm, disabled actor is absent from the activation and cold-pose queues.
    // A project can still teleport it after activation, on a paused frame.
    let part = sim.world.spawn(engine_world::EntitySpawnDesc {
        mesh: floor_mesh.id,
        world_position: sim.world.world_position(actor).unwrap(),
        tags: EntityTags::SPATIALLY_LOADED | EntityTags::VISIBLE | EntityTags::MOVABLE,
        ..Default::default()
    })?;
    sim.world.insert_component(part, crate::AgentPart(actor));
    sim.world
        .component_mut::<UafInstance>(actor)
        .unwrap()
        .palette = vec![Mat4::IDENTITY];
    sim.world
        .component_mut::<crate::AgentPolicy>(actor)
        .unwrap()
        .enabled = false;
    let out = sim.step_cpu(cam.clone(), paused)?;
    assert!(sim.agents.work.is_empty() && sim.agents.sync_only.is_empty());
    sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
    let target = DVec3::X * (f64::from(sim.world.config().chunk_size_m) + 6.);
    let mut request = Some(target);
    let edit = sim.systems.add(move |world, _, _| {
        if let Some(feet) = request.take() {
            let mover = world.component_mut::<MoverComponent>(actor).unwrap();
            mover.teleport(DVec3::Y);
            mover.teleport(feet);
        }
    });
    sim.systems
        .set_phase(edit, engine_world::Phase::PreMovement);
    for first in [true, false] {
        let out = sim.step_cpu(cam.clone(), paused)?;
        assert_eq!(out.active_npcs, 0);
        assert_eq!(sim.world.world_position(actor), Some(target));
        assert!(!sim.agent(actor).unwrap().mover.has_pending_teleport());
        assert_eq!(out.stream.migrations_this_frame, if first { 2 } else { 0 });
        for id in [actor, part] {
            assert_eq!(
                sim.world.location(id).unwrap().chunk_coord(),
                sim.world.chunk_coord_for_pos(target)
            );
            let item = out
                .snapshot
                .scene
                .instances()
                .find(|i| i.entity() == id)
                .unwrap();
            assert_eq!(item.transform().position, target);
            assert_eq!(item.motion_valid(), !first);
        }
        sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
    }
    Ok(())
}

#[test]
fn shared_clock_covers_pause_offline_and_single_step() -> Result<()> {
    use crate::scene::{CelestialFrame, SceneClock};
    use engine_world::Phase;

    struct Rest;
    impl AgentBehavior for Rest {
        fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
            Default::default()
        }
    }

    let mut sim = SimRuntime::new(SimConfig {
        worker_threads: 2,
        world_arena_mib: 8,
        ..Default::default()
    })?;
    sim.synchronous_streaming = true;
    let actor = sim.world.spawn(engine_world::EntitySpawnDesc {
        tags: EntityTags::PERSISTENT | EntityTags::MOVABLE,
        ..Default::default()
    })?;
    assert!(sim.add_agent(NpcAgent {
        entity: actor,
        mover: MoverComponent::new(actor, DVec3::ZERO, Quat::IDENTITY),
        uaf: UafInstance::new(actor, 1, 0., false),
        mesh_root_rot: Quat::IDENTITY,
        behavior: Box::new(Rest),
        warp_targets: Vec::new(),
    }));
    sim.world.insert_resource(Vec::<u64>::new());
    let probe = sim.systems.add_resource_mut::<Vec<u64>>(|ids, ctx, _| {
        assert_eq!(ctx.dt(), 1. / 60.);
        let id = ctx.step_id.unwrap();
        assert!(ctx.time.steps.ids().contains(&id));
        ids.push(id);
    });
    sim.systems.set_phase(probe, Phase::FixedSimulation);

    let mut sky = SceneClock {
        hour: 20.65,
        cycle_seconds: 2400.,
        video_cycle_multiplier: 42.,
        audit_shots: &[],
        sky: |hour| CelestialFrame {
            hour,
            phase: "Night",
            true_sun_dir: Vec3::NEG_Y,
            true_moon_dir: Vec3::Y,
            exposure_ev: -0.7,
            wind_strength: 0.48,
        },
    };
    let cam_from = |cel: &CelestialFrame| CameraSnapshot {
        world_pos: DVec3::new(0., 2., 6.),
        target: DVec3::ZERO,
        fov_y_rad: 1.,
        near: 0.1,
        aspect: 16. / 9.,
        width: 320,
        height: 180,
        hour_of_day: cel.hour,
        sun_toward_sky: cel.true_sun_dir,
        moon_toward_sky: cel.true_moon_dir,
        wind_strength: cel.wind_strength,
        exposure_ev: cel.exposure_ev,
        jitter_ndc: [0.; 2],
    };

    let mut expected = 0u64;
    let mut previous = None;
    use engine_audio::{AudioEvent, AudioPlan, AudioTimeline};
    let mut audio = AudioTimeline::load(std::path::Path::new("."), &AudioPlan::default())?;
    audio.schedule(0., AudioEvent::Master { gain_db: -6. })?;
    audio.schedule(0.18, AudioEvent::StopAll)?;
    sim.world.insert_resource(audio);
    let mut cursor = engine_world::MessageCursor::<AudioEvent>::default();
    let inputs = [
        (FrameInput::WARMUP, 0),
        (FrameInput::BENCHMARK, 1),
        (FrameInput::offline(120)?, 0),
        (FrameInput::interactive(0.1, 1.), 3),
        (FrameInput::offline(10)?, 6),
        (FrameInput::interactive(1., 0.), 0),
        (FrameInput::SINGLE_STEP, 1),
        (FrameInput::interactive(1., 0.), 0),
        (FrameInput::offline(120)?.with_camera_cut(), 1),
        (FrameInput::offline(24)?, 2),
        (FrameInput::offline(24)?, 3),
        (FrameInput::WARMUP, 0),
    ];
    for (index, (input, steps)) in inputs.into_iter().enumerate() {
        let before = sim.agent(actor).unwrap().mover.state.position;
        let old_hour = sky.hour;
        let cel = sky.publish_daylight(&mut sim.world, None, true, input);
        let audio_tick = sim.world.resource_ticks::<AudioTimeline>().unwrap().changed;
        let out = sim.step_cpu(cam_from(&cel), input)?;
        let events = sim
            .world
            .read_messages(&mut cursor)
            .cloned()
            .collect::<Vec<_>>();
        match index {
            1 => assert_eq!(events, [AudioEvent::Master { gain_db: -6. }]),
            6 => assert_eq!(events, [AudioEvent::StopAll]),
            _ => assert!(events.is_empty(), "unexpected audio at frame {index}"),
        }
        assert_eq!(
            sim.world.is_resource_changed::<AudioTimeline>(audio_tick),
            !events.is_empty(),
            "idle audio invalidated the timeline at frame {index}"
        );
        sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
        let time = out.time;
        expected += steps;
        assert_eq!(time.frame_id, index as u64 + 1);
        assert_eq!(time.steps.count, u32::try_from(steps)?);
        assert_eq!(time.steps.last_step, expected);
        if expected > 0 {
            assert_eq!(
                sim.agent(actor).unwrap().mover.last_step_id(),
                Some(expected)
            );
        }
        assert_eq!(time.resets_history(), index == 0 || index == 8);
        assert_eq!(
            sim.world.resource::<Vec<u64>>().unwrap().as_slice(),
            (1..=expected).collect::<Vec<_>>()
        );
        let stamp = out.simulation_stamp.map(|s| (s.submission_frame, s.steps));
        assert_eq!(
            out.query_stamp.map(|s| (s.frame_id, s.steps)),
            Some((time.frame_id, time.steps))
        );
        let current = Some((time.frame_id, time.steps));
        let single = input.mode() == TimeMode::SingleStep;
        assert_eq!(stamp, if single { current } else { previous });
        previous = current;
        if input.dt() == 0. {
            assert_eq!(old_hour, sky.hour);
            assert_eq!(before, sim.agent(actor).unwrap().mover.state.position);
            if index > 0 {
                assert_eq!(sim.evaluated_poses, 0);
            }
        }
    }
    Ok(())
}

pub(super) fn mixed_actor_scene() -> Result<(SimRuntime, CameraSnapshot)> {
    struct Patrol;
    impl AgentBehavior for Patrol {
        fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
            AgentMotion {
                input: engine_mover::MoverInputCmd {
                    move_intent: Vec3::Z,
                    look_dir: Vec3::Z,
                    ..Default::default()
                },
                ..Default::default()
            }
        }
    }

    let dir = tempfile::tempdir()?;
    let mut bytes = Vec::new();
    for _ in 0..4 {
        for v in [0.0f32; 28] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        for v in Quat::IDENTITY.to_array() {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
    }
    std::fs::write(dir.path().join("poses.bin"), bytes)?;
    std::fs::write(
        dir.path().join("bank.json"),
        serde_json::json!({
            "version": 1,
            "fps": 30,
            "bones": ["hips"],
            "clips": [{"name": "idle_1", "frames": 4, "looped": true}]
        })
        .to_string(),
    )?;
    let bank = Arc::new(MotionBank::load_from_dir(dir.path())?);

    let mut sim = SimRuntime::new(SimConfig {
        worker_threads: 2,
        world_arena_mib: 8,
        ..Default::default()
    })?;
    sim.synchronous_streaming = true;
    let skeleton = sim.assets.insert_named(
        "test/skeleton",
        SkeletonAsset {
            name: "test".into(),
            joint_names: vec!["hips".into()],
            parents: vec![None],
            inverse_bind_matrices: vec![Mat4::IDENTITY],
            bind_local_transforms: vec![Mat4::IDENTITY],
        },
    );
    sim.locomotion_sets
        .insert(skeleton.id, (bank, TraitStack::default()));

    // Spawn 3 active actors near origin interleaved with 2 distant sleeping actors.
    let positions = [
        DVec3::new(0., 0., 0.),
        DVec3::new(400., 0., 0.),
        DVec3::new(1., 0., 0.),
        DVec3::new(-400., 0., 0.),
        DVec3::new(2., 0., 0.),
    ];
    for pos in positions {
        let id = sim.world.spawn(engine_world::EntitySpawnDesc {
            world_position: pos,
            tags: EntityTags::PERSISTENT | EntityTags::MOVABLE,
            ..Default::default()
        })?;
        assert!(
            sim.world
                .insert_component(id, engine_world::SkeletonComponent(skeleton.id))
        );
        assert!(sim.add_agent(NpcAgent {
            entity: id,
            mover: MoverComponent::new(id, pos, Quat::IDENTITY),
            uaf: UafInstance::new(id, 1, 0., false),
            mesh_root_rot: Quat::IDENTITY,
            behavior: Box::new(Patrol),
            warp_targets: Vec::new(),
        }));
    }
    let cam = CameraSnapshot {
        world_pos: DVec3::new(0.45, 1.43, 5.),
        target: DVec3::Y * 0.74,
        fov_y_rad: 1.,
        near: 0.1,
        aspect: 16. / 9.,
        width: 448,
        height: 252,
        hour_of_day: 12.,
        sun_toward_sky: Vec3::Y,
        moon_toward_sky: Vec3::NEG_Y,
        wind_strength: 0.,
        exposure_ev: 0.,
        jitter_ndc: [0.; 2],
    };
    Ok((sim, cam))
}

/// Exercise both ECS selection paths (fixed-step and ordinary presentation) alongside
/// sleeping distant actors in the same live simulation roster.
#[test]
fn mixed_graph_clocks_count_actual_work() -> Result<()> {
    use engine_uaf::GraphDrive;

    let (mut sim, cam) = mixed_actor_scene()?;
    let lead = sim.agent_ids()[0];
    let advance = |sim: &mut SimRuntime, input: FrameInput| -> Result<_> {
        let before: u64 = sim.npcs().map(|a| a.uaf.last_evaluation.revision).sum();
        let out = sim.step_cpu(cam.clone(), input)?;
        sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
        let after: u64 = sim.npcs().map(|a| a.uaf.last_evaluation.revision).sum();
        assert_eq!(after - before, sim.evaluated_poses as u64);
        Ok(out.time.steps)
    };
    for _ in 0..4 {
        advance(&mut sim, FrameInput::WARMUP)?;
    }
    let initial = advance(&mut sim, FrameInput::BENCHMARK)?;
    let (ordinary, other) = {
        let mut active = sim
            .npcs()
            .filter(|a| a.mover.last_step_id() == Some(initial.last_step))
            .map(|a| a.entity);
        assert_eq!(active.next(), Some(lead));
        let ordinary = active.next().expect("active ordinary controller");
        let other = active.next().expect("second active fixed-step controller");
        assert_eq!(active.next(), None, "distant sleepers must stay inactive");
        (ordinary, other)
    };
    for id in [lead, other] {
        sim.world
            .component_mut::<UafInstance>(id)
            .unwrap()
            .enable_simulation(GraphDrive::FollowMover);
    }
    for input in [
        FrameInput::offline(30)?,
        FrameInput::offline(120)?,
        FrameInput::offline(120)?,
        FrameInput::offline(10)?,
        FrameInput::interactive(0.1, 0.),
        FrameInput::SINGLE_STEP,
    ] {
        let plan = advance(&mut sim, input)?;
        for id in [lead, other] {
            let agent = sim.agent(id).unwrap();
            let graph = agent.uaf.simulation().unwrap();
            assert_eq!(graph.steps_this_frame(), plan.count as usize);
            assert_eq!(graph.latest().unwrap().step_id, plan.last_step);
            assert_eq!(agent.mover.last_step_id(), Some(plan.last_step));
            assert!(agent.uaf.palette.iter().all(|p| p.is_finite()));
        }
        let actor = sim.agent(ordinary).unwrap();
        assert!(actor.uaf.simulation().is_none());
        assert_eq!(actor.mover.last_step_id(), Some(plan.last_step));
    }
    // An independently active animation ring still presents the fixed pose,
    // but it must neither report phantom evaluations nor consume step time.
    let active = sim.simulation();
    let mut outer = active;
    outer.mover.active = engine_core::ActivationBand::new(1., 2.);
    sim.set_simulation(outer)?;
    let last = sim.agent(lead).unwrap().mover.last_step_id();
    let before = sim.agent(lead).unwrap().uaf.last_evaluation.revision;
    advance(&mut sim, FrameInput::offline(30)?)?;
    let activity = sim.world.component::<AgentActivity>(lead).unwrap();
    assert!(activity.systems.animation && !activity.systems.mover);
    let sleeping = sim.agent(lead).unwrap();
    assert_eq!(sleeping.mover.last_step_id(), last);
    assert_eq!(sleeping.uaf.last_evaluation.revision, before);
    assert_eq!(sleeping.uaf.simulation().unwrap().steps_this_frame(), 0);
    sim.set_simulation(active)?;
    let resumed = advance(&mut sim, FrameInput::BENCHMARK)?;
    let step = sim.agent(lead).unwrap().uaf.simulation().unwrap();
    assert_eq!(step.steps_this_frame(), 1);
    assert_eq!(step.latest().unwrap().step_id, resumed.last_step);
    assert_eq!(step.display_alpha(), 1.);
    for id in [lead, other] {
        sim.world
            .component_mut::<UafInstance>(id)
            .unwrap()
            .disable_simulation();
    }
    let revision = sim.agent(lead).unwrap().uaf.last_evaluation.revision;
    advance(&mut sim, FrameInput::offline(10)?)?;
    assert_eq!(
        sim.agent(lead).unwrap().uaf.last_evaluation.revision,
        revision + 1
    );
    Ok(())
}

#[test]
fn curb_overhang_ground_offset_is_smoothed_instead_of_snapping() -> Result<()> {
    struct WalkX;
    impl AgentBehavior for WalkX {
        fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
            AgentMotion {
                input: engine_mover::MoverInputCmd {
                    move_intent: Vec3::X,
                    look_dir: Vec3::X,
                    ..Default::default()
                },
                ..Default::default()
            }
        }
    }

    let mut qworld = engine_physics::QueryWorld::default();
    let mut input = engine_physics::PhysicsInputBuffer::default();
    let road = EntityId::new(10, 1);
    let curb = EntityId::new(11, 1);
    input.spawn_bodies.push(PhysicsBodySpawn {
        entity: road,
        kind: engine_physics::BodyKind::Static,
        position: DVec3::new(0.0, -0.25, 0.0),
        rotation: Quat::IDENTITY,
        shape: engine_physics::PhysicsShape::cuboid([20.0, 0.25, 20.0]),
        mass: 0.0,
        friction: 0.8,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    // Sidewalk slab edge at x = 0.0, top at y = 0.161.
    input.spawn_bodies.push(PhysicsBodySpawn {
        entity: curb,
        kind: engine_physics::BodyKind::Static,
        position: DVec3::new(-5.0, 0.0805, 0.0),
        rotation: Quat::IDENTITY,
        shape: engine_physics::PhysicsShape::cuboid([5.0, 0.0805, 10.0]),
        mass: 0.0,
        friction: 0.8,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    qworld.sync_inputs(&input, 1);

    let actor = EntityId::new(20, 1);
    let mut mover = MoverComponent::new(actor, DVec3::new(-0.02, 0.161, 0.0), Quat::IDENTITY);
    mover.capsule_radius = 0.34;
    mover.capsule_half_height = 0.45;
    mover.state.grounded = true;
    let mut behavior = WalkX;
    let mut smoothed = 0.0f32;
    let mut clock = EngineClock::default();
    let mut prev_offset = 0.0f32;
    let mut max_step = 0.0f32;
    let mut saw_nonzero = false;

    for _ in 0..20 {
        let time = clock.advance(FrameInput::BENCHMARK);
        let mut output = MovementResult {
            npc_idx: 0,
            skeleton: AssetId::INVALID,
            prediction: Default::default(),
            impact_now: 0.0,
            impact_end: None,
            active: true,
            systems: engine_world::SystemActivity::ALL,
            pose_reset: false,
            reset: false,
            motion: Default::default(),
            ground_offset: 0.0,
            fixed_targets: None,
            reactions: Vec::new(),
        };
        let mut job = ControllerJob {
            mover: &mut mover,
            behavior: &mut behavior,
            smoothed_ground_offset: &mut smoothed,
            output: &mut output,
            motion_bank: None,
            fixed: None,
        };
        job.run(qworld.view(), time, None);
        let delta = (output.ground_offset - prev_offset).abs();
        max_step = max_step.max(delta);
        saw_nonzero |= output.ground_offset.abs() > 0.002;
        prev_offset = output.ground_offset;
    }
    assert!(
        saw_nonzero,
        "expected curb overhang to produce nonzero smoothed offset"
    );
    assert!(
        max_step < 0.015,
        "curb edge ground_offset must damp smoothly without >15 mm single-frame snaps, got {max_step:.4} m"
    );
    Ok(())
}
