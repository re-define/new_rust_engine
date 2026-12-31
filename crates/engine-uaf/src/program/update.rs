//! Single-pass graph `Update`: relevance walk, branch routing, clock/layer/injection advance.

mod root_motion;

use super::*;

struct BranchStep {
    slot: usize,
    indices: Range<usize>,
    weight: f32,
    newly_relevant: bool,
}

impl EvaluationGraph {
    /// Sum incoming contributions in parent-first order. No recursion through
    /// shared nodes, including diamonds with differently weighted parents.
    fn resolve_walk(
        &self,
        signals: Signals,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        rebind: bool,
    ) {
        let count = self.nodes.len();
        if rebind {
            inst.last_update.active.clear(count);
        }
        inst.last_update.newly_relevant.clear(count);
        inst.last_update.deactivated.clear(count);
        inst.program.walk.reset(count, self.root);
        if !self.operations.is_empty() {
            inst.program.clocks.controls.clear();
            inst.program
                .clocks
                .controls
                .resize(self.sequences.len(), Default::default());
        }
        for &id in &self.order {
            let weight = inst.program.walk.weights[id];
            let old = inst.last_update.active.contains(id);
            inst.last_update.active.set(id, weight > 0.);
            if weight <= 0. {
                if old {
                    inst.last_update.deactivated.set(id, true);
                    if let Op::Branch(slot) = self.nodes[id].op {
                        inst.program.routes[slot]
                            .path
                            .truncate(0, &mut inst.program.changes);
                    }
                }
                continue;
            }
            if !old {
                inst.last_update.newly_relevant.set(id, true);
            }
            inst.program.walk.begin(id);
            let indices = self.nodes[id].decorators.clone();
            let info = TraitUpdate {
                ctx,
                history: &inst.history,
                weight,
                newly_relevant: !old,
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
            match self.nodes[id].op {
                Op::MotionMatch | Op::Previous | Op::Reference | Op::Sequence(_) => {}
                Op::Operation(i) => {
                    let op = &self.operations[i];
                    op.sync(self, &info, &mut inst.program.clocks);
                    for &input in &op.inputs {
                        inst.program.walk.push(input);
                    }
                }
                Op::Branch(slot) => self.update_branch_node(
                    ctx,
                    inst,
                    BranchStep {
                        slot,
                        indices,
                        weight,
                        newly_relevant: !old,
                    },
                ),
                Op::PoseHistory(i, hist_idx) => {
                    let desired = &self.history_nodes[hist_idx].config;
                    if inst.history.config() != desired {
                        inst.history.configure(desired.clone());
                    }
                    inst.program.walk.push(i);
                }
                Op::InteractionAlign(i, _)
                | Op::OffsetRootBone(i, _)
                | Op::Steering(i, _)
                | Op::StrafeWarping(i, _)
                | Op::InjectionSite(i, _) => inst.program.walk.push(i),
                Op::Mover(_) if signals.motion.is_some() => {}
                Op::Traversal(_) if signals.traversal.is_some() => {}
                Op::Modify(i, _) | Op::Mover(i) | Op::Traversal(i) | Op::Decorate(i) => {
                    inst.program.walk.push(i)
                }
                Op::Blend {
                    base, start, end, ..
                } => inst.program.walk.layers(
                    base,
                    &self.layers[start..end],
                    &signals,
                    &inst.program.inputs,
                ),
            }
            inst.program
                .walk
                .finish(id, matches!(self.nodes[id].op, Op::Operation(_)));
        }
    }

    fn update_branch_node(&self, ctx: &UafEvalContext, inst: &mut UafInstance, step: BranchStep) {
        let mut effects = std::mem::take(&mut inst.program.effects_scratch);
        effects.clear();
        {
            let info = TraitUpdate {
                ctx,
                history: &inst.history,
                weight: step.weight,
                newly_relevant: step.newly_relevant,
                lower: TraitView::default(),
                inputs: &inst.program.inputs,
                motion: inst.graph.state,
            };
            let interaction_target_dist = inst
                .interaction_align
                .filter(|t| t.active)
                .map(|t| ctx.world_pos.distance(t.target_pos) as f32);
            let eval = machine::ConditionEval {
                info: &info,
                elapsed_s: 0.0,
                time_ignoring_reentry_s: 0.0,
                graph: self,
                clocks: &inst.program.clocks,
                active_sequence: None,
                interaction_target_dist,
                gameplay_tags: &inst.gameplay_tags,
            };
            let route = &mut inst.program.routes[step.slot];
            let branch = &self.branches[step.slot];
            match &branch.driver {
                Driver::Slot(slot_drv) => slot_drv.update(route, &info),
                Driver::Chooser(chooser) => {
                    let seed = (inst.entity.index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
                        ^ inst.last_update.revision
                        ^ (step.slot as u64);
                    chooser.update(route, &branch.inputs, &eval, seed, &mut effects);
                }
                Driver::Proxy(proxy) => proxy.update(route, &branch.inputs, &eval),
                Driver::Traits => route.queue(&inst.program.memory, step.indices, &info),
                Driver::Machine(machine) => {
                    machine.update(route, &eval, &mut inst.program.changes, &mut effects)
                }
            }
            inst.program.walk.mix(branch, route);
        }
        self.apply_branch_effects(inst, &mut effects);
        inst.program.effects_scratch = effects;
    }

    fn post_update(&self, ctx: &UafEvalContext, inst: &mut UafInstance) {
        let weights = &inst.program.walk.weights;
        if self.bindings.is_empty() && self.operations.is_empty() {
            return;
        }
        for &id in self.order.iter().rev() {
            let indices = self.nodes[id].decorators.clone();
            if weights[id] > 0.
                && (!indices.is_empty() || matches!(self.nodes[id].op, Op::Operation(_)))
            {
                let info = TraitUpdate {
                    ctx,
                    history: &inst.history,
                    weight: weights[id],
                    newly_relevant: inst.last_update.newly_relevant.contains(id),
                    lower: TraitView::default(),
                    inputs: &inst.program.inputs,
                    motion: inst.graph.state,
                };
                if let Op::Operation(i) = self.nodes[id].op {
                    self.operations[i].notify(
                        &self.nodes[id].name,
                        &info,
                        &mut inst.program.clocks,
                    );
                }
                inst.program
                    .memory
                    .update(indices, &info, registry::Stage::Post);
            }
        }
    }

    /// Clock-only advancement is valid only when no graph-level deadlines
    /// or pending inputs can change relevance between two display solves.
    pub(crate) fn try_advance_throttled_steady_state(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> bool {
        if inst.program.graph_id != self.id
            || !inst.initialized
            || !self.bindings.is_empty()
            || !self.operations.is_empty()
            // Branches may react to time, tags or pulses while the actor is
            // standing still. Timelines own endpoint refreshes and notifies.
            || !self.branches.is_empty()
            || !self.sequences.is_empty()
            || inst.program.inputs.parameters_changed
            || inst.upper_body_overlay != inst.program.signals.overlay
            || self.footsteps.is_some()
            || (self.has_inertialization && inst.hermite_elapsed_s < inst.hermite_duration_s)
            || inst.databases_changed
            || inst.pending_event_tag.is_some()
            || inst.interaction_align.as_ref().is_some_and(|t| t.active)
            || !self.offset_root_nodes.is_empty()
            || !self.steering_nodes.is_empty()
            || !self.strafe_nodes.is_empty()
            || inst.program.layers.as_ref().is_some_and(|l| {
                !l.entries.is_empty() || l.overflow_blends.iter().any(Option::is_some)
            })
            || inst
                .program
                .injections
                .as_ref()
                .is_some_and(|inj| inj.slots.iter().any(Option::is_some))
            || !inst.program.changes.is_empty()
            || ctx.physics.impact_impulse > 0.0
            || ctx.physics.landed
            || ctx.physics.traversal.is_some()
            || ctx.physics.motion.is_some()
        {
            return false;
        }
        let dt = ctx.dt.max(0.0);
        if !self.matching.is_empty() {
            inst.refresh_database_selection(ctx);
            // Decide before advancing any clocks. A full Update consumes its
            // own delta and any pending one-shot interrupt exactly once.
            if inst.databases_changed
                || (ctx.bank.pose_search_dimensions().is_some()
                    && (inst.interrupt_mode.forces_search() || inst.search_cooldown_s <= dt))
            {
                return false;
            }
        }
        inst.graph.time += dt;
        if !self.matching.is_empty() && !ctx.bank.poses.is_empty() {
            let clip = ctx.bank.clip_range_of(inst.current_sample);
            if !clip.is_empty() {
                let frames = inst.playback_frames(ctx);
                let advance = inst.sample_fraction + frames;
                let next = inst.current_sample.saturating_add(advance.floor() as usize);
                let end = !ctx.bank.is_looped(inst.current_sample) && next >= clip.end - 1;
                if end {
                    inst.current_sample = clip.end - 1;
                    inst.sample_fraction = 0.0;
                } else {
                    inst.current_sample = clip.start + (next - clip.start) % clip.len();
                    inst.sample_fraction = advance.fract();
                }
                inst.clip_time_s =
                    (inst.current_sample - clip.start) as f32 / ctx.bank.fps.max(1.0);
                inst.time_since_last_jump_s += dt;
                inst.search_cooldown_s -= dt;
            }
        }
        inst.program.clocks.events.clear();
        inst.last_update.notifies = 0;
        true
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
        let parameters_changed = std::mem::take(&mut inst.program.inputs.parameters_changed);
        inst.program.changes.clear();
        if rebind {
            self.rebind_instance(ctx, inst);
        }
        let next = inst.graph.next_state(ctx.bank, &ctx.physics, ctx.dt);
        if (next != inst.graph.state && inst.graph.initialized())
            || !inst.pose_query_ready(ctx.bank)
        {
            inst.ensure_full_pose(ctx.bank);
        }
        let transition =
            inst.graph
                .advance_to(next, ctx.bank, &ctx.physics, ctx.dt, &inst.current_pose);
        let traversal = inst.graph.traversal_sample(ctx.bank, &ctx.physics);
        if transition {
            let locomotion = ctx
                .bank
                .poses
                .get(inst.current_sample)
                .filter(|_| !self.matching.is_empty())
                .map(|pose| crate::MirrorBoneTable::mirror_hip(pose.hip, inst.mirrored));
            inst.graph.fit_transition(ctx.bank, traversal, locomotion);
        }
        let mut signals = Signals {
            transition: inst.graph.transition_weight(ctx.bank),
            hit: inst.graph.hit_weight,
            overlay: inst.upper_body_overlay,
            grounded: ctx.physics.grounded,
            traversal,
            motion: ctx
                .physics
                .motion
                .and_then(|sample| self.motion_pose(sample)),
            playback: ctx.physics.motion.map(|s| s.playback),
            inertializing: false,
        };
        self.resolve_walk(signals, ctx, inst, rebind);
        let stats = &mut inst.last_update;
        if !stats.deactivated.is_empty() {
            inst.program.memory.exit(&stats.deactivated);
        }
        stats.revision = stats.revision.wrapping_add(1);
        let playing = self.matching.iter().any(|&id| stats.active.contains(id));
        stats.locomotion_background = !self.matching.is_empty() && !playing;
        // A weight can change while both children remain relevant. Refresh
        // the pose even when the active-node set is identical.
        let changed = parameters_changed
            || signals.overlay != inst.program.signals.overlay
            || signals.playback != inst.program.signals.playback
            || !stats.newly_relevant.is_empty()
            || !stats.deactivated.is_empty();
        let (from, fraction) = (inst.current_sample, inst.sample_fraction);
        let mut root = self.resolve_root_motion(stack, ctx, inst, signals, playing);
        // A cut can change the displayed sample while the same MotionMatch
        // node stays relevant. A failed search or unchanged sample can wait.
        let database_cut = inst.decision.reason == crate::SelectionReason::DatabaseChange;
        self.apply_interaction_align(ctx, inst, &mut root);
        inst.last_root_motion = root;
        signals.inertializing =
            self.has_inertialization && stack.inertialization.advance(ctx.dt, inst);
        inst.program.signals = signals;
        inst.program.clocks.update(
            self,
            &inst.program.walk.weights,
            ctx.dt.max(0.) as f64 * ctx.bank.fps as f64,
        );
        let mut endpoint = false;
        for (flag, state) in inst
            .program
            .inputs
            .finished
            .iter_mut()
            .zip(&inst.program.clocks.states)
        {
            *flag = state.finished;
            endpoint |= state.just_finished;
        }
        if signals.grounded {
            self.emit_footsteps(ctx, inst, from, fraction);
        }
        let blending = self.update_extensions(stack, ctx, inst);
        self.update_foot_locks(ctx, inst, signals.grounded, playing);
        inst.last_update.notifies = inst.program.clocks.events.len();
        inst.program.inputs.events.fill(false);
        transition
            || rebind
            || changed
            || database_cut
            || endpoint
            || blending
            || !inst.program.changes.is_empty()
    }

    fn update_extensions(
        &self,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> bool {
        let mut blending = if let Some(layers) = &mut inst.program.layers {
            layers.update(
                self,
                stack,
                ctx,
                &inst.last_update.active,
                &mut inst.program.clocks,
                &mut inst.history,
            )
        } else {
            false
        };
        if let Some(injections) = &mut inst.program.injections {
            blending |= injections.update(
                self,
                stack,
                ctx,
                &inst.last_update.active,
                &mut inst.program.clocks,
            );
        }
        self.post_update(ctx, inst);
        inst.program.clocks.finish();
        blending
    }

    fn apply_branch_effects(&self, inst: &mut UafInstance, effects: &mut machine::GraphEffects) {
        for (param, val) in effects.param_writes.drain(..) {
            if let Some(slot_val) = inst.program.inputs.values.get_mut(param) {
                inst.program.inputs.parameters_changed |= *slot_val != val;
                *slot_val = val;
            }
        }
        for ev in effects.event_pulses.drain(..) {
            if let Some(flag) = inst.program.inputs.events.get_mut(ev) {
                *flag = true;
            }
        }
        for (node_name, notify_name) in effects.notifies.drain(..) {
            inst.program
                .clocks
                .emit(&node_name, &notify_name, NotifyKind::Instant, 0.0);
        }
        if !effects.sequence_rates.is_empty() {
            if inst.program.clocks.controls.len() < self.sequences.len() {
                inst.program
                    .clocks
                    .controls
                    .resize(self.sequences.len(), Default::default());
            }
            for (seq_id, rate) in effects.sequence_rates.drain(..) {
                if let Some(ctrl) = inst.program.clocks.controls.get_mut(seq_id) {
                    ctrl.rate = Some(rate);
                }
            }
        }
        if let Some(m) = effects.mirrored.take() {
            inst.mirrored = m;
        }
    }

    fn rebind_instance(&self, ctx: &UafEvalContext, inst: &mut UafInstance) {
        for route in &mut inst.program.routes {
            route.path.truncate(0, &mut inst.program.changes);
        }
        inst.program.memory.exit(&inst.last_update.active);
        inst.program.memory.bind(&self.bindings, self.state_size);
        inst.program.clocks.reset();
        inst.program.routes = self.branches.iter().map(Branch::instantiate).collect();
        let replacing = inst.program.graph_id != 0;
        inst.program.graph_id = self.id;
        inst.program.pose_published = false;
        inst.program.deferred = None;
        inst.history.clear();
        let count = ctx.bank.bone_names.len();
        // An equal channel count does not guarantee matching indices. Never
        // carry the old graph's previous pose or frozen transitions across.
        if replacing || inst.current_pose.rotations.len() != count {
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
            inst.initialized = false;
        }
    }
}
