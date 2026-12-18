use super::*;

impl EvaluationGraph {
    /// Sum incoming contributions in parent-first order. No recursion through
    /// shared nodes, including diamonds with differently weighted parents.
    fn contributions(
        &self,
        signals: Signals,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        old: u64,
    ) -> ([f32; MAX_NODES], u64) {
        let mut weights = [0f32; MAX_NODES];
        weights[self.root] = 1.;
        let mut active = 0;
        for &id in &self.order {
            let weight = weights[id];
            if weight <= 0. {
                if old & (1 << id) != 0
                    && let Op::Branch(slot) = self.nodes[id].op
                {
                    inst.program.routes[slot]
                        .path
                        .truncate(0, &mut inst.program.changes);
                }
                continue;
            }
            active |= 1u64 << id;
            let indices = self.nodes[id].decorators.clone();
            let info = TraitUpdate {
                ctx,
                history: &inst.history,
                weight,
                newly_relevant: old & (1 << id) == 0,
                lower: TraitView::default(),
                inputs: &inst.program.inputs,
                motion: inst.graph.state,
            };
            if !indices.is_empty() {
                if info.newly_relevant {
                    inst.program
                        .memory
                        .update(indices.clone(), &info, registry::Stage::Enter);
                }
                inst.program
                    .memory
                    .update(indices.clone(), &info, registry::Stage::Pre);
            }
            let mut add = |i: usize, w: f32| {
                weights[i] = (weights[i] + w.max(f32::MIN_POSITIVE)).min(1.);
            };
            match self.nodes[id].op {
                Op::MotionMatch | Op::Previous | Op::Reference | Op::Sequence(_) => {}
                Op::Branch(slot) => {
                    let route = &mut inst.program.routes[slot];
                    match &self.branches[slot].driver {
                        Driver::Traits => route.queue(&inst.program.memory, indices, &info),
                        Driver::Machine(machine) => {
                            machine.update(route, &info, &mut inst.program.changes)
                        }
                    }
                    for (input, w) in self.branches[slot].active(route) {
                        add(input, w * weight);
                    }
                }
                Op::Traversal(_) if signals.traversal.is_some() => {}
                Op::Modify(i, _) | Op::Traversal(i) | Op::Decorate(i) => add(i, weight),
                Op::Blend { base, start, end } => {
                    let (input, layers) = signals.visible_layers(base, &self.layers[start..end]);
                    let mut remaining = weight;
                    for l in layers.iter().rev() {
                        let w = signals.weight(l.weight);
                        if w > 0. {
                            add(l.input, remaining * w);
                        }
                        if l.mask == Mask::FullBody {
                            remaining *= 1. - w;
                        }
                    }
                    add(input, remaining);
                }
            }
        }
        (weights, active)
    }

    fn post_update(&self, ctx: &UafEvalContext, inst: &mut UafInstance, weights: &[f32]) {
        if self.bindings.is_empty() {
            return;
        }
        for &id in self.order.iter().rev() {
            let indices = self.nodes[id].decorators.clone();
            if weights[id] > 0. && !indices.is_empty() {
                let info = TraitUpdate {
                    ctx,
                    history: &inst.history,
                    weight: weights[id],
                    newly_relevant: inst.last_update.newly_relevant & (1 << id) != 0,
                    lower: TraitView::default(),
                    inputs: &inst.program.inputs,
                    motion: inst.graph.state,
                };
                inst.program
                    .memory
                    .update(indices, &info, registry::Stage::Post);
            }
        }
    }

