//! Stack-machine task execution, injection sites, dynamic blend layers, and masked pose blending.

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
        let task_count = self.tasks.len();
        for ti in 0..task_count {
            let task = self.tasks[ti];
            match task {
                Task::Operation(i) => {
                    let op = &graph.operations[i];
                    let start = depth - op.inputs.len();
                    let inputs = &self.stack[start..depth];
                    let out = &mut inst.current_pose;
                    if let Some(first) = inputs.first() {
                        out.copy_from(first);
                    } else {
                        out.hip = glam::Vec3::ZERO;
                        out.rotations.fill(glam::Quat::IDENTITY);
                        out.values.reset(&graph.schema);
                    }
                    op.implementation.evaluate_values(ctx, inputs, out);
                    depth = start;
                }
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
                Task::Modify(modifier) => match modifier {
                    Modifier::Inertialize => stack.inertialization.apply(inst),
                    Modifier::FootIk => FootIkTrait::apply(ctx, inst),
                    Modifier::UpperBody => UpperBodyOverlayTrait::apply(ctx, inst),
                    Modifier::DoubleJump => {
                        inst.graph.double_jump(ctx.bank, &mut inst.current_pose)
                    }
                    Modifier::Hit => inst.graph.apply_hit(ctx.bank, &mut inst.current_pose),
                },
                Task::Decorator(i) => {
                    inst.program.memory.evaluate(i, ctx, &mut inst.current_pose);
                }
                Task::Push => {
                    let slot = pose_slot(&mut self.stack, depth, bones);
                    std::mem::swap(slot, &mut inst.current_pose);
                    depth += 1;
                }
                Task::Blend(w, mask, additive, rotation_space) => {
                    depth -= 1;
                    let a = &self.stack[depth];
                    let b = &mut inst.current_pose;
                    let mut blend_ctx = BlendCtx {
                        graph,
                        bank: ctx.bank,
                        mesh_a: &mut self.mesh_a,
                        mesh_b: &mut self.mesh_b,
                    };
                    combine(
                        &mut blend_ctx,
                        a,
                        b,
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
                    inst.history.record_curves(
                        node.curve_channels
                            .iter()
                            .filter_map(|(name, ch)| Some((name.clone(), ch.get(pose)?))),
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
                    let a = (clip_frame.floor() as usize).min(len.saturating_sub(1));
                    let b = if *looping {
                        (a + 1) % (*len).max(1)
                    } else {
                        (a + 1).min(len.saturating_sub(1))
                    };
                    pose.values.reset(&frame.graph.schema);
                    sample_pose(
                        frame.ctx.bank,
                        *start + a,
                        *start + b,
                        clip_frame.fract() as f32,
                        inst.mirrored,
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

struct EvalFrame<'a, 'b> {
    graph: &'a EvaluationGraph,
    stack: &'a TraitStack,
    ctx: &'a UafEvalContext<'b>,
    depth: usize,
    bones: usize,
}

#[inline]
fn merge_sub_stats(stats: &mut EvaluationStats, sub: &EvaluationStats, depth: usize) {
    stats.task_count += sub.task_count + 1;
    stats.samples += sub.samples;
    stats.cache_hits += sub.cache_hits;
    stats.blend_depth = stats.blend_depth.max(depth + 1 + sub.blend_depth);
}

#[inline]
fn apply_dead_blend(
    capture: &transition::Capture,
    elapsed: f32,
    duration: f32,
    pose: &mut CompactPose,
) {
    if duration > 1e-4 {
        let norm_t = (elapsed / duration).clamp(0.0, 1.0);
        let profile =
            blend::Profile::uniform_with_curve(BlendMethod::DeadBlend, BlendCurve::Smooth);
        capture.apply(&profile, norm_t, pose);
    }
}

struct BlendCtx<'a> {
    graph: &'a EvaluationGraph,
    bank: &'a crate::MotionBank,
    mesh_a: &'a mut Vec<glam::Quat>,
    mesh_b: &'a mut Vec<glam::Quat>,
}

struct BlendSpec<'a> {
    map: WeightMap<'a>,
    mask: Mask,
    additive: bool,
    rotation_space: crate::BlendRotationSpace,
}

impl<'a> BlendSpec<'a> {
    fn full_local(map: WeightMap<'a>) -> Self {
        Self {
            map,
            mask: Mask::FullBody,
            additive: false,
            rotation_space: crate::BlendRotationSpace::Local,
        }
    }
}

fn composite(
    ctx: &mut BlendCtx<'_>,
    entry: &mut dynamic::Playing,
    spec: &dynamic::Action,
    source: &CompactPose,
    target: &mut CompactPose,
    base: Option<&CompactPose>,
) {
    let profile = &spec.profile;
    let map = if profile.uniform() {
        WeightMap::Uniform(entry.weight)
    } else {
        WeightMap::Profile(profile, entry.ramp)
    };
    if entry.replacement.is_none() {
        combine(
            ctx,
            source,
            target,
            BlendSpec {
                map,
                mask: spec.mask,
                additive: spec.additive,
                rotation_space: spec.rotation_space,
            },
        );
        return;
    }
    let base = base.expect("replacement preserves the stack base");
    combine(
        ctx,
        base,
        target,
        BlendSpec {
            map: WeightMap::Uniform(1.),
            mask: spec.mask,
            additive: spec.additive,
            rotation_space: spec.rotation_space,
        },
    );
    match &mut entry.capture {
        Some(capture) if capture.ready() => {
            capture.apply(profile, entry.ramp.enter, target);
            if entry.ramp.leave > 0. {
                let leave = blend::Ramp {
                    enter: profile.longest,
                    ..entry.ramp
                };
                combine(
                    ctx,
                    base,
                    target,
                    BlendSpec::full_local(WeightMap::Profile(profile, leave)),
                );
            }
        }
        Some(capture) if !entry.suspended => {
            capture.record(profile, entry.ramp.enter, source, target);
        }
        _ => {
            combine(ctx, source, target, BlendSpec::full_local(map));
        }
    }
}

enum WeightMap<'a> {
    Uniform(f32),
    Profile(&'a blend::Profile, blend::Ramp),
}

fn combine(ctx: &mut BlendCtx<'_>, a: &CompactPose, b: &mut CompactPose, spec: BlendSpec<'_>) {
    let (hip, weights) = match spec.mask {
        Mask::FullBody => (1., None),
        Mask::UpperBody => (0., Some(&ctx.bank.upper_body_mask.weights)),
        Mask::Named(i) => (ctx.graph.masks[i].hip, Some(&ctx.graph.masks[i].weights)),
    };
    let alpha = |bone: Option<usize>| {
        let factor = match spec.map {
            WeightMap::Uniform(w) => w,
            WeightMap::Profile(profile, time) => profile.channel(time, bone),
        };
        factor * bone.zip(weights).map_or(1., |(i, m)| m[i])
    };
    let w = match spec.map {
        WeightMap::Uniform(w) => w,
        WeightMap::Profile(profile, time) => profile.hip(time),
    };
    b.values.interpolate(&a.values, alpha, spec.additive);
    b.hip = if spec.additive {
        a.hip + b.hip * (w * hip)
    } else {
        a.hip.lerp(b.hip, w * hip)
    };
    if spec.rotation_space == crate::BlendRotationSpace::MeshSpace
        && !spec.additive
        && let Some(parents) = ctx.bank.bone_parents.as_deref()
        && parents.len() == a.rotations.len()
        && parents.len() == b.rotations.len()
    {
        let n = a.rotations.len();
        ctx.mesh_a.resize(n, glam::Quat::IDENTITY);
        ctx.mesh_b.resize(n, glam::Quat::IDENTITY);
        crate::BoneSpace::local_to_mesh_rotation(&a.rotations, parents, ctx.mesh_a);
        crate::BoneSpace::local_to_mesh_rotation(&b.rotations, parents, ctx.mesh_b);
        for (i, (from, to)) in ctx.mesh_a.iter().zip(ctx.mesh_b.iter_mut()).enumerate() {
            let alpha = alpha(Some(i));
            *to = if alpha <= 0. {
                *from
            } else {
                from.slerp(*to, alpha)
            };
        }
        crate::BoneSpace::mesh_rotation_to_local(ctx.mesh_b, parents, &mut b.rotations);
        return;
    }
    for (i, (from, to)) in a.rotations.iter().zip(&mut b.rotations).enumerate() {
        let alpha = alpha(Some(i));
        *to = if alpha <= 0. {
            *from
        } else if spec.additive {
            (glam::Quat::IDENTITY.slerp(*to, alpha) * *from).normalize()
        } else {
            from.slerp(*to, alpha)
        };
    }
}
