//! Exercise the authored skin with Mover, simulation activity, UAF and GPU
//! submission enabled. Check the physical root and both ankle trajectories.
use super::*;
use glam::{DVec3, Vec3};

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_delivery_motion() -> Result<()> {
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        size: [704, 396],
        npcs: 48,
        ..Default::default()
    };
    let (mut engine, mut sky) = run.load_offscreen(&scene)?;
    assert_eq!(engine.agent_ids().len(), run.npcs);
    let id = engine.agent_ids()[0];
    let start = engine.agent(id).unwrap().mover.state.position;
    let view = (
        start + DVec3::new(0.45, 1.43, 9.),
        start + DVec3::new(0., 0.74, 3.1),
    );
    crate::camera::prime_view(&mut engine.world, scene.camera(), view, run.size)?;
    let (_, rig) = engine
        .assets
        .iter::<engine_assets::SkeletonAsset>()
        .into_iter()
        .find(|(_, r)| r.joint_names.iter().any(|n| n == "foot_l"))
        .unwrap();
    let feet = ["foot_l", "foot_r"].map(|name| {
        let i = rig.joint_names.iter().position(|n| n == name).unwrap();
        (
            i,
            rig.inverse_bind_matrices[i]
                .inverse()
                .transform_point3(Vec3::ZERO),
        )
    });
    let mut last = start;
    let mut walk = 0.;
    let mut max_step = 0f64;
    let mut grounded = 0;
    let mut previous = None;
    let mut high = 0f32;
    let mut low = f32::INFINITY;
    let mut max_dy = 0f32;
    let mut furthest = 0f64;
    let mut slip = 0.0f32;
    let mut contacts = [0, 0];
    let mut steady_frames = 0;
    let mut high_support = 0f32;
    let mut airborne = 0;
    let mut turns = 0;
    let mut returned = 0f64;
    for frame in -8..390 {
        let input = if frame < 0 {
            FrameInput::WARMUP
        } else {
            FrameInput::offline(30)?
        };
        let cel = sky.publish_daylight(
            &mut engine.sim.world,
            engine.studio.hour_override,
            false,
            input,
        );
        let camera = make_camera(scene.camera(), view, run.size, run.size, &cel, [0.; 2]);
        let out = engine.step_frame(camera, input, false, None, cel.phase)?;
        assert_eq!(out.metrics.gpu_stream.static_blocks.skipped_transitions, 0);
        let agent = engine.agent(id).unwrap();
        let state = agent.mover.state;
        let p = state.position;
        if frame < 0 {
            continue;
        }
        assert!(state.velocity.is_finite() && p.is_finite() && state.orientation.is_finite());
        let step = last.distance(p);
        max_step = max_step.max(step);
        walk += step;
        last = p;
        grounded += usize::from(state.grounded);
        furthest = furthest.max(p.z - start.z);
        returned = returned.max(furthest - (p.z - start.z));
        if state.velocity.z < -0.5 {
            turns += 1;
        }
        assert_eq!(agent.uaf.palette.len(), rig.joint_names.len());
        let height = feet.map(|(i, bind)| agent.uaf.palette[i].transform_point3(bind).y - bind.y);
        for (h, last_y) in height.into_iter().zip(previous.unwrap_or(height)) {
            assert!(h.is_finite());
            high = high.max(h);
            low = low.min(h);
            max_dy = max_dy.max((h - last_y).abs());
        }
        // Each foot supports one half of the cycle. Measure horizontal
        // displacement against full-weight locks during steady locomotion.
        let support = height[0].min(height[1]);
        high_support = high_support.max(support);
        airborne += usize::from(support > 0.015);
        // The authored walk covers 0.8 m in 24 samples at 30 Hz. Measure
        // both directions after half a second at cruising speed. Avoidance,
        // braking and pivots intentionally release the horizontal IK anchor.
        steady_frames = if state.velocity.z.abs() >= 1.0 {
            steady_frames + 1
        } else {
            0
        };
        if steady_frames >= 15 {
            // IK and skinning use the interpolated display root. The latest
            // physics root leads it by up to one full 60 Hz step.
            let (display, facing) = agent.mover.display_pose(out.time.steps.alpha).unwrap();
            for (slot, (i, bind)) in feet.into_iter().rev().enumerate() {
                if agent.uaf.foot_lock_blend[slot] < 0.999 {
                    continue;
                }
                let Some(anchor) = agent.uaf.foot_lock_world[slot] else {
                    continue;
                };
                let ankle = agent.uaf.palette[i].transform_point3(bind);
                let point = display + (facing * ankle).as_dvec3();
                let d = (point - anchor).as_vec3();
                slip = slip.max(d.x.hypot(d.z));
                contacts[usize::from(state.velocity.z < 0.)] += 1;
            }
        }
        previous = Some(height);
    }
    println!(
        "Pico walked {walk:.3}m grounded={grounded} turns={turns} return={returned:.3} far={furthest:.3} step={max_step:.4}m ankle=[{low:.4}, {high:.4}] peak change={max_dy:.4}"
    );
    println!(
        "Pico peak support lift={high_support:.5} airborne={airborne} locked={contacts:?} horizontal drift={slip:.6}"
    );
    assert!(contacts[0] > 110 && contacts[1] > 0 && slip < 0.004);
    assert!(airborne == 0);
    assert!(grounded >= 388 && max_step < 0.05 && walk > 10.);
    assert!(furthest > 7. && returned > 2.);
    assert!(high > 0.07 && high < 0.14 && low > -0.008 && max_dy < 0.045);
    Ok(())
}