    pub(crate) fn update(
        &self,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> bool {
        let rebind = inst.program.graph_id != self.id;
        inst.program.clocks.events.clear();
        inst.program.inputs.bind(self);
        inst.program.changes.clear();
        if rebind {
            for route in &mut inst.program.routes {
                route.path.truncate(0, &mut inst.program.changes);
            }
            inst.program.memory.exit(inst.last_update.active);
            inst.program.memory.bind(&self.bindings, self.state_size);
            inst.program.clocks.reset();
            inst.program.routes = self.branches.iter().map(Branch::instantiate).collect();
            inst.program.graph_id = self.id;
            inst.history.clear();
            let count = ctx.bank.bone_names.len();
            if inst.current_pose.rotations.len() != count {
                inst.current_pose = CompactPose::identity(count);
                inst.prev_pose = inst.current_pose.clone();
                inst.graph = Default::default();
                inst.hermite_rot_x0.resize(count, glam::Vec3::ZERO);
                inst.hermite_rot_v0.resize(count, glam::Vec3::ZERO);
                inst.hermite_elapsed_s = 1.;
            }
            if inst.current_sample >= ctx.bank.poses.len() {
                inst.current_sample = 0;
                inst.clip_time_s = 0.;
            }
        }
        let transition = inst
            .graph
            .advance(ctx.bank, &ctx.physics, ctx.dt, &inst.current_pose);
        let traversal = inst.graph.traversal_sample(ctx.bank, &ctx.physics);
        if transition {
            let locomotion = ctx
                .bank
                .poses
                .get(inst.current_sample)
                .filter(|_| self.matching != 0)
                .map(|pose| {
                    let mut hip = pose.hip;
                    if inst.mirrored {
                        hip.x = -hip.x;
                    }
                    hip
                });
            inst.graph.fit_transition(ctx.bank, traversal, locomotion);
        }
        let mut signals = Signals {
            transition: inst.graph.transition_weight(ctx.bank),
            hit: inst.graph.hit_weight,
            overlay: inst.upper_body_overlay,
            grounded: ctx.physics.grounded,
            traversal,
            inertializing: false,
        };
        let old = if rebind { 0 } else { inst.last_update.active };
        let (weights, active) = self.contributions(signals, ctx, inst, old);
        let deactivated = old & !active;
        if deactivated != 0 {
            inst.program.memory.exit(deactivated);
        }
        inst.last_update = UpdateStats {
            revision: inst.last_update.revision.wrapping_add(1),
            active,
            newly_relevant: active & !old,
            deactivated,
            locomotion_background: self.matching != 0 && (active & self.matching) == 0,
            notifies: 0,
        };
        let playing = active & self.matching != 0;
        let (from, fraction) = (inst.current_sample, inst.sample_fraction);
        let mut root = if self.matching != 0 {
            stack
                .matching
                .advance(ctx, inst, &stack.inertialization, playing)
        } else {
            RootMotionDelta::default()
        };
        // Fixed-step Mover has already warped and resolved traversal motion.
        if ctx.physics.traversal.is_some()
            || ctx.physics.traversal_root.translation != glam::Vec3::ZERO
            || ctx.physics.traversal_root.yaw_delta != 0.
        {
            root = ctx.physics.traversal_root;
        } else if playing {
            root = stack.warping.warp_root_motion(ctx, inst, root);
        }
        inst.last_root_motion = root;
        signals.inertializing =
            self.has_inertialization && stack.inertialization.advance(ctx.dt, inst);
        inst.program.signals = signals;
        inst.program
            .clocks
            .update(self, &weights, ctx.dt.max(0.) as f64 * ctx.bank.fps as f64);
        let mut planted = ctx
            .bank
            .poses
            .get(inst.current_sample)
            .map_or([false; 2], |p| p.planted);
        if inst.mirrored {
            planted.swap(0, 1);
        }
        if let Some((i, names)) = &self.footsteps
            && active & old & (1 << *i) != 0
            && signals.grounded
            && !ctx.bank.poses.is_empty()
        {
            let advance = inst.playback_frames(ctx);
            let crossed = (fraction + advance).floor() as usize;
            if crossed > 0 {
                let clip = ctx.bank.clip_range_of(from);
                let to_end = clip.end - from;
                let count = crossed.saturating_add(1);
                let wrap = if ctx.bank.is_looped(from) {
                    count.saturating_sub(to_end)
                } else {
                    0
                };
                let samples = ctx.bank.poses[from..clip.end]
                    .iter()
                    .take(count)
                    .chain(ctx.bank.poses[clip].iter().cycle().take(wrap));
                inst.program.clocks.footsteps(
                    &self.nodes[*i].name,
                    names,
                    samples,
                    inst.mirrored,
                    fraction,
                    advance,
                );
            }
        }
        inst.program.clocks.finish();
        if signals.grounded
            && playing
            && self.feet & active != 0
            && matches!(
                inst.graph.state,
                crate::AnimState::Idle | crate::AnimState::Walk | crate::AnimState::Run
            )
        {
            FootIkTrait::update_locks(ctx, inst, planted);
        } else {
            inst.foot_lock_world = [None; 2];
            inst.foot_lock_blend = [0.; 2];
        }
        inst.last_update.notifies = inst.program.clocks.events.len();
        self.post_update(ctx, inst, &weights);
        inst.program.inputs.events.fill(false);
        transition || rebind || old != active || !inst.program.changes.is_empty()
    }
}
