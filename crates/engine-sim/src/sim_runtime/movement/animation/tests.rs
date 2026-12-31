use super::*;
use engine_assets::ColliderShape;
use engine_core::motion::MotionMix;
use engine_physics::{BodyKind, QueryWorld};
use std::fs;

fn bank() -> MotionBank {
    let dir = tempfile::tempdir().unwrap();
    let manifest = serde_json::json!({"version":1,"fps":30,"bones":["hips","arm"],"clips":[
        {"name":"walk","frames":30,"looped":true},
        {"name":"guard","frames":30,"looped":false}
    ]});
    fs::write(dir.path().join("bank.json"), manifest.to_string()).unwrap();
    let mut bytes = Vec::new();
    for i in 0..60 {
        let mut row = [0_f32; 36];
        for (j, t) in [0.2, 0.4, 0.6].into_iter().enumerate() {
            row[4 * j + 1] = if i < 30 { 1.6 * t } else { 0. };
            row[4 * j + 3] = 1.;
        }
        row[31] = 1.;
        let ramp = if i < 30 { 0. } else { (i - 29) as f32 / 30. };
        row[32..].copy_from_slice(&Quat::from_rotation_x(ramp).to_array());
        bytes.extend(row.into_iter().flat_map(f32::to_le_bytes));
    }
    fs::write(dir.path().join("poses.bin"), bytes).unwrap();
    let mut bank = MotionBank::load_from_dir(dir.path()).unwrap();
    bank.set_evaluation_graph(
        br#"{
        "root":"body","masks":{"arms":{"bones":{"arm":1.0}}},
        "nodes":[{"id":"base","op":"motion_match"},
        {"id":"body","op":"blend_stack","base":"base","actions":{
            "guard":{"mask":"arms","blend_in_s":0.4,
                "graph":{"root":"g","nodes":[{"id":"g","op":"sequence","clip":"guard",
                "timeline":{"notifies":[{"name":"guarding","phase":0.06}]}}]}},
            "flinch":{"mask":"arms","blend":{"method":"inertial"},
                "graph":{"root":"r","nodes":[{"id":"r","op":"sequence","clip":"guard",
                "timeline":{"notifies":[{"name":"hit","phase":0.15}]}}]}}
        }}]
    }"#,
    )
    .unwrap();
    bank
}

#[test]
fn a_fast_start_uses_the_available_stride_without_overriding_an_explicit_family() {
    use crate::sim_runtime::animation::set_gait;

    let bank = bank();
    let mut actor = UafInstance::new(EntityId::new(0, 1), bank.bone_names.len(), 0., false);
    // No run clip or search index. A single physics step can skip the walk band.
    actor.current_sample = bank.sample_range_by_prefix("guard").unwrap().start;
    let sprint = Vec3::new(0., 6.4, 7.5);
    assert!(set_gait(&mut actor, &bank, None, sprint));
    assert_eq!(
        actor.desired_clip_range,
        bank.sample_range_by_prefix("walk")
    );
    assert!(actor.playback_speed > 1.);
    assert!(!set_gait(&mut actor, &bank, None, Vec3::Z));
    assert!(actor.playback_speed < 1.);

    // This bank authored walk at 1.6 m/s. Match one second of mover
    // displacement even when the default walk reference differs.
    actor.wanted_play_rate = Some((0.45, 1.65));
    assert!(!set_gait(&mut actor, &bank, None, Vec3::Z * 1.6));
    assert!((actor.playback_speed - 1.).abs() < 1e-5);
    assert!(!set_gait(
        &mut actor,
        &bank,
        Some(("walk", 1.2)),
        Vec3::Z * 1.6
    ));
    assert!(actor.playback_speed > 1.3);
    assert!(set_gait(&mut actor, &bank, Some(("guard", 1.)), sprint));
    assert_eq!(
        actor.desired_clip_range,
        bank.sample_range_by_prefix("guard")
    );
    assert!(set_gait(&mut actor, &bank, Some(("run", 2.75)), sprint));
    assert!(actor.desired_clip_range.is_none());
}

fn arena() -> QueryWorld {
    let mut world = QueryWorld::default();
    let mut input = PhysicsInputBuffer::default();
    for (position, half_extents) in [
        (DVec3::new(0., -0.1, 0.), [4., 0.1, 6.]),
        (DVec3::new(0., 0.9, 1.), [2., 0.9, 0.1]),
    ] {
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(input.spawn_bodies.len() as u32 + 1, 1),
            kind: BodyKind::Static,
            position,
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Box { half_extents }.into(),
            mass: 0.,
            friction: 0.5,
            restitution: 0.,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
    }
    world.sync_inputs(&input, 0);
    world
}

