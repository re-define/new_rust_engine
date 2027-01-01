//! Lower the currently relevant graph into a worker-local task list, then apply it.

mod compose;
mod demand;
mod eval;
mod lower;
mod planner;
mod pool;
mod request;
mod template;

pub(super) use demand::DeferredEndpoints;
pub(super) use template::Template;

use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) enum Task {
    HoldPrevious,
    Previous,
    Reference,
    Sequence(mover::Sample),
    Tracks(usize),
    Operation(usize),
    Traversal(TraversalSample),
    Inertialize,
    Hip(glam::Vec3),
    Legs(f32, [[f32; 2]; 2]),
    Overlay(f32),
    DoubleJump(f32),
    Hit(f32),
    Push,
    Blend(f32, Mask, bool, crate::BlendRotationSpace),
    BranchRecord(usize),
    BranchApplyCapture(usize),
    CapturePoseHistory(usize),
    OffsetRootBone(usize),
    StrafeWarping(usize),
    InjectionSite(usize),
    Layers(usize),
    Decorator(usize),
    Cache(usize),
    Restore(usize),
}

#[derive(Default)]
pub(crate) struct EvaluationVm {
    planner: Option<Box<planner::Planner>>,
    pub(super) tasks: Vec<Task>,
    lowering: lower::Lowering,
    nested: Option<Box<EvaluationVm>>,
    poses: pool::PosePool,
    mesh_a: Vec<glam::Quat>,
    mesh_b: Vec<glam::Quat>,
}
