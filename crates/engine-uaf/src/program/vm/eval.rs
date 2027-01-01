//! Prepare and execute one worker-local pose program.
mod extensions;

use super::compose::{BlendCtx, BlendSpec, WeightMap, combine};
use super::{
    EvaluationVm, Task,
    planner::{Output, Planner, Work},
};
use crate::program::*;
use crate::{BoneDemand, motion_bank::lod::JointPlan};

pub(super) struct PoseContext<'a> {
    pub graph: &'a EvaluationGraph,
    pub bank: &'a crate::MotionBank,
    pub demand: BoneDemand<'a>,
    pub blended: &'a mut usize,
}

impl EvaluationVm {
    pub(crate) fn evaluate(
        &mut self,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> RootMotionDelta {
        self.evaluate_for_plan(stack, ctx, inst, None)
    }

    pub(crate) fn evaluate_for_plan(
        &mut self,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        plan: Option<&Arc<JointPlan>>,
    ) -> RootMotionDelta {
        if inst.pose_demand_changed(plan) {
            self.restore_pose_endpoints(ctx.bank, inst);
        }
        self.evaluate_graph(ctx.bank.graph.evaluation(), plan, stack, ctx, inst)
    }

    fn evaluate_graph(
        &mut self,
        graph: &EvaluationGraph,
        plan: Option<&Arc<JointPlan>>,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> RootMotionDelta {
        if inst.program.graph_id != graph.id || inst.program.evaluated == inst.last_update.revision
        {
            return inst.last_root_motion;
        }
        let mut stats = self.lower(graph, ctx, inst);
        debug_assert_eq!(stats.active, inst.last_update.active);
        stats
            .newly_relevant
            .clone_from(&inst.last_update.newly_relevant);
        stats.revision = inst.last_evaluation.revision.wrapping_add(1);
        stats.task_count = self.tasks.len();
        let bones = ctx.bank.bone_names.len();
        stats.requested_rotations = plan.map_or(bones, |p| p.channels.len());
        let plan = plan.filter(|p| {
            p.generation == graph.id
                && p.query == ctx.bank.pose_query_generation()
                && p.channels.len() < bones
        });
        let mut planner = self.planner.take();
        let (output, steps) = match (plan, self.tasks.as_slice()) {
            (None, _) => (Output::Dense, None),
            // A single sample, including steady locomotion, has no edges.
            (Some(_), [Task::Sequence(_) | Task::Traversal(_) | Task::Reference]) => {
                (Output::Sparse, None)
            }
            (Some(p), tasks) => Planner::prepare(&mut planner, tasks, graph, ctx.bank, p),
        };
        let root = self.begin_demand(ctx, inst, plan.filter(|_| output != Output::Dense));
        self.begin_poses(graph, bones);
        stats.evaluated_rotations = root.count(bones);
        self.execute(
            EvalFrame {
                graph,
                stack,
                ctx,
                depth: 0,
                bones,
            },
            inst,
            root,
            steps,
            output,
            &mut stats,
        );
        self.planner = planner;
        self.record_demand(inst);
        inst.last_evaluation = stats;
        inst.program.pose_published = true;
        inst.program.evaluated = inst.last_update.revision;
        inst.last_root_motion
    }

    /// Execute a frozen task stream. Sparse plans can skip tasks, restore
    /// a left operand, or freeze one opaque result for deferred recovery.
    fn execute(
        &mut self,
        mut frame: EvalFrame<'_, '_>,
        inst: &mut UafInstance,
        root: BoneDemand<'_>,
        steps: Option<&Planner>,
        output: Output,
        stats: &mut EvaluationStats,
    ) {
        let EvalFrame {
            graph,
            stack,
            ctx,
            bones,
            ..
        } = frame;
        for ti in 0..self.tasks.len() {
            let demand = match steps.map_or(Work::Run(root, &[]), |p| p.work(ti)) {
                Work::Skip => {
                    stats.skipped_tasks += 1;
                    stats.task_count -= 1;
                    stats.cache_hits -= usize::from(matches!(self.tasks[ti], Task::Restore(_)));
                    continue;
                }
                Work::RestoreLeft(demand) => {
                    frame.depth -= 1;
                    inst.current_pose
                        .copy_from_demanded(&self.poses.stack()[frame.depth], demand);
                    continue;
                }
                Work::Run(demand, copy) => {
                    for &j in copy {
                        inst.current_pose.rotations[j] =
                            self.poses.stack()[frame.depth - 1].rotations[j];
                    }
                    demand
                }
            };
            match self.tasks[ti] {
                Task::Operation(i) => self.eval_operation(graph, ctx, inst, i, &mut frame.depth),
                Task::HoldPrevious => {
                    inst.current_pose.copy_from(&inst.prev_pose);
                    stats.samples += 1;
                }
                Task::Previous => {
                    inst.current_pose
                        .copy_from(inst.graph.frozen_pose().unwrap_or(&inst.prev_pose));
                    inst.current_pose.values.ensure_layout(&graph.schema);
                }
                Task::Tracks(clock) => {
                    let seq = &graph.sequences[clock];
                    let phase = inst.program.clocks.states[clock].phase;
                    for track in &seq.tracks {
                        track.sample(phase, &mut inst.current_pose.values);
                    }
                }
                task @ (Task::Reference
                | Task::Legs(..)
                | Task::DoubleJump(_)
                | Task::Hit(_)
                | Task::Overlay(_)
                | Task::Sequence(_)
                | Task::Traversal(_)
                | Task::Push
                | Task::Blend(..)
                | Task::Cache(_)
                | Task::Restore(_)) => {
                    if matches!(task, Task::Traversal(_) | Task::Sequence(_)) {
                        stats.samples += 1;
                        stats.sampled_rotations += demand.count(bones);
                    }
                    self.run_pose_task(
                        task,
                        &mut inst.current_pose,
                        &mut frame.depth,
                        &mut PoseContext {
                            graph,
                            bank: ctx.bank,
                            demand,
                            blended: &mut stats.blended_rotations,
                        },
                    );
                }
                Task::Hip(offset) => inst.current_pose.hip += offset,
                Task::Inertialize => stack.inertialization.apply(inst, demand),
                Task::Decorator(i) => {
                    inst.program.memory.evaluate(i, ctx, &mut inst.current_pose);
                }
                Task::BranchRecord(slot) => {
                    frame.depth -= 1;
                    let source = &self.poses.stack()[frame.depth];
                    let route = &mut inst.program.routes[slot];
                    let time = route.capture_normalized_time();
                    if let (Some(capture), Some(profile)) =
                        (route.capture.as_mut(), route.capture_profile.as_ref())
                    {
                        capture.record(profile, time, source, &mut inst.current_pose);
                    }
                }
                Task::BranchApplyCapture(slot) => {
                    let route = &inst.program.routes[slot];
                    let time = route.capture_normalized_time();
                    if let (Some(capture), Some(profile)) =
                        (route.capture.as_ref(), route.capture_profile.as_ref())
                    {
                        capture.apply(profile, time, &mut inst.current_pose);
                    }
                }
                Task::CapturePoseHistory(hist_idx) => {
                    let node = &graph.history_nodes[hist_idx];
                    let pose = &inst.current_pose;
                    inst.history.stage_curves(
                        node.curve_channels
                            .iter()
                            .filter_map(|(name, ch)| Some((name.as_str(), ch.get(pose)?))),
                    );
                }
                Task::OffsetRootBone(idx) => {
                    crate::OffsetRootBoneTrait::update_and_apply(
                        &graph.offset_root_nodes[idx],
                        ctx,
                        inst,
                    );
                }
                Task::StrafeWarping(idx) => {
                    crate::StrafeWarpingTrait::apply(&graph.strafe_nodes[idx], ctx, inst);
                }
                Task::InjectionSite(site_idx) => {
                    self.eval_injection_site(&frame, inst, site_idx, stats);
                }
                Task::Layers(slot) => {
                    self.eval_layers(&frame, inst, slot, stats);
                }
            }
            if output == Output::Freeze(ti) {
                let replay = inst.program.deferred.as_mut().expect("sparse output");
                replay
                    .current
                    .frozen
                    .clone_from(&inst.current_pose.rotations);
            }
        }
        debug_assert_eq!(frame.depth, 0);
    }

    fn eval_operation(
        &self,
        graph: &EvaluationGraph,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        op_idx: usize,
        depth: &mut usize,
    ) {
        let op = &graph.operations[op_idx];
        let start = *depth - op.inputs.len();
        let inputs = &self.poses.stack()[start..*depth];
        let out = &mut inst.current_pose;
        if let Some(first) = inputs.first() {
            out.copy_from(first);
        } else {
            out.hip = glam::Vec3::ZERO;
            out.rotations.fill(glam::Quat::IDENTITY);
            out.values.reset(&graph.schema);
        }
        op.implementation.evaluate_values(ctx, inputs, out);
        *depth = start;
    }

    /// Operations shared verbatim by the live solve and cold endpoint recovery.
    pub(super) fn run_pose_task(
        &mut self,
        task: Task,
        out: &mut CompactPose,
        depth: &mut usize,
        ctx: &mut PoseContext<'_>,
    ) {
        let bones = ctx.bank.bone_names.len();
        let demand = ctx.demand;
        match task {
            Task::Legs(bend, lengths) => {
                FootIkTrait::adjust_legs(ctx.bank, lengths, bend, out, demand)
            }
            Task::Overlay(wave) => UpperBodyOverlayTrait::apply_wave(ctx.bank, wave, out, demand),
            Task::DoubleJump(time) => crate::GraphPlayer::double_jump(time, ctx.bank, out, demand),
            Task::Hit(weight) => crate::GraphPlayer::apply_hit(weight, ctx.bank, out, demand),
            Task::Reference => {
                out.values.reset(&ctx.graph.schema);
                out.hip = glam::Vec3::ZERO;
                demand.for_each_mut(&mut out.rotations, |_, q| *q = glam::Quat::IDENTITY);
            }
            Task::Traversal(sample) => {
                out.values.reset(&ctx.graph.schema);
                ctx.bank.graph.sample_action(sample, out, demand);
            }
            Task::Sequence(mover::Sample { a, b, t, mirrored }) => {
                out.values.reset(&ctx.graph.schema);
                sample_pose(ctx.bank, a, b, t, mirrored, out, demand);
            }
            Task::Push => {
                let slot = self.poses.stack_slot(*depth, bones);
                // Dense writes replace all channels. Sparse writes must keep
                // the actor buffer, never expose another job's omitted joints.
                if demand.channels().is_some() {
                    slot.copy_from_demanded(out, demand);
                } else {
                    std::mem::swap(slot, out);
                }
                *depth += 1;
            }
            Task::Blend(w, mask, additive, rotation_space) => {
                *depth -= 1;
                combine(
                    &mut BlendCtx {
                        graph: ctx.graph,
                        bank: ctx.bank,
                        demand,
                        blended: ctx.blended,
                        mesh_a: &mut self.mesh_a,
                        mesh_b: &mut self.mesh_b,
                    },
                    &self.poses.stack()[*depth],
                    out,
                    BlendSpec {
                        map: WeightMap::Uniform(w),
                        mask,
                        additive,
                        rotation_space,
                    },
                );
            }
            Task::Cache(slot) => self
                .poses
                .cache_slot(slot, *depth, bones)
                .copy_from_demanded(out, demand),
            Task::Restore(slot) => out.copy_from_demanded(self.poses.cached(slot), demand),
            _ => unreachable!("only replayable pose tasks are admitted"),
        }
    }
}

struct EvalFrame<'a, 'b> {
    graph: &'a EvaluationGraph,
    stack: &'a TraitStack,
    ctx: &'a UafEvalContext<'b>,
    depth: usize,
    bones: usize,
}