/// Exercise both ECS selection paths in the same live scene. A missing or
/// duplicated fixed-step evaluation cannot hide in a whole-frame counter.
#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_mixed_graph_clocks_count_actual_work() -> Result<()> {
    use engine_uaf::{GraphDrive, UafInstance};

    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        size: [448, 252],
        npcs: 48,
        ..Default::default()
    };
    let (mut engine, mut sky) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    let lead = engine.agent_ids()[0];
    let start = engine.agent(lead).unwrap().mover.state.position;
    let view = (start + DVec3::new(0.45, 1.43, 5.), start + DVec3::Y * 0.74);
    crate::camera::prime_view(&mut engine.world, scene.camera(), view, run.size)?;
    let mut advance =
        |engine: &mut engine_runtime::EngineRuntime, input: FrameInput| -> Result<_> {
            let before: u64 = engine.npcs().map(|a| a.uaf.last_evaluation.revision).sum();
            let cel = sky.publish_daylight(
                &mut engine.sim.world,
                engine.studio.hour_override,
                false,
                input,
            );
            let camera = make_camera(scene.camera(), view, run.size, run.size, &cel, [0.; 2]);
            let out = engine.step_frame(camera, input, false, None, cel.phase)?;
            let after: u64 = engine.npcs().map(|a| a.uaf.last_evaluation.revision).sum();
            assert_eq!(after - before, engine.evaluated_poses as u64);
            Ok(out.time.steps)
        };
    for _ in 0..8 {
        advance(&mut engine, FrameInput::WARMUP)?;
    }
    let initial = advance(&mut engine, FrameInput::BENCHMARK)?;
    // Registration order also contains sleeping, distant pedestrians. Choose
    // three movers that actually ran, with an ordinary one between the two
    // fixed-step actors. None of them may stop advancing during the test.
    let (ordinary, other) = {
        let mut active = engine
            .npcs()
            .filter(|a| a.mover.last_step_id() == Some(initial.last_step))
            .map(|a| a.entity);
        assert_eq!(active.next(), Some(lead));
        (
            active.next().expect("active ordinary controller"),
            active.next().expect("second active fixed-step controller"),
        )
    };
    for id in [lead, other] {
        engine
            .world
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
        let plan = advance(&mut engine, input)?;
        for id in [lead, other] {
            let agent = engine.agent(id).unwrap();
            let graph = agent.uaf.simulation().unwrap();
            assert_eq!(graph.steps_this_frame(), plan.count as usize);
            assert_eq!(graph.latest().unwrap().step_id, plan.last_step);
            assert_eq!(agent.mover.last_step_id(), Some(plan.last_step));
            assert!(agent.uaf.palette.iter().all(|p| p.is_finite()));
        }
        let actor = engine.agent(ordinary).unwrap();
        assert!(actor.uaf.simulation().is_none());
        assert_eq!(actor.mover.last_step_id(), Some(plan.last_step));
    }
    for id in [lead, other] {
        engine
            .world
            .component_mut::<UafInstance>(id)
            .unwrap()
            .disable_simulation();
    }
    let revision = engine.agent(lead).unwrap().uaf.last_evaluation.revision;
    advance(&mut engine, FrameInput::offline(10)?)?;
    assert_eq!(
        engine.agent(lead).unwrap().uaf.last_evaluation.revision,
        revision + 1
    );
    Ok(())
}
