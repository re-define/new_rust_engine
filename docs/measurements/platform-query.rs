//! Reproduce the query boundary in docs/animation-physics-sync.md without a renderer.
use engine_assets::ColliderShape;
use engine_core::{
    EntityId,
    time::{EngineClock, FrameInput},
};
use engine_mover::{ModeId, MoverComponent};
use engine_physics::{
    BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsThread, RapierBackend,
};
use engine_uaf::{AnimState, CompactPose, GraphPlayer, MotionBank, PhysicsAnimFeedback};
use glam::{DVec3, Quat, Vec3};
use std::path::Path;

fn run(bank: &MotionBank, fps: u32, speed: f64) -> anyhow::Result<()> {
    let mut clock = EngineClock::default();
    let mut solver = PhysicsThread::spawn(RapierBackend::new())?;
    let platform = EntityId::new(1, 1);
    let actor = EntityId::new(2, 1);
    let center = DVec3::new(0., -0.1, 0.);
    let probe = DVec3::new(-0.48, 0., 0.);
    let mut setup = PhysicsInputBuffer::default();
    setup.spawn_bodies.push(PhysicsBodySpawn {
        entity: platform,
        kind: BodyKind::Kinematic,
        position: center,
        rotation: Quat::IDENTITY,
        shape: ColliderShape::Box {
            half_extents: [0.5, 0.1, 1.],
        }
        .into(),
        mass: 1.,
        friction: 0.5,
        restitution: 0.,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    let warm = clock.advance(FrameInput::WARMUP);
    let mut previous = engine_physics::QueryWorld::default();
    let mut current = engine_physics::QueryWorld::default();
    previous.sync_inputs(&setup, 0);
    current.sync_inputs(&setup, 0);
    solver.submit_step(setup, warm)?;
    let mut published = solver.collect_previous_output()?.unwrap();
    let pose = CompactPose::identity(bank.bone_names.len());
    let make_actor = || {
        let mut mover = MoverComponent::new(actor, probe + DVec3::Y * 0.02, Quat::IDENTITY);
        mover.state.grounded = false;
        mover.state.active_mode = ModeId::Falling;
        mover.state.velocity.y = -0.6;
        let mut player = GraphPlayer::default();
        player.advance(
            bank,
            &PhysicsAnimFeedback {
                velocity: mover.state.velocity,
                ..Default::default()
            },
            0.,
            &pose,
        );
        assert_eq!(player.state, AnimState::Fall);
        (mover, player)
    };
    let (mut old_mover, mut old_player) = make_actor();
    let (mut new_mover, mut new_player) = make_actor();
    let input = FrameInput::offline(fps)?;
    let mut counts = [0_u32; 2];
    while clock.current().steps.last_step < 12 {
        let time = clock.advance(input);
        let target = center + DVec3::X * speed * time.steps.sim_time_s();
        let mut batch = PhysicsInputBuffer::default();
        batch.pose_targets.push((platform, target, Quat::IDENTITY));
        // Freeze only the control group. The current group gets the trajectory
        // known at the beginning of this batch, sampled at each fixed step.
        current.sync_inputs(&batch, time.steps.count);
        let advance = |m: &mut MoverComponent,
                       g: &mut GraphPlayer,
                       q: &engine_physics::QueryWorld| {
            let view = q.view();
            let hit = engine_physics::PhysicsSceneQuery::support(&view, probe, 0.2, 0.04, actor)
                .is_some();
            m.simulate_frame(&Default::default(), Some(view), time.steps);
            let feedback = PhysicsAnimFeedback {
                grounded: m.state.grounded,
                landed: m.events.landed,
                velocity: m.state.velocity,
                landing_speed: m.events.landing_speed,
                ..Default::default()
            };
            g.advance(bank, &feedback, input.dt(), &pose);
            assert_eq!(m.last_step_id().unwrap_or(0), time.steps.last_step);
            assert_eq!(g.state == AnimState::Land, feedback.grounded);
            (hit, feedback.landed, g.state)
        };
        let (old_hit, old_land, old_state) = advance(&mut old_mover, &mut old_player, &previous);
        let (new_hit, new_land, new_state) = advance(&mut new_mover, &mut new_player, &current);
        counts[0] += u32::from(old_land);
        counts[1] += u32::from(new_land);
        previous.sync_inputs(&batch, 0);
        solver.submit_step(batch, time)?;
        let next = solver.collect_previous_output()?.unwrap();
        let before = published.stamp.steps.last_step;
        let after = next.stamp.steps.last_step;
        assert_eq!(published.stamp.submission_frame + 1, time.frame_id);
        assert_eq!(next.stamp.submission_frame, time.frame_id);
        assert_eq!(after - before, u64::from(time.steps.count));
        assert_eq!(new_hit, target.x <= 0.02);
        println!(
            "{fps},{speed},{},{before},{after},{old_hit},{new_hit},{old_land},{new_land},{old_state:?},{new_state:?}",
            time.frame_id
        );
        solver.recycle_output(published);
        published = next;
    }
    assert_eq!(counts, [1, u32::from(speed == 0.)]);
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let bank = MotionBank::load_from_dir(Path::new("assets/motion"))?;
    println!(
        "fps,speed_mps,frame,previous_step,end_step,old_hit,new_hit,old_land,new_land,old_state,new_state"
    );
    for (fps, speed) in [(60, 0.), (120, 3.), (60, 3.), (30, 3.), (24, 3.), (10, 3.)] {
        run(&bank, fps, speed)?;
    }
    Ok(())
}