#[derive(Default)]
struct Script(Vec<u64>);
impl AgentBehavior for Script {
    fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
        AgentMotion {
            input: engine_mover::MoverInputCmd {
                move_intent: Vec3::Z,
                ..Default::default()
            },
            speeds: Some((0.8, 2.)),
            clip: Some(("walk", 1.6)),
            ..Default::default()
        }
    }
    fn animation_step(&mut self, s: AgentGraphStep<'_>) {
        self.0.push(s.id);
        let g = s.bank.graph.evaluation();
        match s.id {
            4 => {
                g.push_layer(s.actor, "body", "guard").unwrap();
            }
            13 => {
                g.transition_to(s.actor, "body", "flinch", 0.22).unwrap();
            }
            _ => {}
        }
    }
}

struct Run<'a> {
    bank: &'a MotionBank,
    pool: WorkerPool,
    world: QueryWorld,
    actor: UafInstance,
    mover: MoverComponent,
    script: Script,
}
impl<'a> Run<'a> {
    fn new(bank: &'a MotionBank, drive: GraphDrive) -> Self {
        let id = EntityId::new(0, 1);
        let mut actor = UafInstance::new(id, bank.bone_names.len(), 0., false);
        actor.enable_simulation(drive);
        Self {
            bank,
            actor,
            mover: MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY),
            pool: WorkerPool::new("graph-test", 1),
            world: arena(),
            script: Script::default(),
        }
    }
    fn run(&mut self, time: FrameTime) {
        let mut output = MovementResult {
            npc_idx: 0,
            skeleton: AssetId::INVALID,
            prediction: Default::default(),
            impact_now: 0.,
            impact_end: None,
            active: true,
            systems: engine_world::SystemActivity::ALL,
            pose_reset: false,
            reset: false,
            motion: Default::default(),
            ground_offset: 0.,
            fixed_targets: None,
            reactions: Vec::new(),
        };
        let stack = TraitStack::default();
        let mut fixed = FixedJob {
            actor: &mut self.actor,
            rig: None,
            stack: &stack,
            mount: Quat::IDENTITY,
            targets: &[],
        };
        let mut smoothed_ground_offset = 0.0;
        let job = ControllerJob {
            mover: &mut self.mover,
            behavior: &mut self.script,
            smoothed_ground_offset: &mut smoothed_ground_offset,
            output: &mut output,
            motion_bank: Some(self.bank),
            fixed: Some(&mut fixed),
        };
        let mut jobs = [job];
        NpcMoverSystem::run(&self.pool, &mut jobs, self.world.view(), time, None);
        // No display job participates in this test. All ticks and events
        // must still be accounted for by the movement pass itself.
        let mut events = Vec::new();
        assert_eq!(
            collect_simulation(&jobs, &mut events),
            time.steps.count as usize
        );
        assert_eq!(events.len(), self.actor.notifies().len());
        assert!(events.iter().all(|(id, _)| *id == self.actor.entity));
        let state = self.actor.simulation().unwrap();
        assert_eq!(state.steps_this_frame(), time.steps.count as usize);
        if time.steps.count == 0 {
            assert!(self.actor.notifies().is_empty());
        } else {
            let last = state.latest().unwrap();
            assert_eq!(last.step_id, time.steps.last_step);
            assert_eq!(
                last.accepted.translation,
                self.mover.steps().last().unwrap().accepted.translation
            );
        }
    }
}

const DRIVE: GraphDrive = GraphDrive::RootMotion {
    mix: MotionMix::Override,
    drive_facing: false,
};

fn fixed_rotations(actor: &UafInstance) -> &[Quat] {
    actor
        .current_pose()
        .full_rotations()
        .expect("fixed-step poses must be dense")
}

#[test]
fn graph_and_mover_agree_on_every_sweep_and_notify_at_different_display_rates() {
    let bank = bank();
    for drive in [GraphDrive::FollowMover, DRIVE] {
        let mut reference = None;
        for hz in [10, 30, 60, 120, 144] {
            let mut run = Run::new(&bank, drive);
            let mut clock = EngineClock::default();
            let mut steps = Vec::new();
            let mut events = Vec::new();
            for _ in 0..hz {
                run.run(clock.advance(FrameInput::offline(hz).unwrap()));
                steps.extend(
                    run.mover
                        .steps()
                        .iter()
                        .map(|s| (s.step_id, s.proposed.translation, s.accepted.translation)),
                );
                events.extend(
                    run.actor
                        .notifies()
                        .iter()
                        .map(|e| (e.name.clone(), e.step_id.unwrap(), e.serial)),
                );
            }
            assert_eq!(run.script.0, (1..=60).collect::<Vec<_>>());
            assert_eq!(steps.len(), 60);
            assert_eq!(
                events.iter().map(|e| e.0.as_ref()).collect::<Vec<_>>(),
                ["guarding", "hit"]
            );
            let p = run.mover.state.position;
            assert!(p.z > 0.35 && p.z < 0.9, "{p:?}");
            let distance: f32 = steps.iter().map(|s| s.2.z).sum();
            assert!((distance - p.z as f32).abs() < 1e-5);
            if matches!(drive, GraphDrive::RootMotion { .. }) {
                assert!((steps[5].1.z - 1.6 / 60.).abs() < 1e-5, "{:?}", steps[5]);
                assert!(steps[59].1.z > 0.02 && steps[59].2.z.abs() < 1e-5);
            } else {
                assert!(steps[5].1.z <= 0.8 / 60. + 1e-5);
            }
            let trace = (steps, events, p, fixed_rotations(&run.actor).to_vec());
            assert_eq!(
                reference.get_or_insert_with(|| trace.clone()),
                &trace,
                "fps {hz}"
            );
        }
    }
}

