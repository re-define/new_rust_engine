//! A sparse display records only the pure rotation instructions for its two
//! interpolation endpoints. No graph memory, clocks or borrowed assets escape.
use super::{EvaluationVm, Task};
use crate::{
    BoneDemand, CompactPose, MotionBank, UafEvalContext, UafInstance, motion_bank::lod::JointPlan,
};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(in crate::program) struct DeferredEndpoints {
    plan: Arc<JointPlan>,
    /// Extra reads live only for this pair of endpoints, never for a rig.
    pub(super) expanded: Vec<usize>,
    pub(super) previous: Vec<Task>,
    pub(super) current: Vec<Task>,
}

impl DeferredEndpoints {
    pub(super) fn valid(&self) -> &[usize] {
        if self.expanded.is_empty() {
            &self.plan.channels
        } else {
            &self.expanded
        }
    }
}

impl UafInstance {
    /// Sorted bank rotation channels valid on both endpoints. None means dense.
    pub fn evaluated_channels(&self) -> Option<&[usize]> {
        if self.program.graph_id != 0 && !self.program.pose_published {
            return Some(&[]);
        }
        self.program
            .deferred
            .as_deref()
            .map(DeferredEndpoints::valid)
    }

    pub(crate) fn pose_query_ready(&self, bank: &MotionBank) -> bool {
        self.program
            .deferred
            .as_ref()
            .is_none_or(|d| d.plan.query == bank.pose_query_generation())
    }

    pub(crate) fn retire_deferred_pose(&mut self) {
        if self.program.deferred.take().is_some() {
            // A rebind must reset even when the replacement has the same bone count.
            self.program.pose_published = false;
            self.current_pose = CompactPose::identity(0);
            self.prev_pose = CompactPose::identity(0);
        }
    }

    pub(crate) fn pose_demand_changed(&self, plan: Option<&Arc<JointPlan>>) -> bool {
        self.program
            .deferred
            .as_ref()
            .is_some_and(|d| plan.is_none_or(|p| !Arc::ptr_eq(&d.plan, p)))
    }

    /// Materialize the two local poses without advancing this actor. A new
    /// graph must bind and evaluate before it can supply a full pose.
    pub(crate) fn ensure_full_pose(&mut self, bank: &MotionBank) -> bool {
        if self.program.deferred.is_none() {
            return self
                .graph_generation()
                .is_none_or(|id| id == bank.graph.evaluation().generation());
        }
        // This can run inside Update (a cut). Never reborrow the TLS worker.
        EvaluationVm::default().restore_pose_endpoints(bank, self)
    }
}

impl EvaluationVm {
    /// Update already advanced sequence clocks and delivered notifies. Only a
    /// leaf with no arbitrary operation, cache, curves or hip contribution can
    /// disappear here. Mesh-space interpolation may still depend on its parents.
    pub(super) fn layer_unused(
        &self,
        start: usize,
        graph: &crate::program::EvaluationGraph,
        bank: &MotionBank,
        channels: &[usize],
    ) -> bool {
        use crate::program::Mask;
        let [
            Task::Push,
            Task::Sequence(_) | Task::Traversal(_) | Task::Reference,
            Task::Blend(_, mask, _, crate::BlendRotationSpace::Local),
            ..,
        ] = &self.tasks[start..]
        else {
            return false;
        };
        let weights = match mask {
            Mask::FullBody => return false,
            Mask::UpperBody => &bank.upper_body_mask.weights,
            Mask::Named(i) if graph.masks[*i].hip == 0. => &graph.masks[*i].weights,
            Mask::Named(_) => return false,
        };
        graph.schema.is_empty() && channels.iter().all(|&i| weights[i] == 0.)
    }

    pub(super) fn begin_demand<'a>(
        &mut self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        plan: Option<&'a Arc<JointPlan>>,
    ) -> BoneDemand<'a> {
        let plan = plan.filter(|p| {
            p.generation == inst.program.graph_id
                && p.query == ctx.bank.pose_query_generation()
                && p.channels.len() < ctx.bank.bone_names.len()
                && self.tasks.iter().all(|task| match task {
                    Task::Reference
                    | Task::Sequence(_)
                    | Task::Traversal(_)
                    | Task::Push
                    | Task::Blend(..)
                    | Task::Cache(_)
                    | Task::Restore(_)
                    | Task::Tracks(_)
                    | Task::CapturePoseHistory(_) => true,
                    Task::MotionMatch => !ctx.bank.poses.is_empty(),
                    Task::Hip(_)
                    | Task::Legs(..)
                    | Task::Overlay(_)
                    | Task::DoubleJump(_)
                    | Task::Hit(_) => true,
                    // Captures, procedures and third-party operators can read
                    // arbitrary channels. Only a live task forces a dense solve.
                    _ => false,
                })
        });
        if inst.pose_demand_changed(plan) {
            self.restore_pose_endpoints(ctx.bank, inst);
        }
        inst.begin_pose(ctx.dt);
        let Some(plan) = plan else {
            return BoneDemand::default();
        };
        let endpoints = inst.program.deferred.get_or_insert_with(|| {
            Box::new(DeferredEndpoints {
                plan: Arc::clone(plan),
                expanded: Vec::new(),
                current: Vec::new(),
                previous: Vec::new(),
            })
        });
        std::mem::swap(&mut endpoints.current, &mut endpoints.previous);
        // Once per physical buffer on entry. No dense reset in steady state.
        if endpoints.current.is_empty() {
            inst.current_pose.rotations.fill(glam::Quat::IDENTITY);
        }
        endpoints.current.clear();
        endpoints.expanded.clear();
        BoneDemand::sparse(&plan.channels)
    }

    pub(super) fn record_demand(&self, inst: &mut UafInstance) {
        if let Some(d) = &mut inst.program.deferred {
            // MotionMatch is already frozen to a concrete sequence sample.
            d.current.extend(self.tasks.iter().copied().filter(|op| {
                !matches!(
                    op,
                    Task::Tracks(_) | Task::CapturePoseHistory(_) | Task::Hip(_)
                )
            }));
        }
    }

    pub(crate) fn restore_pose_endpoints(
        &mut self,
        bank: &MotionBank,
        inst: &mut UafInstance,
    ) -> bool {
        let Some(d) = &inst.program.deferred else {
            return true;
        };
        if d.plan.generation != bank.graph.evaluation().generation() {
            return false;
        }
        self.recover_rotations(
            bank,
            &d.previous,
            &mut inst.prev_pose,
            BoneDemand::default(),
        );
        self.recover_rotations(
            bank,
            &d.current,
            &mut inst.current_pose,
            BoneDemand::default(),
        );
        inst.program.deferred = None;
        true
    }

    pub(super) fn recover_rotations(
        &mut self,
        bank: &MotionBank,
        ops: &[Task],
        endpoint: &mut CompactPose,
        demand: BoneDemand<'_>,
    ) {
        if ops.is_empty() {
            return;
        }
        // Only exchange the rotation buffer. Curves, hip and pose history
        // stay exactly as published, even across clock-only frames.
        let mut pose = CompactPose::identity(0);
        std::mem::swap(&mut pose.rotations, &mut endpoint.rotations);
        let mut depth = 0;
        for &task in ops {
            self.run_pose_task(
                task,
                &mut pose,
                &mut depth,
                &mut super::eval::PoseContext {
                    graph: bank.graph.evaluation(),
                    bank,
                    demand,
                    blended: &mut 0,
                },
            );
        }
        debug_assert_eq!(depth, 0);
        endpoint.rotations = pose.rotations;
    }
}
