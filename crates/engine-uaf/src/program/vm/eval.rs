//! Stack-machine task execution, injection sites, and dynamic blend layers.

use super::compose::{
    BlendCtx, BlendSpec, WeightMap, apply_dead_blend, combine, composite, merge_sub_stats,
};
use super::{EvaluationVm, Task, pose_slot};
use crate::program::*;

impl EvaluationVm {
    pub(crate) fn evaluate(
        &mut self,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> RootMotionDelta {
        self.evaluate_graph(ctx.bank.graph.evaluation(), stack, ctx, inst)
    }

    fn evaluate_graph(
        &mut self,
        graph: &EvaluationGraph,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> RootMotionDelta {
        if inst.program.graph_id != graph.id || inst.program.evaluated == inst.last_update.revision
        {
            return inst.last_root_motion;
        }
        let mut stats = self.lower(graph, inst);
        debug_assert_eq!(stats.active, inst.last_update.active);
        stats
            .newly_relevant
            .clone_from(&inst.last_update.newly_relevant);
        stats.revision = inst.last_evaluation.revision.wrapping_add(1);
        stats.task_count = self.tasks.len();
        inst.begin_pose(ctx.dt);
        let bones = ctx.bank.bone_names.len();
        let mut depth = 0;
        for ti in 0..self.tasks.len() {
            match self.tasks[ti] {
                Task::Operation(i) => self.eval_operation(graph, ctx, inst, i, &mut depth),
                Task::MotionMatch => {
                    inst.current_pose.values.reset(&graph.schema);
                    inst.sample_current(ctx.bank);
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
                Task::Reference => {
                    inst.current_pose.values.reset(&graph.schema);
                    inst.current_pose.hip = glam::Vec3::ZERO;
                    inst.current_pose.rotations.fill(glam::Quat::IDENTITY);
                }
                Task::Traversal(sample) => {
                    inst.current_pose.values.reset(&graph.schema);
                    ctx.bank.graph.sample_action(sample, &mut inst.current_pose);
                    stats.samples += 1;
                }
                Task::Sequence(mover::Sample { a, b, t, mirrored }) => {
                    inst.current_pose.values.reset(&graph.schema);
                    sample_pose(ctx.bank, a, b, t, mirrored, &mut inst.current_pose);
                    stats.samples += 1;
                }
                Task::Modify(modifier) => apply_modifier(modifier, stack, ctx, inst),
                Task::Decorator(i) => {
                    inst.program.memory.evaluate(i, ctx, &mut inst.current_pose);
                }
                Task::Push => {
                    let slot = pose_slot(&mut self.stack, depth, bones);
                    std::mem::swap(slot, &mut inst.current_pose);
                    depth += 1;
                }
                Task::Blend(w, mask, additive, rotation_space) => {
                    self.eval_blend_task(
                        graph,
                        ctx.bank,
                        &mut depth,
                        &mut inst.current_pose,
                        BlendSpec {
                            map: WeightMap::Uniform(w),
                            mask,
                            additive,
                            rotation_space,
                        },
                    );
                }
                Task::BranchRecord(slot) => {
                    depth -= 1;
                    let source = &self.stack[depth];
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
                    let frame = EvalFrame {
                        graph,
                        stack,
                        ctx,
                        depth,
                        bones,
                    };
                    self.eval_injection_site(&frame, inst, site_idx, &mut stats);
                }
                Task::Layers(slot) => {
                    let frame = EvalFrame {
                        graph,
                        stack,
                        ctx,
                        depth,
                        bones,
                    };
                    self.eval_layers(&frame, inst, slot, &mut stats);
                }
                Task::Cache(slot) => {
                    pose_slot(&mut self.cache, slot, bones).copy_from(&inst.current_pose)
                }
                Task::Restore(slot) => inst.current_pose.copy_from(&self.cache[slot]),
            }
        }
        debug_assert_eq!(depth, 0);
        inst.last_evaluation = stats;
        inst.program.evaluated = inst.last_update.revision;
        inst.last_root_motion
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
        let inputs = &self.stack[start..*depth];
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

    fn eval_blend_task(
        &mut self,
        graph: &EvaluationGraph,
        bank: &crate::MotionBank,
        depth: &mut usize,
        out: &mut CompactPose,
        spec: BlendSpec<'_>,
    ) {
        *depth -= 1;
        let a = &self.stack[*depth];
        let mut blend_ctx = BlendCtx {
            graph,
            bank,
            mesh_a: &mut self.mesh_a,
            mesh_b: &mut self.mesh_b,
        };
        combine(&mut blend_ctx, a, out, spec);
    }

    fn eval_injection_site(
        &mut self,
        frame: &EvalFrame<'_, '_>,
        inst: &mut UafInstance,
        site_idx: usize,
        stats: &mut EvaluationStats,
    ) {
        let site_def = &frame.graph.injection_sites[site_idx];
        let Some(slot) = inst
            .program
            .injections
            .as_mut()
            .and_then(|s| s.slots.get_mut(site_idx))
            .and_then(Option::as_mut)
        else {
            return;
        };
        if let Some(src) = slot.source.as_mut() {
            let target = pose_slot(&mut self.stack, frame.depth, frame.bones);
            match src {
                injection::InjectedSource::Subgraph {
                    graph: sub_graph,
                    instance,
                } => {
                    let nested = self.nested.get_or_insert_with(Default::default);
                    nested.evaluate_graph(sub_graph, frame.stack, frame.ctx, instance);
                    merge_sub_stats(stats, &instance.last_evaluation, frame.depth);
                    target.copy_from(&instance.current_pose);
                }
                injection::InjectedSource::Clip {
                    start,
                    len,
                    looping,
                    frame: clip_frame,
                    pose,
                    prev_pose,
                    prev_dt,
                    ..
                } => {
                    std::mem::swap(pose, prev_pose);
                    *prev_dt = frame.ctx.dt.max(1.0 / 120.0);
                    let sample = mover::Sample::from_clip_frame(
                        *start,
                        *len,
                        *looping,
                        *clip_frame,
                        inst.mirrored,
                    );
                    pose.values.reset(&frame.graph.schema);
                    sample_pose(
                        frame.ctx.bank,
                        sample.a,
                        sample.b,
                        sample.t,
                        sample.mirrored,
                        pose,
                    );
                    stats.samples += 1;
                    target.copy_from(pose);
                }
            }
            if slot.weight > 1e-5 {
                let mut blend_ctx = BlendCtx {
                    graph: frame.graph,
                    bank: frame.ctx.bank,
                    mesh_a: &mut self.mesh_a,
                    mesh_b: &mut self.mesh_b,
                };
                combine(
                    &mut blend_ctx,
                    &inst.current_pose,
                    target,
                    BlendSpec {
                        map: WeightMap::Uniform(slot.weight),
                        mask: site_def.mask,
                        additive: site_def.additive,
                        rotation_space: crate::BlendRotationSpace::Local,
                    },
                );
                std::mem::swap(&mut inst.current_pose, target);
            }
        }
        if let Some(cap) = slot.dead_blend.as_ref() {
            apply_dead_blend(
                cap,
                slot.dead_elapsed,
                slot.dead_duration,
                &mut inst.current_pose,
            );
        }
    }

    fn eval_layers(
        &mut self,
        frame: &EvalFrame<'_, '_>,
        inst: &mut UafInstance,
        slot: usize,
        stats: &mut EvaluationStats,
    ) {
        let Some(layers) = inst.program.layers.as_mut() else {
            return;
        };
        let nested = self.nested.get_or_insert_with(Default::default);
        if layers
            .entries
            .iter()
            .any(|p| p.id.stack == slot && p.replacement.is_some())
        {
            pose_slot(&mut self.stack, frame.depth + 1, frame.bones).copy_from(&inst.current_pose);
        }
        for entry in &mut layers.entries {
            if entry.id.stack != slot || !entry.needs_pose() {
                continue;
            }
            let spec = &frame.graph.stacks[slot].actions[entry.action];
            nested.evaluate_graph(&spec.graph, frame.stack, frame.ctx, &mut entry.instance);
            merge_sub_stats(stats, &entry.instance.last_evaluation, frame.depth);
            let target = pose_slot(&mut self.stack, frame.depth, frame.bones);
            target.copy_from(&entry.instance.current_pose);
            let (scratch, base) = self.stack.split_at_mut(frame.depth + 1);
            let target = &mut scratch[frame.depth];
            let mut blend_ctx = BlendCtx {
                graph: frame.graph,
                bank: frame.ctx.bank,
                mesh_a: &mut self.mesh_a,
                mesh_b: &mut self.mesh_b,
            };
            composite(
                &mut blend_ctx,
                entry,
                spec,
                &inst.current_pose,
                target,
                base.first(),
            );
            std::mem::swap(&mut inst.current_pose, target);
        }
        if let Some(Some(overflow)) = layers.overflow_blends.get(slot) {
            apply_dead_blend(
                &overflow.capture,
                overflow.elapsed,
                overflow.duration,
                &mut inst.current_pose,
            );
        }
    }
}

fn apply_modifier(
    modifier: Modifier,
    stack: &TraitStack,
    ctx: &UafEvalContext,
    inst: &mut UafInstance,
) {
    match modifier {
        Modifier::Inertialize => stack.inertialization.apply(inst),
        Modifier::FootIk => FootIkTrait::apply(ctx, inst),
        Modifier::UpperBody => UpperBodyOverlayTrait::apply(ctx, inst),
        Modifier::DoubleJump => inst.graph.double_jump(ctx.bank, &mut inst.current_pose),
        Modifier::Hit => inst.graph.apply_hit(ctx.bank, &mut inst.current_pose),
    }
}

struct EvalFrame<'a, 'b> {
    graph: &'a EvaluationGraph,
    stack: &'a TraitStack,
    ctx: &'a UafEvalContext<'b>,
    depth: usize,
    bones: usize,
}
