use super::*;
use crate::MixMode;
use engine_core::time::StepPlan;

#[derive(Default)]
struct Probe {
    proposed: Vec<u64>,
    resolved: Vec<u64>,
    jumps: Vec<u8>,
    accepted: RootMotionDelta,
    fail: bool,
}

impl StepGraph for Probe {
    fn propose(&mut self, s: GraphStep) -> Option<GraphMove> {
        self.proposed.push(s.step_id);
        assert_eq!(s.previous_accepted.translation, self.accepted.translation);
        Some(GraphMove {
            delta: RootMotionDelta {
                translation: Vec3::new(0., -1., if self.fail { f32::NAN } else { 0.05 }),
                yaw_delta: 0.,
            },
            mix: MixMode::Override,
            preserve_vertical: true,
            drive_facing: false,
        })
    }

    fn resolve(&mut self, s: ResolvedStep) {
        self.resolved.push(s.report.step_id);
        self.jumps.push(s.events.jump);
        self.accepted = s.report.accepted;
        assert_eq!(self.proposed, self.resolved);
    }
}

fn run(m: &mut MoverComponent, g: &mut Probe, cmd: MoverInputCmd, last_step: u64, count: u32) {
    m.simulate(
        &cmd,
        None,
        StepPlan {
            last_step,
            count,
            alpha: 0.,
        },
        MotionSources {
            graph: Some(g),
            ..Default::default()
        },
    );
}

#[test]
fn one_receipt_per_new_step_keeps_frame_edges_and_ignores_invalid_samples() {
    let mut mover = MoverComponent::new(EntityId::new(3, 1), DVec3::ZERO, Quat::IDENTITY);
    let mut graph = Probe::default();
    run(
        &mut mover,
        &mut graph,
        MoverInputCmd {
            jump_pressed: true,
            ..Default::default()
        },
        0,
        0,
    );
    assert!(graph.proposed.is_empty());
    run(&mut mover, &mut graph, MoverInputCmd::default(), 3, 3);
    assert_eq!(graph.jumps, [1, 0, 0]);
    assert_eq!(mover.events.jump, 1);
    assert!(mover.state.position.y > 0.);
    assert!((mover.events.motion_root.unwrap().translation.z - 0.15).abs() < 1e-6);
    run(&mut mover, &mut graph, MoverInputCmd::default(), 3, 3);
    run(&mut mover, &mut graph, MoverInputCmd::default(), 5, 4);
    assert_eq!(graph.proposed, [1, 2, 3, 4, 5]);
    assert!((mover.state.position.z - 0.25).abs() < 1e-6);
    graph.fail = true;
    run(&mut mover, &mut graph, MoverInputCmd::default(), 6, 1);
    assert!(mover.state.position.is_finite() && mover.steps()[0].animation.is_none());
    assert_eq!(graph.resolved.last(), Some(&6));
}

#[test]
fn graph_cannot_replace_dash_or_explicit_displacement_even_if_it_submits_a_move() {
    let mut mover = MoverComponent::new(EntityId::new(8, 2), DVec3::ZERO, Quat::IDENTITY);
    let mut graph = Probe::default();
    mover.queue_layered_move(Box::new(crate::DashMove {
        direction: Vec3::X,
        speed: 6.,
        remaining_s: 0.01,
    }));
    run(&mut mover, &mut graph, Default::default(), 1, 1);
    assert!(mover.state.position.abs_diff_eq(DVec3::X * 0.1, 1e-6));
    let root = RootMotionDelta {
        translation: -Vec3::X * 0.1,
        yaw_delta: 0.,
    };
    run(
        &mut mover,
        &mut graph,
        MoverInputCmd {
            warped_root_motion: Some(root),
            ..Default::default()
        },
        2,
        1,
    );
    assert!(mover.state.position.length() < 1e-6);
    assert_eq!(graph.resolved, [1, 2]);
}
