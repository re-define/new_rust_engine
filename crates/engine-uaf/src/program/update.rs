use super::*;

impl EvaluationGraph {
    /// Sum incoming contributions in parent-first order. No recursion through
    /// shared nodes, including diamonds with differently weighted parents.
    fn contributions(&self, signals: Signals) -> ([f32; MAX_NODES], u64) {
        let mut weights = [0f32; MAX_NODES];
        weights[self.root] = 1.;
        let mut active = 0;
        for &id in &self.order {
            let weight = weights[id];
            if weight <= 0. {
                continue;
            }
            active |= 1u64 << id;
            let mut add = |i: usize, w: f32| {
                weights[i] = (weights[i] + w.max(f32::MIN_POSITIVE)).min(1.);
            };
            match self.nodes[id].op {
                Op::MotionMatch | Op::Previous | Op::Reference | Op::Sequence(_) => {}
                Op::Traversal(_) if signals.traversal.is_some() => {}
                Op::Inertialize(i)
                | Op::FootIk(i)
                | Op::UpperBody(i)
                | Op::Traversal(i)
                | Op::DoubleJump(i)
                | Op::Hit(i)
                | Op::Decorate(i) => add(i, weight),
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

    fn lifecycle(&self, ctx: &UafEvalContext, inst: &mut UafInstance, weights: &[f32], post: bool) {
        if self.bindings.is_empty() {
            return;
        }
        let mut visit = |id: usize| {
            if weights[id] == 0. {
                return;
            }
            let info = TraitUpdate {
                ctx,
                history: &inst.history,
                weight: weights[id],
                newly_relevant: inst.last_update.newly_relevant & (1 << id) != 0,
            };
            let mut invoke = |slot: usize| {
                let b = &self.bindings[slot];
                let data = &mut inst.program.memory.values[b.state.clone()];
                if post {
                    b.implementation.post_update(&info, data);
                } else {
                    if info.newly_relevant {
                        data.fill(0.);
                        b.implementation.on_enter(&info, data);
                    }
                    b.implementation.pre_update(&info, data);
                }
            };
            let indices = self.nodes[id].decorators.clone();
            if post {
                indices.for_each(&mut invoke);
            } else {
                indices.rev().for_each(&mut invoke);
            }
        };
        if post {
            self.order.iter().rev().copied().for_each(&mut visit);
        } else {
            self.order.iter().copied().for_each(&mut visit);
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
        if rebind {
            inst.program.memory.exit(inst.last_update.active);
            inst.program.memory.bind(&self.bindings, self.state_size);
            inst.program.clocks.reset();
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
        let (weights, active) = self.contributions(signals);
        let old = if rebind { 0 } else { inst.last_update.active };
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
        self.lifecycle(ctx, inst, &weights, false);
        let mut root = RootMotionDelta::default();
        let playing = active & self.matching != 0;
        let (from, fraction) = (inst.current_sample, inst.sample_fraction);
        if playing {
            stack.matching.advance(ctx, inst, &mut root);
        } else if self.matching != 0 {
            // No search, warping, or cut on a hidden locomotion branch.
            stack.matching.background(ctx, inst);
        }
        // Fixed-step Mover has already warped and resolved traversal motion.
        if ctx.physics.traversal.is_some()
            || ctx.physics.traversal_root.translation != glam::Vec3::ZERO
            || ctx.physics.traversal_root.yaw_delta != 0.
        {
            root = ctx.physics.traversal_root;
        } else if playing {
            stack.warping.evaluate(ctx, inst, &mut root);
        }
        inst.last_root_motion = root;
        signals.inertializing = self.inertial != 0 && stack.inertialization.advance(ctx.dt, inst);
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
            let advance = ctx.dt.max(0.) * ctx.bank.fps * inst.playback_speed.clamp(0.45, 1.85);
            let crossed = (fraction + advance).floor() as usize;
            if crossed > 0 {
                let end = ctx.bank.clip_range_of(from).end;
                let last = from.saturating_add(crossed).min(end - 1);
                inst.program.clocks.footsteps(
                    &self.nodes[*i].name,
                    names,
                    &ctx.bank.poses[from..=last],
                    inst.mirrored,
                    fraction,
                    advance,
                );
            }
        }
        inst.program.clocks.finish();
        if signals.grounded && self.feet & active != 0 {
            FootIkTrait::update_locks(ctx, inst, planted);
        } else {
            inst.foot_lock_world = [None; 2];
            inst.foot_lock_blend = [0.; 2];
        }
        inst.last_update.notifies = inst.program.clocks.events.len();
        self.lifecycle(ctx, inst, &weights, true);
        transition || rebind || old != active
    }
}
