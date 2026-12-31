//! Fixed-step Mover integration, moving-support carry, pluggable mode transitions,
//! layered-move proposal mixing, and step-report recording.

use super::state::{add_opt_root_motion, add_root_motion, rotate_yaw, slerp_yaw_toward, yaw_of};
use super::{
    GraphStep, MotionSources, MoverComponent, MoverInputCmd, MoverSyncState, ProposedMove,
    RootMotionDelta, StepReport, TrajectoryPrediction,
};
use crate::TraversalPath;
use crate::layered::LayerFlags;
use crate::modes::{ModeId, MoveContext};
use crate::modifiers::RelativeBaseAnchor;
use crate::transitions::{MAX_SUBSTEP_REFUNDS, TransitionEvalResult};
use engine_physics::PhysicsSceneQuery;
use glam::{DVec3, Quat, Vec3};

struct CachedPrediction {
    prediction: TrajectoryPrediction,
    mode: ModeId,
    grounded: bool,
    velocity: Vec3,
    orientation: Quat,
}

impl CachedPrediction {
    fn capture(prediction: TrajectoryPrediction, state: &MoverSyncState) -> Self {
        Self {
            prediction,
            mode: state.active_mode,
            grounded: state.grounded,
            velocity: state.velocity,
            orientation: state.orientation,
        }
    }

    fn is_valid_for(&self, state: &MoverSyncState) -> bool {
        !self.prediction.analysis.wall_deflected
            && state.active_mode == self.mode
            && state.grounded == self.grounded
            && (state.velocity - self.velocity).length_squared() < 0.04
            && state.orientation.dot(self.orientation).abs() > 0.999
    }
}

struct RefundLoopOutcome {
    total_proposed: RootMotionDelta,
    first_graph_motion: Option<(RootMotionDelta, bool)>,
    cached_prediction: Option<CachedPrediction>,
    refunded: bool,
}

impl MoverComponent {
    fn apply_support_carry(&mut self, query: Option<&dyn PhysicsSceneQuery>, dt: f32) {
        debug_assert!(dt >= 1e-4);
        let (Some(support), Some(q)) = (self.state.support, query) else {
            self.blackboard.relative_base = None;
            return;
        };
        let Some((carry, yaw_delta)) = q.support_delta(support, self.state.position) else {
            self.blackboard.relative_base = None;
            return;
        };
        let base_vel = carry.as_vec3() / dt;
        let base_yaw_rate = yaw_delta / dt;
        self.blackboard.relative_base = Some(RelativeBaseAnchor {
            support,
            base_velocity: base_vel,
            base_yaw_rate,
        });
        if carry.y > 1e-6 {
            let hh = self.current_half_height();
            let rad = self.capsule_radius;
            let head = self.state.position + DVec3::Y * f64::from(2.0 * (hh + rad));
            let up = q
                .raycast(head, Vec3::Y, carry.y as f32 + 0.02, Some(self.entity))
                .map_or(carry.y, |h| (f64::from(h.toi) - 0.02).clamp(0.0, carry.y));
            self.state.position.y += up;
        }
        let horiz_or_down = Vec3::new(carry.x as f32, carry.y.min(0.0) as f32, carry.z as f32);
        if horiz_or_down.length_squared() > 1e-10 {
            let (carried, _, _) = self.sweep_and_slide(horiz_or_down, query, false, false, dt);
            self.state.position += carried.as_dvec3();
        }
        if yaw_delta.abs() > 1e-6 {
            self.state.orientation = rotate_yaw(self.state.orientation, yaw_delta);
        }
    }

    /// Consume any cached moving-platform base anchor, adding its horizontal velocity to the
    /// character and returning its non-negative upward lift velocity (`BasedMovementUtils`).
    fn inherit_moving_base_horizontal(&mut self) -> f32 {
        if !self.inherit_moving_base_velocity {
            return 0.0;
        }
        let Some(base) = self.blackboard.relative_base.take() else {
            return 0.0;
        };
        self.state.velocity.x += base.base_velocity.x;
        self.state.velocity.z += base.base_velocity.z;
        base.base_velocity.y.max(0.0)
    }

