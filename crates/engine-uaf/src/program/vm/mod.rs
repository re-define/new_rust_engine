//! Lower the currently relevant graph into a worker-local task list, then apply it.

mod compose;
mod demand;
mod eval;
mod request;
pub(super) use demand::DeferredEndpoints;
mod lower;
mod planner;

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
    pub(super) pending: Vec<Work>,
    pub(super) nested: Option<Box<EvaluationVm>>,
    pub(super) stack: Vec<CompactPose>,
    pub(super) cache: Vec<CompactPose>,
    pub(super) mesh_a: Vec<glam::Quat>,
    pub(super) mesh_b: Vec<glam::Quat>,
    pub(super) sources_scratch: Vec<walk::Edge>,
}

pub(super) enum Work {
    Visit(usize),
    Run(Task),
}

pub(super) fn pose_slot(
    poses: &mut Vec<CompactPose>,
    slot: usize,
    bones: usize,
) -> &mut CompactPose {
    if slot >= poses.len() {
        poses.resize_with(slot + 1, || CompactPose::identity(0));
    }
    let pose = &mut poses[slot];
    pose.rotations.resize(bones, glam::Quat::IDENTITY);
    pose
}
