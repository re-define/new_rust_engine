use super::*;
use std::thread;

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
    uaf.entity = id;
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
        let mut jobs: Vec<_> = actors
            .iter_mut()
            .zip(&mut outputs)
            .map(|(a, output)| ControllerJob {
                mover: &mut a.mover,
                behavior: a.behavior.as_mut(),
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
        tags: EntityTags::VISIBLE | EntityTags::MOVABLE | EntityTags::PHYSICS_CAPABLE,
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
    Ok(())
}