    fn apply_instant_effects(&mut self) {
        for effect in self.instant_effects.drain(..) {
            effect.apply(&mut self.state, &mut self.blackboard);
        }
    }

    fn evaluate_pluggable_transitions(
        &mut self,
        input: &MoverInputCmd,
        dt: f32,
    ) -> TransitionEvalResult {
        let active = self.state.active_mode;
        let local = self.mode_transitions.get(&active).into_iter().flatten();
        for tr in self.global_transitions.iter().chain(local) {
            let res = tr.evaluate(input, &self.state, &self.blackboard, dt);
            if let Some(next) = res.next_mode
                && next != active
            {
                tr.on_trigger(&mut self.state, &mut self.blackboard);
                self.enter_mode(next);
                return res;
            }
        }
        TransitionEvalResult::NONE
    }

    pub(super) fn integrate(
        &mut self,
        cmd: &mut MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        sources: &mut MotionSources<'_>,
        dt: f32,
        want_prediction: bool,
    ) -> Option<TrajectoryPrediction> {
        let motion = sources.traversal;
        let dt = dt.clamp(1e-4, 0.05);
        self.apply_instant_effects();
        self.tick_modifiers(dt);
        let initial_grounded = self.state.grounded;
        if initial_grounded && self.state.traversal.is_none() {
            self.apply_support_carry(query, dt);
        } else if !initial_grounded {
            self.blackboard.relative_base = None;
        }
        let plan = self.plan_control(cmd, query, dt);
        if plan.launch.is_some() {
            cmd.jump_pressed = true;
        }
        self.update_traversal(cmd, query, motion, &plan);
        if self.state.traversal.is_some() {
            cmd.warped_root_motion = motion.and_then(|m| self.traversal_step(m, dt));
            if cmd.warped_root_motion.is_none() {
                self.cancel_traversal();
            }
        }
        let input = &*cmd;
        self.try_consume_jump(input, initial_grounded, plan.launch);

        let traversal = self.state.traversal;
        let traversing = traversal.is_some();
        let traversal_phase = traversal.map_or(0., |path| {
            ((self.state.mode_time + dt) / path.duration_s).min(1.)
        });
        let step_start = (self.state.position, self.state.orientation);

        let outcome = self.run_refund_loop(input, query, sources, dt, traversing);

        if traversing {
            self.events.traversal_root.translation +=
                (self.state.position - step_start.0).as_vec3();
            self.events.traversal_root.yaw_delta += outcome.total_proposed.yaw_delta;
        }

        self.trajectory_history.push(
            self.state.position,
            self.state.orientation,
            self.state.velocity,
            dt,
        );

        self.record_step_report(
            step_start,
            (traversal, traversal_phase),
            outcome.first_graph_motion,
            input.warped_root_motion,
            outcome.total_proposed,
        );
        want_prediction.then(|| {
            if !outcome.refunded
                && !traversing
                && let Some(cached) = outcome.cached_prediction
                && cached.is_valid_for(&self.state)
            {
                cached.prediction
            } else {
                self.predict_with_query(input, query)
            }
        })
    }

