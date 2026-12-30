//! Optional actor-local graph. This module owns neither a VM nor a skeleton.
//! The caller lends the instance for the admitted steps and checkpoints it
//! together with the Mover. No graph reference escapes a simulation call.

use super::{
    MovementEvents, MoverInputCmd, MoverSyncState, RootMotionDelta, StepReport,
    TrajectoryPrediction,
};
use crate::layered::MixMode;
use engine_core::EntityId;
use engine_core::motion::MotionProgram;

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
