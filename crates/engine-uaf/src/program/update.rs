use super::*;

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
        let stats = &mut inst.last_update;
        let count = self.nodes.len();
        if rebind {
            stats.active.clear(count);
        }
        stats.newly_relevant.clear(count);
        stats.deactivated.clear(count);
        let walk = &mut inst.program.walk;
        walk.reset(count, self.root);
        if !self.operations.is_empty() {
            inst.program.clocks.controls.clear();
            inst.program
                .clocks
                .controls
                .resize(self.sequences.len(), Default::default());
        }
        for &id in &self.order {
            let weight = walk.weights[id];
            let old = stats.active.contains(id);
            stats.active.set(id, weight > 0.);
            if weight <= 0. {
                if old {
                    stats.deactivated.set(id, true);
                    if let Op::Branch(slot) = self.nodes[id].op {
                        inst.program.routes[slot]
                            .path
                            .truncate(0, &mut inst.program.changes);
                    }
                }
                continue;
            }
            if !old {
                stats.newly_relevant.set(id, true);
            }
            walk.begin(id);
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
                        walk.push(input);
                    }
                }
                Op::Branch(slot) => {
                    let mut effects = std::mem::take(&mut inst.program.effects_scratch);
                    effects.clear();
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
                    let route = &mut inst.program.routes[slot];
                    let branch = &self.branches[slot];
                    match &branch.driver {
                        Driver::Slot(slot_drv) => slot_drv.update(route, &info),
                        Driver::Chooser(chooser) => {
                            let seed = (inst.entity.index as u64)
                                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                                ^ stats.revision
                                ^ (slot as u64);
                            chooser.update(route, &branch.inputs, &eval, seed, &mut effects);
                        }
                        Driver::Proxy(proxy) => proxy.update(route, &branch.inputs, &eval),
                        Driver::Traits => route.queue(&inst.program.memory, indices, &info),
                        Driver::Machine(machine) => {
                            machine.update(route, &eval, &mut inst.program.changes, &mut effects)
                        }
                    }
                    walk.mix(branch, route);
                    for (param, val) in effects.param_writes.drain(..) {
                        if let Some(slot_val) = inst.program.inputs.values.get_mut(param) {
                            *slot_val = val;
                        }
                    }
                    for ev in effects.event_pulses.drain(..) {
                        if let Some(flag) = inst.program.inputs.events.get_mut(ev) {
                            *flag = true;
                        }
                    }
                    for (node_name, notify_name) in effects.notifies.drain(..) {
                        inst.program.clocks.emit(
                            &node_name,
                            &notify_name,
                            NotifyKind::Instant,
                            0.0,
                        );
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
                    inst.program.effects_scratch = effects;
                }
                Op::PoseHistory(i, hist_idx) => {
                    let desired = &self.history_nodes[hist_idx].config;
                    if inst.history.config() != desired {
                        inst.history.configure(desired.clone());
                    }
                    walk.push(i);
                }
                Op::InteractionAlign(i, _)
                | Op::OffsetRootBone(i, _)
                | Op::Steering(i, _)
                | Op::StrafeWarping(i, _)
                | Op::InjectionSite(i, _) => walk.push(i),
                Op::Mover(_) if signals.motion.is_some() => {}
                Op::Traversal(_) if signals.traversal.is_some() => {}
                Op::Modify(i, _) | Op::Mover(i) | Op::Traversal(i) | Op::Decorate(i) => {
                    walk.push(i)
                }
                Op::Blend {
                    base, start, end, ..
                } => walk.layers(
                    base,
                    &self.layers[start..end],
                    &signals,
                    &inst.program.inputs,
                ),
            }
            walk.finish(id, matches!(self.nodes[id].op, Op::Operation(_)));
        }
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

    /// Lightweight clock-only advancement for steady-state throttled distant actors.
    /// Preserves exact playback time and sequence clocks while skipping full graph traversal,
    /// StateTree/Chooser evaluation, and Pose Search KD-tree queries when no inputs changed.
    pub(crate) fn try_advance_throttled_steady_state(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> bool {
        if inst.program.graph_id != self.id
            || !inst.initialized
            || !self.bindings.is_empty()
            || !self.operations.is_empty()
            || self.footsteps.is_some()
            || (self.has_inertialization && inst.hermite_elapsed_s < inst.hermite_duration_s)
            || inst.databases_changed
            || inst.pending_event_tag.is_some()
            || inst.interaction_align.as_ref().is_some_and(|t| t.active)
            || !self.offset_root_nodes.is_empty()
            || !self.steering_nodes.is_empty()
            || !self.strafe_nodes.is_empty()
            || inst
                .program
                .layers
                .as_ref()
                .is_some_and(|l| {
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
            }
        }
        inst.program.clocks.events.clear();
        inst.program.clocks.update(
            self,
            &inst.program.walk.weights,
            dt as f64 * ctx.bank.fps as f64,
        );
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
        inst.program.changes.clear();
        if rebind {
            for route in &mut inst.program.routes {
                route.path.truncate(0, &mut inst.program.changes);
            }
            inst.program.memory.exit(&inst.last_update.active);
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
                inst.initialized = false;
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
                .filter(|_| !self.matching.is_empty())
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
        let changed = signals.playback != inst.program.signals.playback
            || !stats.newly_relevant.is_empty()
            || !stats.deactivated.is_empty();
        let (from, fraction) = (inst.current_sample, inst.sample_fraction);
        let mut root = if !self.matching.is_empty() {
            stack
                .matching
                .advance(ctx, inst, &stack.inertialization, playing)
        } else {
            inst.decision = crate::MotionDecision {
                revision: inst.last_update.revision,
                ..Default::default()
            };
            RootMotionDelta::default()
        };
        // Fixed-step Mover has already warped and resolved traversal motion.
        if ctx.physics.traversal.is_some()
            || ctx.physics.traversal_root.translation != glam::Vec3::ZERO
            || ctx.physics.traversal_root.yaw_delta != 0.
        {
            root = ctx.physics.traversal_root;
            if let Some(extra) = ctx.physics.motion_root {
                root.translation += extra.translation;
                root.yaw_delta += extra.yaw_delta;
            }
        } else if ctx.physics.motion_root.is_some() || signals.motion.is_some() {
            root = ctx.physics.motion_root.unwrap_or_default();
        } else if playing {
            root = stack.warping.warp_root_motion(ctx, inst, root);
        }
        // Apply active UE6 `UAFWarping` `SteeringTrait` look-ahead angular steering.
        if !self.steering_nodes.is_empty() {
            for (nid, node) in self.nodes.iter().enumerate() {
                if let Op::Steering(_, steer_idx) = node.op
                    && inst.last_update.active.contains(nid)
                {
                    root = crate::SteeringTrait::steer_root_motion(
                        &self.steering_nodes[steer_idx],
                        ctx,
                        root,
                    );
                }
            }
        }
        // Apply active UE6 `FUAFPoseSearchInteractionAlignNode` root-motion alignment.
        if !self.align_nodes.is_empty()
            && let Some(target) = inst.interaction_align.as_mut()
            && target.active
        {
            for (nid, node) in self.nodes.iter().enumerate() {
                if let Op::InteractionAlign(_, align_idx) = node.op
                    && inst.last_update.active.contains(nid)
                {
                    let cfg = &self.align_nodes[align_idx];
                    let dt = ctx.dt.max(0.0);
                    if dt > 0.0 {
                        let rem = target.time_remaining_s.max(dt);
                        let progress = if cfg.blend_duration_s > 0.0 {
                            1.0 - (rem / cfg.blend_duration_s).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        let alpha =
                            (dt / rem).clamp(0.0, 1.0) * (0.25 + 0.75 * cfg.curve.sample(progress));
                        if cfg.warp_translation {
                            let delta = (target.target_pos - ctx.world_pos).as_vec3();
                            let step = (delta * alpha.clamp(0.0, 1.0))
                                .clamp_length_max(cfg.max_translation_speed * dt);
                            root.translation += step;
                        }
                        if cfg.warp_rotation {
                            let dyaw = crate::shortest_yaw_delta(ctx.world_rot, target.target_rot);
                            let max_dyaw = cfg.max_rotation_speed_rad * dt;
                            root.yaw_delta +=
                                (dyaw * alpha.clamp(0.0, 1.0)).clamp(-max_dyaw, max_dyaw);
                        }
                        target.time_remaining_s = (target.time_remaining_s - dt).max(0.0);
                        if target.time_remaining_s <= 1e-5 {
                            target.active = false;
                            if inst.history.config().root_bone_recovery_time_s > 1e-6 {
                                let mesh_inv = ctx.mesh_to_world.inverse();
                                let residual_pos = if cfg.warp_translation {
                                    let world_residual = (target.target_pos - ctx.world_pos)
                                        .as_vec3()
                                        - root.translation;
                                    mesh_inv * world_residual
                                } else {
                                    glam::Vec3::ZERO
                                };
                                let residual_rot = if cfg.warp_rotation {
                                    let dyaw =
                                        crate::shortest_yaw_delta(ctx.world_rot, target.target_rot)
                                            - root.yaw_delta;
                                    (mesh_inv
                                        * glam::Quat::from_rotation_y(dyaw)
                                        * ctx.mesh_to_world)
                                        .normalize()
                                } else {
                                    glam::Quat::IDENTITY
                                };
                                inst.history.inject_root_offset(
                                    residual_pos.clamp_length_max(0.5),
                                    residual_rot,
                                );
                            }
                        }
                    }
                    break;
                }
            }
        }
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
        let mut planted = ctx
            .bank
            .poses
            .get(inst.current_sample)
            .map_or([false; 2], |p| p.planted);
        if inst.mirrored {
            planted.swap(0, 1);
        }
        if let Some((i, names)) = &self.footsteps
            && inst.last_update.active.contains(*i)
            && !inst.last_update.newly_relevant.contains(*i)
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
        if signals.grounded
            && playing
            && self
                .feet
                .is_some_and(|id| inst.last_update.active.contains(id))
            && matches!(
                inst.graph.state,
                crate::AnimState::IDLE | crate::AnimState::WALK | crate::AnimState::RUN
            )
        {
            FootIkTrait::update_locks(ctx, inst, planted);
        } else {
            inst.foot_lock_world = [None; 2];
            inst.foot_lock_blend = [0.; 2];
        }
        inst.last_update.notifies = inst.program.clocks.events.len();
        inst.program.inputs.events.fill(false);
        transition || rebind || changed || endpoint || blending || !inst.program.changes.is_empty()
    }
}
