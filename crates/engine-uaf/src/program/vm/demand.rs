//! Each sparse endpoint keeps a rotation recipe and at most one frozen
//! opaque result. No graph memory, clocks or borrowed assets escape.
use super::{EvaluationVm, Task};
use crate::{
    BoneDemand, CompactPose, MotionBank, UafEvalContext, UafInstance, motion_bank::lod::JointPlan,
};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub(super) struct Recipe {
    tasks: Vec<Task>,
    pub(super) frozen: Vec<glam::Quat>,
}

#[derive(Clone, Debug)]
pub(in crate::program) struct DeferredEndpoints {
    plan: Arc<JointPlan>,
    /// Extra reads live only for this pair of endpoints, never for a rig.
    pub(super) expanded: Vec<usize>,
    pub(super) previous: Recipe,
    pub(super) current: Recipe,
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
    pub(super) fn begin_demand<'a>(
        &mut self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        plan: Option<&'a Arc<JointPlan>>,
    ) -> BoneDemand<'a> {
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
                current: Recipe::default(),
                previous: Recipe::default(),
            })
        });
        std::mem::swap(&mut endpoints.current, &mut endpoints.previous);
        // Once per physical buffer on entry. No dense reset in steady state.
        if endpoints.current.tasks.is_empty() {
            inst.current_pose.rotations.fill(glam::Quat::IDENTITY);
        }
        endpoints.current.tasks.clear();
        endpoints.current.frozen.clear();
        endpoints.expanded.clear();
        BoneDemand::sparse(&plan.channels)
    }

    pub(super) fn record_demand(&self, inst: &mut UafInstance) {
        if let Some(d) = &mut inst.program.deferred {
            // MotionMatch is already frozen to a concrete sequence sample.
            d.current
                .tasks
                .extend(self.tasks.iter().copied().filter(|op| {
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
        recipe: &Recipe,
        endpoint: &mut CompactPose,
        demand: BoneDemand<'_>,
    ) {
        if recipe.tasks.is_empty() {
            return;
        }
        self.begin_poses(bank.graph.evaluation(), bank.bone_names.len());
        // Only exchange the rotation buffer. Curves, hip and pose history
        // stay exactly as published, even across clock-only frames.
        let mut pose = CompactPose::identity(0);
        std::mem::swap(&mut pose.rotations, &mut endpoint.rotations);
        let mut depth = 0;
        for &task in &recipe.tasks {
            if let Some(inputs) = task.frozen_inputs(bank.graph.evaluation()) {
                // Never re-enter a live extension or stateful modifier during
                // a pose read. Its inputs live on the original stack.
                depth -= inputs;
                demand.for_each_mut(&mut pose.rotations, |j, q| *q = recipe.frozen[j]);
                continue;
            }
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
