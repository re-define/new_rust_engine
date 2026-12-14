//! Compare batches of the same contact at different submission rates.
use engine_assets::ColliderShape;
use engine_core::{
    EntityId,
    time::{EngineClock, FrameInput},
};
use engine_physics::{
    BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsThread, RapierBackend,
};
use engine_uaf::{AnimState, CompactPose, GraphPlayer, MotionBank, PhysicsAnimFeedback};
use glam::{DVec3, Quat, Vec3};
use std::path::Path;

fn run(bank: &MotionBank, fps: u32, mass: f32) -> anyhow::Result<()> {
    let mut clock = EngineClock::default();
    let mut solver = PhysicsThread::spawn(RapierBackend::new())?;
    let mut setup = PhysicsInputBuffer::default();
    let floor = PhysicsBodySpawn {
        entity: EntityId::new(1, 1),
        kind: BodyKind::Kinematic,
        position: DVec3::new(0., -0.1, 0.),
        rotation: Quat::IDENTITY,
        shape: ColliderShape::Box {
            half_extents: [1., 0.1, 1.],
        }
        .into(),
        mass: 1.,
        friction: 0.5,
        restitution: 0.,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    };
    let ball = PhysicsBodySpawn {
        entity: EntityId::new(2, 1),
        kind: BodyKind::Dynamic,
        position: DVec3::Y * 0.4,
        shape: ColliderShape::Sphere { radius: 0.4 }.into(),
        mass,
        ..floor.clone()
    };
    setup.spawn_bodies.extend([floor, ball]);
    solver.submit_step(setup, clock.advance(FrameInput::WARMUP))?;
    let input = FrameInput::offline(fps)?;
    let mut player = GraphPlayer::default();
    let pose = CompactPose::identity(bank.bone_names.len());
    let mut feedback = PhysicsAnimFeedback {
        grounded: true,
        ..Default::default()
    };
    player.advance(bank, &feedback, 0., &pose);
    loop {
        let output = solver.collect_previous_output()?.unwrap();
        let time = clock.advance(input);
        let stamp = output.stamp;
        assert_eq!(stamp.submission_frame + 1, time.frame_id);
        // Only one pair exists. Map the floor's feedback to a stationary animation.
        assert_eq!(output.contacts.len(), stamp.steps.count as usize);
        assert!((output.dynamic_transforms[0].1.y - 0.4).abs() < 0.01);
        let mut impulses = engine_physics::StepImpulses::default();
        for contact in &output.contacts {
            impulses.record(contact);
        }
        feedback.impact_impulse = impulses.peak();
        feedback.impact_end = impulses.last(stamp.steps.count);
        // advance returns state_changed || hit. Idle stays fixed throughout this run.
        let triggered = player.advance(bank, &feedback, input.dt(), &pose);
        assert_eq!(player.state, AnimState::Idle);
        println!(
            "{fps},{mass},{},{},{},{},{},{:.3},{triggered},{:.3}",
            time.frame_id,
            stamp.submission_frame,
            stamp.steps.count,
            stamp.steps.last_step,
            output.contacts.len(),
            feedback.impact_impulse,
            player.hit_weight
        );
        if stamp.steps.last_step >= 6 {
            break;
        }
        solver.recycle_output(output);
        solver.submit_step(PhysicsInputBuffer::default(), time)?;
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let bank = MotionBank::load_from_dir(Path::new("assets/motion"))?;
    println!(
        "fps,mass_kg,anim_frame,source_frame,source_steps,source_end,contacts,impact,triggered,hit_weight"
    );
    for (fps, mass) in [(60, 20.), (120, 20.), (60, 8.), (30, 8.)] {
        run(&bank, fps, mass)?;
    }
    Ok(())
}