#[test]
fn checkpoint_mid_interruption_replays_node_state_contacts_and_events_after_pause() {
    let bank = bank();
    let mut run = Run::new(&bank, DRIVE);
    let mut clock = EngineClock::default();
    for _ in 0..16 {
        run.run(clock.advance(FrameInput::BENCHMARK));
    }
    assert!(
        bank.graph
            .evaluation()
            .layers(&run.actor)
            .any(|l| l.name == "flinch" && l.weight < 1.)
    );
    let at = AgentView {
        entity: run.mover.entity,
        mover: &run.mover,
        uaf: &run.actor,
    }
    .checkpoint();
    let paused = clock.advance(FrameInput::interactive(0.1, 0.));
    let times: Vec<_> = (17..=60)
        .map(|_| clock.advance(FrameInput::BENCHMARK))
        .collect();
    let replay = |run: &mut Run<'_>| {
        let before = fixed_rotations(&run.actor).to_vec();
        run.run(paused);
        assert_eq!(before, fixed_rotations(&run.actor));
        times
            .iter()
            .map(|time| {
                run.run(*time);
                (
                    run.mover.state.position,
                    fixed_rotations(&run.actor).to_vec(),
                    run.actor.current_sample,
                    run.actor
                        .notifies()
                        .iter()
                        .map(|e| (e.step_id, e.serial))
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
    };
    let expected = replay(&mut run);
    assert!(expected.iter().any(|row| !row.3.is_empty()));
    assert!(at.restore(&mut run.mover, &mut run.actor));
    assert_eq!(expected, replay(&mut run));
}

#[test]
fn paired_checkpoint_rejects_mixed_steps_and_preserves_a_pending_teleport() {
    let bank = bank();
    let mut run = Run::new(&bank, DRIVE);
    let mut clock = EngineClock::default();
    let checkpoint = |mover: &MoverComponent, uaf: &UafInstance| {
        AgentView {
            entity: mover.entity,
            mover,
            uaf,
        }
        .checkpoint()
    };
    assert!(checkpoint(&run.mover, &run.actor).can_restore(&run.mover, &run.actor));
    run.run(clock.advance(FrameInput::BENCHMARK));
    let older = run.actor.clone();
    run.run(clock.advance(FrameInput::BENCHMARK));
    let invalid = checkpoint(&run.mover, &older);
    run.run(clock.advance(FrameInput::BENCHMARK));
    let before = run.mover.state.position;
    assert!(!invalid.restore(&mut run.mover, &mut run.actor));
    assert_eq!(run.mover.state.position, before);
    assert_eq!(run.mover.last_step_id(), Some(3));
    assert_eq!(run.actor.simulation().unwrap().latest().unwrap().step_id, 3);

    // The host consumes a teleport on its next frame, even during a pause.
    let target = DVec3::X * 2.;
    run.mover.teleport(target);
    let teleported = checkpoint(&run.mover, &run.actor);
    run.mover.teleport(DVec3::Y);
    assert!(teleported.restore(&mut run.mover, &mut run.actor));
    assert!(run.mover.has_pending_teleport());
    assert_eq!(run.mover.state.position, target);
    run.run(clock.advance(FrameInput::interactive(0.1, 0.)));
    assert!(!run.mover.has_pending_teleport());
    assert!(run.actor.simulation().unwrap().latest().is_none());
    run.run(clock.advance(FrameInput::BENCHMARK));
    assert_eq!(run.actor.simulation().unwrap().display_alpha(), 1.);
}

#[test]
fn mesh_root_rot_transforms_step_graph_root_motion_dual_pose_and_atomic_checkpoint() {
    let bank = bank();
    let id = EntityId::new(7, 1);
    let mut actor = UafInstance::new(id, bank.bone_names.len(), 0., false);
    actor.enable_simulation(GraphDrive::RootMotion {
        mix: MotionMix::Override,
        drive_facing: true,
    });
    let mut mover = MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY);
    let pool = WorkerPool::new("mount-test", 1);
    let world = arena();
    let mut script = Script::default();
    let mut clock = EngineClock::default();

    // Mount skeleton rotated +90 deg around Y: authored +Z root motion maps to +X capsule motion.
    let mount = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
    let stack = TraitStack::default();
    for _ in 0..10 {
        let time = clock.advance(FrameInput::BENCHMARK);
        let mut output = MovementResult {
            npc_idx: 0,
            skeleton: AssetId::INVALID,
            prediction: Default::default(),
            impact_now: 0.,
            impact_end: None,
            active: true,
            systems: engine_world::SystemActivity::ALL,
            pose_reset: false,
            reset: false,
            motion: Default::default(),
            ground_offset: 0.,
            fixed_targets: None,
            reactions: Vec::new(),
        };
        let mut fixed = FixedJob {
            actor: &mut actor,
            rig: None,
            stack: &stack,
            mount,
            targets: &[],
        };
        let mut smoothed_ground_offset = 0.0;
        let job = ControllerJob {
            mover: &mut mover,
            behavior: &mut script,
            smoothed_ground_offset: &mut smoothed_ground_offset,
            output: &mut output,
            motion_bank: Some(&bank),
            fixed: Some(&mut fixed),
        };
        let mut jobs = [job];
        NpcMoverSystem::run(&pool, &mut jobs, world.view(), time, None);
    }
    assert!(
        mover.state.position.x > 0.2 && mover.state.position.z.abs() < 0.05,
        "90-deg mesh_root_rot should steer authored +Z root motion along +X, got {:?}",
        mover.state.position
    );

    // The live guard layer moves the arm between the last two fixed ticks.
    // Use those actual endpoints for the half-frame display solve.
    let previous = actor.previous_pose().rotation(1).unwrap();
    let current = actor.current_pose().rotation(1).unwrap();
    let mid_time = clock.advance(FrameInput::interactive(1.0 / 120.0, 1.0));
    actor.begin_simulation_frame(mid_time.steps.alpha, false);
    let skel = engine_assets::SkeletonAsset {
        name: "test_rig".into(),
        joint_names: bank.bone_names.clone(),
        parents: vec![None, Some(0)],
        inverse_bind_matrices: vec![Mat4::IDENTITY; 2],
        bind_local_transforms: vec![Mat4::IDENTITY; 2],
    };
    let binding = engine_uaf::SkeletonBankBinding::build(&skel, &bank);
    let alpha = actor.simulation().unwrap().display_alpha();
    assert!((alpha - 0.5).abs() < 1e-5);
    let expected_rot = previous.slerp(current, alpha);
    let expected_axis = expected_rot * Vec3::Y;
    for endpoint in [previous, current] {
        assert!((endpoint * Vec3::Y).distance(expected_axis) > 1e-4);
    }
    let mut pose_jobs = [engine_uaf::PoseJob {
        instance: &mut actor,
        skeleton: &skel,
        binding: &binding,
        stack: &stack,
        interval: 0.0,
        reset: false,
        force_full_skeleton: true,
        bone_lod: 0,
        mover_active: true,
        ctx: engine_uaf::UafEvalContext {
            dt: mid_time.input.dt(),
            world_pos: mover.state.position,
            world_rot: mover.state.orientation,
            mesh_to_world: mount,
            trajectory: Default::default(),
            warp_targets: &[],
            physics: Default::default(),
            bank: &bank,
            leg_bone_lengths: binding.leg_bone_lengths,
        },
    }];
    engine_uaf::evaluate_pose_jobs(&pool, &mut pose_jobs);
    let rendered_arm_rot = Quat::from_mat4(&actor.palette[1]);
    assert!(
        rendered_arm_rot.dot(expected_rot).abs() > 0.999
            && (rendered_arm_rot * Vec3::Y).distance(expected_axis) < 1e-5,
        "expected PoseWorker to interpolate the guard arm at display_alpha"
    );

    // Atomic MoverUafCheckpoint rejects mismatched entity without mutating either side.
    let cp = AgentView {
        entity: mover.entity,
        mover: &mover,
        uaf: &actor,
    }
    .checkpoint();
    assert!(cp.step_id().is_some_and(|s| s > 0));
    let mut wrong_mover =
        MoverComponent::new(EntityId::new(99, 1), DVec3::new(9., 0., 0.), Quat::IDENTITY);
    let mut wrong_actor = UafInstance::new(EntityId::new(99, 1), bank.bone_names.len(), 0., false);
    assert!(!cp.can_restore(&wrong_mover, &wrong_actor));
    assert!(!cp.restore(&mut wrong_mover, &mut wrong_actor));
    assert_eq!(wrong_mover.state.position, DVec3::new(9., 0., 0.));
}
