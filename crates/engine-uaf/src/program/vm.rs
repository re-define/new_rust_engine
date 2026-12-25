//! Lower the currently relevant graph into a worker-local task list, then apply it.
use super::*;

#[derive(Clone, Copy, Debug)]
enum Task {
    MotionMatch,
    Previous,
    Reference,
    Sequence(mover::Sample),
    Tracks(usize),
    Operation(usize),
    Traversal(TraversalSample),
    Modify(Modifier),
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
    tasks: Vec<Task>,
    pending: Vec<Work>,
    nested: Option<Box<EvaluationVm>>,
    stack: Vec<CompactPose>,
    cache: Vec<CompactPose>,
    mesh_a: Vec<glam::Quat>,
    mesh_b: Vec<glam::Quat>,
    sources_scratch: Vec<walk::Edge>,
}
enum Work {
    Visit(usize),
    Run(Task),
}

impl EvaluationVm {
    fn lower(&mut self, graph: &EvaluationGraph, inst: &mut UafInstance) -> EvaluationStats {
        let mut stats = EvaluationStats {
            active: std::mem::take(&mut inst.last_evaluation.active),
            newly_relevant: std::mem::take(&mut inst.last_evaluation.newly_relevant),
            ..Default::default()
        };
        stats.active.clear(graph.nodes.len());
        let signals = inst.program.signals;
        let mut depth = 0;
        self.tasks.clear();
        self.pending.clear();
        self.pending.push(Work::Visit(graph.root));
        while let Some(work) = self.pending.pop() {
            let id = match work {
                Work::Run(task) => {
                    match task {
                        Task::Push => {
                            depth += 1;
                            stats.blend_depth = stats.blend_depth.max(depth);
                        }
                        Task::Blend(..) | Task::BranchRecord(_) => depth -= 1,
                        Task::Operation(i) => depth -= graph.operations[i].inputs.len(),
                        _ => {}
                    }
                    self.tasks.push(task);
                    continue;
                }
                Work::Visit(id) => id,
            };
            let node = &graph.nodes[id];
            if stats.active.contains(id) {
                self.tasks.push(Task::Restore(
                    node.cache.expect("shared node has a cache slot"),
                ));
                stats.cache_hits += 1;
                continue;
            }
            stats.active.set(id, true);
            if let Some(slot) = node.cache {
                self.pending.push(Work::Run(Task::Cache(slot)));
            }
            for i in node.decorators.clone().rev() {
                self.pending.push(Work::Run(Task::Decorator(i)));
            }
            let edges = inst.program.walk.children(id);
            match node.op {
                Op::Operation(i) => {
                    self.pending.push(Work::Run(Task::Operation(i)));
                    for input in edges.iter().rev() {
                        self.pending.push(Work::Run(Task::Push));
                        self.pending.push(Work::Visit(input.child));
                    }
                    continue;
                }
                Op::MotionMatch => self.tasks.push(Task::MotionMatch),
                Op::Previous => self.tasks.push(Task::Previous),
                Op::Reference => self.tasks.push(Task::Reference),
                Op::Sequence(clock) => {
                    let seq = &graph.sequences[clock];
                    let t = inst.program.clocks.states[clock].frame;
                    let a = (t.floor() as usize).min(seq.len - 1);
                    self.tasks.push(Task::Sequence(mover::Sample {
                        a: seq.start + a,
                        b: seq.start
                            + if seq.looping {
                                (a + 1) % seq.len
                            } else {
                                (a + 1).min(seq.len - 1)
                            },
                        t: t.fract() as f32,
                        mirrored: inst.mirrored,
                    }));
                    if !seq.tracks.is_empty() {
                        self.tasks.push(Task::Tracks(clock));
                    }
                }
                Op::Mover(_) => {
                    if let Some(sample) = signals.motion {
                        self.tasks.push(Task::Sequence(sample));
                    }
                }
                Op::Branch(slot) => {
                    let route = &inst.program.routes[slot];
                    if edges.is_empty() {
                        self.tasks.push(Task::Reference);
                    } else if route.has_ready_capture() {
                        self.pending.push(Work::Run(Task::BranchApplyCapture(slot)));
                    } else if route.is_capturing_source() {
                        let target_node = graph.branches[slot].inputs[route.blend.target];
                        if edges.iter().any(|e| e.child == target_node) {
                            let mut sum = 0.0f32;
                            self.sources_scratch.clear();
                            for (idx, (&child, &w)) in graph.branches[slot]
                                .inputs
                                .iter()
                                .zip(&route.weights)
                                .enumerate()
                            {
                                if idx != route.blend.target && w > 0. {
                                    sum += w;
                                    self.sources_scratch.push(walk::Edge {
                                        child,
                                        alpha: w / sum,
                                        mask: Mask::FullBody,
                                        additive: false,
                                        rotation_space: route.blend.rotation_space,
                                    });
                                }
                            }
                            if let Some((first_src, rest_src)) = self.sources_scratch.split_first() {
                                self.pending.push(Work::Run(Task::BranchRecord(slot)));
                                self.pending.push(Work::Visit(target_node));
                                self.pending.push(Work::Run(Task::Push));
                                for layer in rest_src.iter().rev() {
                                    self.pending.push(Work::Run(Task::Blend(
                                        layer.alpha,
                                        layer.mask,
                                        layer.additive,
                                        layer.rotation_space,
                                    )));
                                    self.pending.push(Work::Visit(layer.child));
                                    self.pending.push(Work::Run(Task::Push));
                                }
                                self.pending.push(Work::Visit(first_src.child));
                                continue;
                            }
                        }
                    }
                }
                Op::PoseHistory(_, hist_idx) => {
                    if !graph.history_nodes[hist_idx].curve_channels.is_empty() {
                        self.pending
                            .push(Work::Run(Task::CapturePoseHistory(hist_idx)));
                    }
                }
                Op::InteractionAlign(_, _) | Op::Steering(_, _) => {}
                Op::OffsetRootBone(_, idx) => {
                    self.pending.push(Work::Run(Task::OffsetRootBone(idx)));
                }
                Op::StrafeWarping(_, idx) => {
                    self.pending.push(Work::Run(Task::StrafeWarping(idx)));
                }
                Op::InjectionSite(_, idx) => {
                    if inst
                        .program
                        .injections
                        .as_ref()
                        .and_then(|s| s.slots.get(idx))
                        .and_then(Option::as_ref)
                        .is_some_and(|slot| slot.is_live())
                    {
                        self.pending.push(Work::Run(Task::InjectionSite(idx)));
                    }
                }
                Op::Traversal(_) => {
                    if let Some(sample) = signals.traversal {
                        self.tasks.push(Task::Traversal(sample));
                    }
                }
                Op::Modify(_, modifier) => {
                    let enabled = match modifier {
                        Modifier::Inertialize => signals.inertializing,
                        Modifier::FootIk => signals.grounded,
                        Modifier::UpperBody => signals.overlay,
                        Modifier::DoubleJump => inst.graph.state == AnimState::DOUBLE_JUMP,
                        Modifier::Hit => signals.hit > 0.,
                    };
                    if enabled {
                        self.pending.push(Work::Run(Task::Modify(modifier)));
                    }
                }
                Op::Blend {
                    dynamic: Some(slot),
                    ..
                } if inst.program.layers.as_ref().is_some_and(|s| {
                    s.entries
                        .iter()
                        .any(|p| p.id.stack == slot && p.needs_pose())
                        || s.overflow_blends
                            .get(slot)
                            .and_then(Option::as_ref)
                            .is_some()
                }) =>
                {
                    self.pending.push(Work::Run(Task::Layers(slot)));
                }
                Op::Blend { .. } | Op::Decorate(_) => {}
            }
            if let Some((first, layers)) = edges.split_first() {
                for layer in layers.iter().rev() {
                    self.pending.push(Work::Run(Task::Blend(
                        layer.alpha,
                        layer.mask,
                        layer.additive,
                        layer.rotation_space,
                    )));
                    self.pending.push(Work::Visit(layer.child));
                    self.pending.push(Work::Run(Task::Push));
                }
                self.pending.push(Work::Visit(first.child));
            }
        }
        debug_assert_eq!(depth, 0);
        stats
    }
}

