//! Fixed-step owner for an actor's existing graph and VM. There is only one
//! copy of the node memory. Checkpoints therefore include dynamic child graphs,
//! pending events, clocks, pose history and both interpolation endpoints.
use super::*;
use crate::SkeletonBankBinding;
use engine_assets::SkeletonAsset;
use engine_core::{motion::MotionMix, time::FIXED_DT};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum GraphDrive {
    /// Update with the accepted movement and contact signals.
    #[default]
    FollowMover,
    /// Run Update before collision, evaluate the pose after the sweep.
    RootMotion { mix: MotionMix, drive_facing: bool },
}

#[derive(Clone, Copy, Debug)]
pub struct GraphResult {
    pub step_id: u64,
    pub root: RootMotionDelta,
    pub accepted: RootMotionDelta,
}

#[derive(Clone, Copy)]
pub struct StepRig<'a> {
    pub skeleton: &'a SkeletonAsset,
    pub binding: &'a SkeletonBankBinding,
}

#[derive(Clone, Debug)]
pub struct SimulationState {
    drive: GraphDrive,
    last: Option<GraphResult>,
    pending: Option<(u64, RootMotionDelta)>,
    count: usize,
    pair: bool,
    impact: (f32, Option<f32>),
    alpha: f32,
    pub(super) events: Vec<AnimationNotify>,
    pub(super) changes: Vec<StateChange>,
}
impl SimulationState {
    /// A proposal belongs to a live sweep. Neither a rollback source nor its
    /// destination may be between Update and the matching accepted result.
    pub(super) fn can_restore(&self, other: &Self) -> bool {
        self.pending.is_none() && other.pending.is_none() && self.drive == other.drive
    }

    pub fn drive(&self) -> GraphDrive {
        self.drive
    }
    pub fn latest(&self) -> Option<GraphResult> {
        self.last
    }
    pub fn steps_this_frame(&self) -> usize {
        self.count
    }
    pub fn display_alpha(&self) -> f32 {
        if self.pair { self.alpha } else { 1. }
    }
}

impl UafInstance {
    pub fn simulation(&self) -> Option<&SimulationState> {
        self.simulation.as_deref()
    }
    /// Change movement authority without restarting graph clocks.
    pub fn enable_simulation(&mut self, drive: GraphDrive) {
        if let Some(s) = &mut self.simulation {
            s.drive = drive;
            return;
        }
        if self.last_evaluation.revision == 0 {
            self.current_pose.hip = glam::Vec3::ZERO;
            self.prev_pose.copy_from(&self.current_pose);
        }
        self.history.clear();
        self.invalidate_cadence();
        self.simulation = Some(Box::new(SimulationState {
            drive,
            last: None,
            pending: None,
            count: 0,
            pair: false,
            impact: Default::default(),
            alpha: 1.,
            events: Vec::new(),
            changes: Vec::new(),
        }));
    }
    /// Rigid-body feedback can arrive on a frame with zero Mover steps.
    /// Keep its peak and latest end value until the next admitted tick.
    pub fn buffer_simulation_impact(&mut self, peak: f32, end: Option<f32>) {
        if let Some(s) = &mut self.simulation {
            s.impact.0 = s.impact.0.max(peak);
            s.impact.1 = end.or(s.impact.1);
        }
    }
    pub fn take_simulation_impact(&mut self) -> (f32, Option<f32>) {
        self.simulation
            .as_mut()
            .map(|s| std::mem::take(&mut s.impact))
            .unwrap_or_default()
    }
    pub fn disable_simulation(&mut self) {
        if self.simulation.take().is_some() {
            self.program.clocks.events.clear();
            self.program.changes.clear();
            self.history.clear();
            self.invalidate_cadence();
        }
    }
    /// Once per display frame, even when no simulation steps were scheduled.
    /// A discontinuity discards interpolation and contact history, not node state.
    pub fn begin_simulation_frame(&mut self, alpha: f32, reset: bool) {
        let Some(s) = self.simulation.as_mut() else {
            return;
        };
        s.events.clear();
        s.changes.clear();
        s.count = 0;
        s.alpha = if alpha.is_finite() {
            alpha.clamp(0., 1.)
        } else {
            1.
        };
        if reset {
            s.last = None;
            s.impact = Default::default();
            s.pending = None;
            s.pair = false;
            self.release_foot_locks();
            self.history.clear();
        }
    }
}

impl TraitStack {
    /// Admit only distinct, ordered simulation ticks. The display delta is
    /// intentionally ignored. A gap never advances skipped ticks on wake.
    pub fn update_step(
        &self,
        id: u64,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        rig: Option<StepRig>,
    ) -> Option<RootMotionDelta> {
        let state = inst.simulation.as_mut()?;
        if state.pending.is_some() || state.last.is_some_and(|s| s.step_id >= id) {
            return None;
        }
        let graph = ctx.bank.graph.evaluation();
        state.pair = inst.program.graph_id == graph.id
            && state
                .last
                .is_some_and(|s| s.step_id.checked_add(1) == Some(id));
        if !state.pair {
            inst.history.clear();
            inst.release_foot_locks();
        }
        if let Some(rig) = rig {
            let scope = graph.instance_history_scope(inst, ctx.bank.matching_needs_feet());
            inst.history.prepare(
                graph.history,
                scope,
                rig.binding,
                rig.skeleton.joint_names.len(),
            );
        }
        let tick = UafEvalContext {
            dt: FIXED_DT,
            ..*ctx
        };
        inst.prepare_fixed_pose(ctx.bank);
        graph.update(self, &tick, inst);
        let root = inst.last_root_motion;
        inst.simulation.as_mut()?.pending = Some((id, root));
        Some(root)
    }

    /// Commit one previously updated tick. FK for motion history uses only
    /// accepted, fixed-step transforms. Presentation runs no node callbacks.
    pub fn evaluate_step(
        &self,
        id: u64,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        rig: Option<StepRig>,
        accepted: RootMotionDelta,
    ) -> bool {
        let Some((pending, root)) = inst.simulation.as_ref().and_then(|s| s.pending) else {
            return false;
        };
        if pending != id || ctx.bank.graph.evaluation().id != inst.program.graph_id {
            return false;
        }
        let tick = UafEvalContext {
            dt: FIXED_DT,
            ..*ctx
        };
        crate::traits::presentation::evaluate_simulation(self, &tick, inst, rig);
        let state = inst.simulation.as_mut().unwrap();
        state.pending = None;
        state.count += 1;
        state.last = Some(GraphResult {
            step_id: id,
            root,
            accepted,
        });
        if !state.pair {
            inst.prev_pose.copy_from(&inst.current_pose);
        }
        for event in &mut inst.program.clocks.events {
            event.step_id = Some(id);
        }
        state.events.append(&mut inst.program.clocks.events);
        state.changes.append(&mut inst.program.changes);
        inst.last_root_motion = accepted;
        true
    }
}
