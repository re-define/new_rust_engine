//! Optional actor-local graph. This module owns neither a VM nor a skeleton.
//! The caller lends the instance for the admitted steps and checkpoints it
//! together with the Mover. No graph reference escapes a simulation call.
use super::*;

#[derive(Default)]
pub struct MotionSources<'a> {
    pub traversal: Option<&'a dyn crate::TraversalMotion>,
    pub actions: Option<&'a dyn MotionProgram>,
    pub graph: Option<&'a mut dyn StepGraph>,
}

pub struct GraphStep<'a> {
    pub entity: EntityId,
    pub step_id: u64,
    pub dt: f32,
    pub state: &'a MoverSyncState,
    pub command: &'a MoverInputCmd,
    pub trajectory: TrajectoryPrediction,
    pub proposed: RootMotionDelta,
    pub previous_accepted: RootMotionDelta,
    /// Explicit root motion, traversal and layered impulses retain priority.
    pub can_drive: bool,
}

pub struct ResolvedStep<'a> {
    pub entity: EntityId,
    pub dt: f32,
    pub state: &'a MoverSyncState,
    pub command: &'a MoverInputCmd,
    pub trajectory: TrajectoryPrediction,
    pub report: &'a StepReport,
    pub slide_phase: Option<f32>,
    /// Only this step's edges, not the aggregate of its display frame.
    pub events: &'a MovementEvents,
}

#[derive(Clone, Copy, Debug)]
pub struct GraphMove {
    pub delta: RootMotionDelta,
    pub mix: MixMode,
    pub preserve_vertical: bool,
    pub drive_facing: bool,
}

pub trait StepGraph {
    /// Before the sweep. A graph following gameplay motion can do all its
    /// work in resolve. A driving graph may submit at most one proposal.
    fn propose(&mut self, _step: GraphStep<'_>) -> Option<GraphMove> {
        None
    }
    /// Exactly once per admitted step, including steps without a proposal.
    fn resolve(&mut self, step: ResolvedStep<'_>);
}

impl ProposedMove {
    pub(super) fn apply_graph(
        &mut self,
        motion: GraphMove,
        dt: f32,
    ) -> Option<(RootMotionDelta, bool)> {
        let delta = motion.delta;
        if !delta.translation.is_finite()
            || !delta.yaw_delta.is_finite()
            || matches!(motion.mix,MixMode::Blend(w) if !(0.0..=1.0).contains(&w))
        {
            return None;
        }
        let mut mixed = *self;
        mixed.mix(
            motion.mix,
            Self {
                linear_velocity: delta.translation / dt,
                delta_yaw: delta.yaw_delta,
            },
        );
        if motion.preserve_vertical {
            mixed.linear_velocity.y = self.linear_velocity.y;
        }
        if !mixed.linear_velocity.is_finite() || !mixed.delta_yaw.is_finite() {
            return None;
        }
        *self = mixed;
        Some((delta, motion.drive_facing))
    }
}

impl MovementEvents {
    pub(super) fn accumulate(&mut self, step: Self) {
        if step.jump > 0 {
            self.jump = step.jump;
        }
        if step.landed {
            self.landed = true;
            self.landing_speed = step.landing_speed;
        }
        self.vault_started |= step.vault_started;
        self.mantle_started |= step.mantle_started;
        self.slide_started |= step.slide_started;
        self.slide_ended |= step.slide_ended;
        self.traversal_root.translation += step.traversal_root.translation;
        self.traversal_root.yaw_delta += step.traversal_root.yaw_delta;
        if let Some(delta) = step.motion_root {
            let root = self.motion_root.get_or_insert_with(Default::default);
            root.translation += delta.translation;
            root.yaw_delta += delta.yaw_delta;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
