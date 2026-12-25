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