    /// UE6-modeled `RemainingMs` substep refund loop (up to `MAX_SUBSTEP_REFUNDS = 3` intra-tick
    /// mode handoffs per 16.67 ms fixed tick, strictly conserving total simulated time `dt`).
    fn run_refund_loop(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        sources: &mut MotionSources<'_>,
        dt: f32,
        traversing: bool,
    ) -> RefundLoopOutcome {
        let mut remaining_dt = dt;
        let mut refunds = 0u8;
        let mut total_proposed = RootMotionDelta::default();
        let mut first_graph_motion: Option<(RootMotionDelta, bool)> = None;
        let mut cached_prediction: Option<CachedPrediction> = None;
        let mut was_grounded = self.state.grounded;

        loop {
            if !traversing {
                let pre_tr = self.evaluate_pluggable_transitions(input, remaining_dt);
                if pre_tr.next_mode.is_some() {
                    was_grounded = self.state.grounded;
                }
            }

            let pre_state = self.state;
            let (proposed, graph_motion, graph_pred) = self.propose_move(
                input,
                sources,
                remaining_dt,
                traversing,
                refunds == 0,
                query,
            );
            if refunds == 0 {
                first_graph_motion = graph_motion;
                cached_prediction =
                    graph_pred.map(|pred| CachedPrediction::capture(pred, &pre_state));
            }
            add_root_motion(&mut total_proposed, proposed.delta(remaining_dt));

            let (total_delta, relevant_delta, landing_toi) = self.sweep_and_slide(
                proposed.linear_velocity * remaining_dt,
                query,
                traversing,
                was_grounded,
                remaining_dt,
            );
            self.state.position += total_delta.as_dvec3();
            let consumed_dt = match landing_toi {
                Some(t) if !was_grounded && !traversing && refunds < MAX_SUBSTEP_REFUNDS => {
                    (remaining_dt * t).max(1e-4)
                }
                _ => remaining_dt,
            };
            self.state.velocity = relevant_delta / consumed_dt;
            self.resolve_ground_support(
                query,
                proposed.linear_velocity.y,
                consumed_dt,
                was_grounded,
            );

            // Departing moving-platform walk-off momentum inheritance (`BasedMovementUtils`).
            if was_grounded && !self.state.grounded && !traversing {
                let upward_lift = self.inherit_moving_base_horizontal();
                if upward_lift > 0.0 {
                    self.state.velocity.y += upward_lift;
                }
            }

            let drive_facing = traversing || graph_motion.is_some_and(|(_, facing)| facing);
            self.update_orientation(input, proposed.delta_yaw, drive_facing, consumed_dt);

            let refunded_dt = (remaining_dt - consumed_dt).max(0.0);
            let transitioned = self.evaluate_mode_transition(input, consumed_dt);
            let wants_refund = if transitioned.next_mode.is_some() {
                transitioned.refund_time
            } else {
                landing_toi.is_some() && self.state.grounded
            };

            if !traversing && refunds < MAX_SUBSTEP_REFUNDS && refunded_dt > 1e-4 && wants_refund {
                refunds += 1;
                remaining_dt = refunded_dt;
                was_grounded = self.state.grounded;
                continue;
            }
            break;
        }

        RefundLoopOutcome {
            total_proposed,
            first_graph_motion,
            cached_prediction,
            refunded: refunds > 0,
        }
    }

    fn try_consume_jump(
        &mut self,
        input: &MoverInputCmd,
        was_grounded: bool,
        launch: Option<super::Launch>,
    ) {
        if !input.jump_pressed
            || !matches!(self.state.active_mode, ModeId::WALKING | ModeId::FALLING)
        {
            return;
        }
        let used = if was_grounded {
            0
        } else {
            self.state.jumps.max(1)
        };
        let (ordinal, speed) = if let Some(launch) = launch {
            if !launch.velocity.is_finite() || launch.ordinal == 0 {
                return;
            }
            self.state.velocity = launch.velocity;
            (launch.ordinal, launch.velocity.y)
        } else if used < self.max_jumps {
            (used + 1, self.jump_speed)
        } else {
            return;
        };
        let upward_lift = if was_grounded {
            self.inherit_moving_base_horizontal()
        } else {
            0.0
        };
        self.state.jumps = ordinal;
        self.state.velocity.y = speed + upward_lift;
        self.state.grounded = false;
        self.state.support = None;
        self.enter_mode(ModeId::FALLING);
        self.events.jump = ordinal;
    }