fn pose_slot(poses: &mut Vec<CompactPose>, slot: usize, bones: usize) -> &mut CompactPose {
    if slot >= poses.len() {
        poses.resize_with(slot + 1, || CompactPose::identity(0));
    }
    let pose = &mut poses[slot];
    pose.rotations.resize(bones, glam::Quat::IDENTITY);
    pose
}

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
        for &task in &self.tasks {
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
                    let site_def = &graph.injection_sites[site_idx];
                    let Some(slot) = inst
                        .program
                        .injections
                        .as_mut()
                        .and_then(|s| s.slots.get_mut(site_idx))
                        .and_then(Option::as_mut)
                    else {
                        continue;
                    };
                    if let Some(src) = slot.source.as_mut() {
                        let target = pose_slot(&mut self.stack, depth, bones);
                        match src {
                            injection::InjectedSource::Subgraph {
                                graph: sub_graph,
                                instance,
                            } => {
                                let nested = self.nested.get_or_insert_with(Default::default);
                                nested.evaluate_graph(sub_graph, stack, ctx, instance);
                                let sub = &instance.last_evaluation;
                                stats.task_count += sub.task_count + 1;
                                stats.samples += sub.samples;
                                stats.cache_hits += sub.cache_hits;
                                stats.blend_depth = stats.blend_depth.max(depth + 1 + sub.blend_depth);
                                target.copy_from(&instance.current_pose);
                            }
                            injection::InjectedSource::Clip {
                                start,
                                len,
                                looping,
                                frame,
                                pose,
                                prev_pose,
                                prev_dt,
                                ..
                            } => {
                                std::mem::swap(pose, prev_pose);
                                *prev_dt = ctx.dt.max(1.0 / 120.0);
                                let a = (frame.floor() as usize).min(len.saturating_sub(1));
                                let b = if *looping {
                                    (a + 1) % (*len).max(1)
                                } else {
                                    (a + 1).min(len.saturating_sub(1))
                                };
                                pose.values.reset(&graph.schema);
                                sample_pose(
                                    ctx.bank,
                                    *start + a,
                                    *start + b,
                                    frame.fract() as f32,
                                    inst.mirrored,
                                    pose,
                                );
                                stats.samples += 1;
                                target.copy_from(pose);
                            }
                        }
                        if slot.weight > 1e-5 {
                            let mut blend_ctx = BlendCtx {
                                graph,
                                bank: ctx.bank,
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
                    if let Some(cap) = slot.dead_blend.as_ref()
                        && slot.dead_duration > 1e-4
                    {
                        let norm_t = (slot.dead_elapsed / slot.dead_duration).clamp(0.0, 1.0);
                        let profile =
                            blend::Profile::uniform_with_curve(BlendMethod::DeadBlend, BlendCurve::Smooth);
                        cap.apply(&profile, norm_t, &mut inst.current_pose);
                    }
                }
                Task::Layers(slot) => {
                    let Some(layers) = inst.program.layers.as_mut() else {
                        continue;
                    };
                    let nested = self.nested.get_or_insert_with(Default::default);
                    // A replacement changes the whole result, even when the
                    // incoming action only touches one bone. Construct its
                    // masked target against the original base, not its source.
                    if layers
                        .entries
                        .iter()
                        .any(|p| p.id.stack == slot && p.replacement.is_some())
                    {
                        pose_slot(&mut self.stack, depth + 1, bones).copy_from(&inst.current_pose);
                    }
                    for entry in &mut layers.entries {
                        if entry.id.stack != slot || !entry.needs_pose() {
                            continue;
                        }
                        let spec = &graph.stacks[slot].actions[entry.action];
                        nested.evaluate_graph(&spec.graph, stack, ctx, &mut entry.instance);
                        let sub = &entry.instance.last_evaluation;
                        stats.task_count += sub.task_count + 1;
                        stats.samples += sub.samples;
                        stats.cache_hits += sub.cache_hits;
                        stats.blend_depth = stats.blend_depth.max(depth + 1 + sub.blend_depth);
                        let target = pose_slot(&mut self.stack, depth, bones);
                        target.copy_from(&entry.instance.current_pose);
                        let (scratch, base) = self.stack.split_at_mut(depth + 1);
                        let target = &mut scratch[depth];
                        let mut blend_ctx = BlendCtx {
                            graph,
                            bank: ctx.bank,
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
                    // Apply smoothly decaying `DeadBlend` residual from any overflowed layer.
                    if let Some(Some(overflow)) = layers.overflow_blends.get(slot)
                        && overflow.duration > 1e-4
                    {
                        let norm_t = (overflow.elapsed / overflow.duration).clamp(0.0, 1.0);
                        let profile =
                            blend::Profile::uniform_with_curve(BlendMethod::DeadBlend, BlendCurve::Smooth);
                        overflow.capture.apply(&profile, norm_t, &mut inst.current_pose);
                    }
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
                // Source clocks have already gone away. Release the whole
                // captured contribution into today's base without resurrecting them.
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