    fn propose_move(
        &mut self,
        input: &MoverInputCmd,
        sources: &mut MotionSources<'_>,
        dt: f32,
        traversing: bool,
        allow_graph_drive: bool,
        query: Option<&dyn PhysicsSceneQuery>,
    ) -> (
        ProposedMove,
        Option<(RootMotionDelta, bool)>,
        Option<TrajectoryPrediction>,
    ) {
        self.state.dashing = false;
        let move_ctx = MoveContext {
            dt,
            gravity: self.falling.gravity,
            speed_scale: self.blackboard.speed_scale,
        };
        let mut proposed = self
            .active_mode_ref()
            .generate_move(input, &self.state, move_ctx);

        let mut controlled = false;
        if !traversing
            && let Some(policy) = &self.policy
            && let Some(velocity) =
                policy.velocity(&self.state, input, move_ctx, proposed.linear_velocity)
            && velocity.linear.is_finite()
        {
            proposed.linear_velocity = velocity.linear;
            self.state.dashing = velocity.dashing;
            controlled = true;
        }
        // A layer finishing on this slice still owns its motion until the next slice.
        let layered = controlled || !self.layered_moves.is_empty();
        if !traversing {
            for active in &self.modifiers {
                active.modifier.modify_move(&self.state, &mut proposed);
            }
            self.layered_moves.retain_mut(|layer| {
                self.state.dashing |= layer.flags().contains(LayerFlags::DASH);
                let mix = layer.mix_mode();
                let (movement, finished) = layer.generate_move(&self.state, dt);
                proposed.mix(mix, movement);
                !finished
            });
        }

        if !traversing
            && allow_graph_drive
            && let Some(rm) = input.warped_root_motion
        {
            if rm.translation.length_squared() > 1e-8 {
                proposed.linear_velocity = rm.translation / dt;
            }
            proposed.delta_yaw += rm.yaw_delta;
        }

        let mut graph_motion = if allow_graph_drive {
            self.graph_step(sources.actions, &mut proposed, dt)
        } else {
            None
        };
        let mut graph_pred = None;
        if allow_graph_drive && let Some(graph) = &mut sources.graph {
            let can_drive = !traversing
                && !layered
                && graph_motion.is_none()
                && input.warped_root_motion.is_none();
            let pred = self.predict_with_query(input, query);
            graph_pred = Some(pred);
            let output = graph.propose(GraphStep {
                entity: self.entity,
                step_id: self.frame.last_step,
                dt,
                state: &self.state,
                command: input,
                trajectory: pred,
                proposed: proposed.delta(dt),
                previous_accepted: self.frame.player.accepted,
                can_drive,
            });
            if can_drive && let Some(motion) = output {
                graph_motion = proposed.apply_graph(motion, dt);
            }
        }
        (proposed, graph_motion, graph_pred)
    }

    fn update_orientation(
        &mut self,
        input: &MoverInputCmd,
        delta_yaw: f32,
        drive_facing: bool,
        dt: f32,
    ) {
        if drive_facing || delta_yaw.abs() > 1e-5 {
            self.state.orientation = rotate_yaw(self.state.orientation, delta_yaw);
            return;
        }
        let look_h = input.look_dir.with_y(0.);
        let dir = if look_h.length_squared() > 0.01 {
            look_h
        } else {
            self.state.velocity.with_y(0.)
        };
        if dir.length_squared() > 0.04 {
            self.state.orientation = slerp_yaw_toward(self.state.orientation, dir, dt);
        }
    }

    fn record_step_report(
        &mut self,
        (step_start, initial_orientation): (DVec3, Quat),
        (traversal, traversal_phase): (Option<TraversalPath>, f32),
        graph_motion: Option<(RootMotionDelta, bool)>,
        warped_root_motion: Option<RootMotionDelta>,
        proposed: RootMotionDelta,
    ) {
        let accepted = RootMotionDelta {
            translation: (self.state.position - step_start).as_vec3(),
            yaw_delta: yaw_of(self.state.orientation * initial_orientation.inverse()),
        };
        if graph_motion.is_some() {
            add_opt_root_motion(&mut self.events.motion_root, accepted);
        }
        self.frame.player.accepted = accepted;
        self.frame.reports.push(StepReport {
            step_id: self.frame.last_step,
            sample: self.frame.player.current,
            traversal,
            traversal_phase,
            animation: graph_motion.map(|(delta, _)| delta).or(warped_root_motion),
            proposed,
            accepted,
            support: self.state.support,
        });
    }

    fn evaluate_mode_transition(&mut self, input: &MoverInputCmd, dt: f32) -> TransitionEvalResult {
        self.state.mode_time += dt;
        let pluggable = self.evaluate_pluggable_transitions(input, dt);
        if pluggable.next_mode.is_some() {
            return pluggable;
        }
        let next_mode = self
            .active_mode_ref()
            .evaluate_transition(input, &self.state);
        if let Some(m) = next_mode
            && m != self.state.active_mode
        {
            self.enter_mode(m);
            return TransitionEvalResult::to(m, true);
        }
        TransitionEvalResult::NONE
    }
}
