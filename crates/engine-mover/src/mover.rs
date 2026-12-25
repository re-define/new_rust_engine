mod playback;
mod simulation;
use crate::TraversalPath;
use crate::layered::{LayerFlags, LayeredMove, MixMode};
use crate::modes::{
    FallingMode, ModeId, MoveContext, MovementMode, SlidingMode, TraversalMode, WalkingMode,
};
use engine_core::EntityId;
use engine_core::motion::{MotionCommand, MotionProgram};
pub use engine_core::motion::{RootMotionDelta, TrajectoryPoint, TrajectoryPrediction};
use engine_physics::PhysicsSceneQuery;
use glam::{DVec3, Quat, Vec3};
pub use playback::{MoverCheckpoint, StepReport};
use serde::{Deserialize, Serialize};
pub use simulation::{GraphMove, GraphStep, MotionSources, ResolvedStep, StepGraph};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default)]
pub struct MovementEvents {
    pub jump: u8,
    pub landed: bool,
    pub landing_speed: f32,
    pub vault_started: bool,
    pub mantle_started: bool,
    pub slide_started: bool,
    pub slide_ended: bool,
    /// Root displacement actually accepted by collision over this frame.
    pub traversal_root: RootMotionDelta,
    /// Accumulated collision-authoritative delta for program-driven substeps.
    pub motion_root: Option<RootMotionDelta>,
}

/// Authoritative Mover 2.0 state (pure data; safe to snapshot, network, or rollback).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct MoverSyncState {
    pub position: DVec3,
    pub orientation: Quat,
    pub velocity: Vec3,
    pub active_mode: ModeId,
    pub grounded: bool,
    pub ground_normal: Vec3,
    #[serde(default)]
    pub support: Option<EntityId>,
    pub mode_time: f32,
    #[serde(default)]
    pub jumps: u8,
    #[serde(default)]
    pub traversal: Option<TraversalPath>,
    #[serde(default)]
    pub dashing: bool,
}

impl Default for MoverSyncState {
    fn default() -> Self {
        Self {
            position: DVec3::ZERO,
            orientation: Quat::IDENTITY,
            velocity: Vec3::ZERO,
            active_mode: ModeId::WALKING,
            grounded: true,
            ground_normal: Vec3::Y,
            support: None,
            mode_time: 0.0,
            jumps: 0,
            traversal: None,
            dashing: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MoverInputCmd {
    pub move_intent: Vec3, // world-space XZ desired direction (magnitude 0..1)
    pub look_dir: Vec3,
    pub jump_pressed: bool,
    pub vault_pressed: bool,
    /// Continuously test approach geometry while walking towards an obstacle.
    pub auto_traverse: bool,
    pub slide_pressed: bool,
    pub sprint_down: bool,
    pub warped_root_motion: Option<RootMotionDelta>,
    pub animation: Option<MotionCommand>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ProposedMove {
    pub linear_velocity: Vec3,
    pub delta_yaw: f32,
}

#[derive(Clone, Default)]
struct MovementFrame {
    player: playback::Player,
    reports: Vec<StepReport>,
    last_step: u64,
    previous: Option<(DVec3, Quat)>,
    prediction: TrajectoryPrediction,
    last_buttons: u8,
    pending_buttons: u8,
    pending_root: Option<RootMotionDelta>,
}

/// Mover 2.0 controller instance bound to a movable entity.
#[derive(Clone)]
pub struct MoverComponent {
    pub entity: EntityId,
    pub state: MoverSyncState,
    pub events: MovementEvents,
    pub max_jumps: u8,
    pub jump_speed: f32,
    /// Maximum vertical curb/stair height (meters) a grounded walker automatically steps onto.
    pub max_step_height: f32,
    pub capsule_half_height: f32,
    pub capsule_radius: f32,
    pub layered_moves: Vec<Box<dyn LayeredMove>>,
    frame: MovementFrame,
    walking: WalkingMode,
    falling: FallingMode,
    pub(crate) sliding: SlidingMode,
    custom_modes: HashMap<ModeId, Arc<dyn MovementMode>>,
}

impl MoverComponent {
    pub fn new(entity: EntityId, start_pos: DVec3, start_rot: Quat) -> Self {
        Self {
            entity,
            events: MovementEvents::default(),
            max_jumps: 2,
            jump_speed: 5.6,
            max_step_height: 0.28,
            state: MoverSyncState {
                position: start_pos,
                orientation: start_rot,
                ..Default::default()
            },
            capsule_half_height: 0.55,
            capsule_radius: 0.30,
            layered_moves: Vec::new(),
            frame: MovementFrame::default(),
            walking: WalkingMode::default(),
            falling: FallingMode::default(),
            sliding: SlidingMode::default(),
            custom_modes: HashMap::new(),
        }
    }

    /// Register a custom (or replacement) `MovementMode` under an open `ModeId`.
    pub fn register_mode(&mut self, id: ModeId, mode: Arc<dyn MovementMode>) {
        self.custom_modes.insert(id, mode);
    }

    pub(crate) fn enter_mode(&mut self, mode: ModeId) {
        self.state.active_mode = mode;
        self.state.mode_time = 0.0;
        if !mode.is_traversal() {
            self.state.traversal = None;
        }
    }

    /// Activate any built-in or registered custom `MovementMode`.
    pub fn set_active_mode(&mut self, id: ModeId) -> bool {
        let known = self.custom_modes.contains_key(&id)
            || matches!(
                id,
                ModeId::WALKING
                    | ModeId::FALLING
                    | ModeId::VAULTING
                    | ModeId::MANTLING
                    | ModeId::SLIDING
            );
        if known {
            self.enter_mode(id);
        }
        known
    }

    pub fn set_gravity(&mut self, gravity: f32) {
        self.falling.gravity = gravity;
    }

    pub fn gravity(&self) -> f32 {
        self.falling.gravity
    }

    /// Physics uses the capsule center, animation and movement use the feet.
    pub fn body_offset(&self) -> DVec3 {
        DVec3::Y * f64::from(self.current_half_height() + self.capsule_radius)
    }

    pub fn set_speeds(&mut self, walk_speed: f32, sprint_speed: f32) {
        self.walking.walk_speed = walk_speed;
        self.walking.sprint_speed = sprint_speed;
        self.falling.walk_speed = walk_speed;
        self.falling.sprint_speed = sprint_speed;
    }

    pub fn queue_layered_move(&mut self, lm: Box<dyn LayeredMove>) {
        self.layered_moves.push(lm);
    }

    fn active_mode_ref(&self) -> &dyn MovementMode {
        if let Some(custom) = self.custom_modes.get(&self.state.active_mode) {
            return custom.as_ref();
        }
        match self.state.active_mode {
            ModeId::WALKING => &self.walking,
            ModeId::FALLING => &self.falling,
            ModeId::VAULTING | ModeId::MANTLING => &TraversalMode,
            ModeId::SLIDING => &self.sliding,
            _ => &self.walking,
        }
    }

    /// Sample intent once per frame, consume press edges once, and conserve animation
    /// displacement across zero or multiple simulation steps.
    pub fn simulate_frame(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        plan: engine_core::time::StepPlan,
    ) -> TrajectoryPrediction {
        self.simulate_with_motion(input, query, plan, None)
    }

    /// The animation source is shared and immutable. It is consulted only for
    /// a probe or a live traversal, never for ordinary walking.
    pub fn simulate_with_motion(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        plan: engine_core::time::StepPlan,
        motion: Option<&dyn crate::TraversalMotion>,
    ) -> TrajectoryPrediction {
        self.simulate_with_graph(input, query, plan, motion, None)
    }

    pub fn simulate_with_graph(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        plan: engine_core::time::StepPlan,
        motion: Option<&dyn crate::TraversalMotion>,
        program: Option<&dyn MotionProgram>,
    ) -> TrajectoryPrediction {
        self.simulate(
            input,
            query,
            plan,
            MotionSources {
                traversal: motion,
                actions: program,
                graph: None,
            },
        )
    }

    pub fn simulate(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        plan: engine_core::time::StepPlan,
        mut sources: MotionSources<'_>,
    ) -> TrajectoryPrediction {
        if plan.count > 0 && plan.last_step <= self.frame.last_step {
            return self.frame.prediction;
        }
        self.clear_step_events();
        if let Some(command) = input.animation {
            self.frame.player.pending = Some(command);
        }
        let buttons = u8::from(input.jump_pressed)
            | (u8::from(input.vault_pressed) << 1)
            | (u8::from(input.slide_pressed) << 2);
        self.frame.pending_buttons |= buttons & !self.frame.last_buttons;
        self.frame.last_buttons = buttons;
        if let Some(delta) = input.warped_root_motion {
            let pending = self.frame.pending_root.get_or_insert_with(Default::default);
            pending.translation += delta.translation;
            pending.yaw_delta += delta.yaw_delta;
        }
        let steps =
            (plan.count as u64).min(plan.last_step.saturating_sub(self.frame.last_step)) as u32;
        if steps > 0 {
            let mut cmd = *input;
            cmd.warped_root_motion = self.frame.pending_root.take().map(|mut root| {
                root.translation /= steps as f32;
                root.yaw_delta /= steps as f32;
                root
            });
            for (index, step_id) in plan.ids().enumerate().skip((plan.count - steps) as usize) {
                self.frame.last_step = step_id;
                cmd.jump_pressed = self.frame.pending_buttons & 1 != 0;
                cmd.vault_pressed = self.frame.pending_buttons & 2 != 0;
                cmd.slide_pressed = self.frame.pending_buttons & 4 != 0;
                self.frame.pending_buttons = 0;
                self.frame.previous = Some((self.state.position, self.state.orientation));
                let substep = query.map(|q| engine_physics::SubstepQuery::new(q, index as u32));
                let accumulated = sources
                    .graph
                    .is_some()
                    .then(|| std::mem::take(&mut self.events));
                self.frame.prediction = self.integrate(
                    &cmd,
                    substep.as_ref().map(|q| q as &dyn PhysicsSceneQuery),
                    &mut sources,
                    engine_core::time::FIXED_DT,
                );
                if let Some(graph) = &mut sources.graph {
                    graph.resolve(ResolvedStep {
                        entity: self.entity,
                        dt: engine_core::time::FIXED_DT,
                        state: &self.state,
                        command: &cmd,
                        trajectory: self.frame.prediction,
                        report: self.frame.reports.last().expect("integrated step"),
                        slide_phase: self.slide_phase(),
                        events: &self.events,
                    });
                }
                if let Some(mut total) = accumulated {
                    total.accumulate(self.events);
                    self.events = total;
                }
            }
        }
        self.frame.prediction
    }

    /// A sleeping controller can miss ticks. Never integrate the gap on wake.
    pub fn last_step_id(&self) -> Option<u64> {
        (self.frame.last_step != 0).then_some(self.frame.last_step)
    }

    /// Clear transient step publications on a paused display frame without
    /// losing held buttons, the active player or its interpolation pair.
    pub fn clear_step_events(&mut self) {
        self.events = MovementEvents::default();
        self.frame.reports.clear();
    }

    pub fn reset_frame(&mut self) {
        self.events = MovementEvents::default();
        self.frame = MovementFrame::default();
    }

    pub fn display_pose(&self, alpha: f32) -> Option<(DVec3, Quat)> {
        let (pos, rot) = self.frame.previous?;
        Some((
            pos.lerp(self.state.position, alpha as f64),
            rot.slerp(self.state.orientation, alpha),
        ))
    }

    pub fn teleport(&mut self, feet: DVec3) {
        self.reset_frame();
        self.layered_moves.clear();
        self.state = MoverSyncState {
            position: feet,
            orientation: self.state.orientation,
            ..Default::default()
        };
    }

    fn apply_support_carry(&mut self, query: Option<&dyn PhysicsSceneQuery>) {
        let (Some(support), Some(q)) = (self.state.support, query) else {
            return;
        };
        let Some((carry, yaw_delta)) = q.support_delta(support, self.state.position) else {
            return;
        };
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
            let carried = self.sweep_and_slide(horiz_or_down, query, false, false);
            self.state.position += carried.as_dvec3();
        }
        if yaw_delta.abs() > 1e-6 {
            self.state.orientation =
                (Quat::from_rotation_y(yaw_delta) * self.state.orientation).normalize();
        }
    }

    fn integrate(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        sources: &mut MotionSources<'_>,
        dt: f32,
    ) -> TrajectoryPrediction {
        let motion = sources.traversal;
        let dt = dt.clamp(1e-4, 0.05);
        let was_grounded = self.state.grounded;
        if was_grounded && self.state.traversal.is_none() {
            self.apply_support_carry(query);
        }
        self.update_traversal(input, query, motion);
        let mut cmd = *input;
        if self.state.traversal.is_some() {
            cmd.warped_root_motion = motion.and_then(|m| self.traversal_step(m, dt));
            if cmd.warped_root_motion.is_none() {
                self.cancel_traversal();
            }
        }
        let input = &cmd;
        self.try_consume_jump(input, was_grounded);

        let traversal = self.state.traversal;
        let traversing = traversal.is_some();
        let traversal_phase = traversal.map_or(0., |path| {
            ((self.state.mode_time + dt) / path.duration_s).min(1.)
        });
        let (proposed, graph_motion) = self.propose_move(input, sources, dt, traversing);
        let step_start = (self.state.position, self.state.orientation);

        let delta = self.sweep_and_slide(
            proposed.linear_velocity * dt,
            query,
            traversing,
            was_grounded,
        );
        self.state.position += delta.as_dvec3();
        self.state.velocity = delta / dt;
        self.resolve_ground_support(query, proposed.linear_velocity.y, dt, was_grounded);

        if traversing {
            // Include any support correction in the final accepted root delta.
            self.events.traversal_root.translation +=
                (self.state.position - step_start.0).as_vec3();
            self.events.traversal_root.yaw_delta += proposed.delta_yaw;
        }

        let drive_facing = traversing || graph_motion.is_some_and(|(_, facing)| facing);
        self.update_orientation(input, proposed.delta_yaw, drive_facing, dt);

        self.record_step_report(
            step_start,
            (traversal, traversal_phase),
            graph_motion,
            input.warped_root_motion,
            proposed.delta(dt),
        );
        self.evaluate_mode_transition(input, dt);
        self.predict(input)
    }

    fn try_consume_jump(&mut self, input: &MoverInputCmd, was_grounded: bool) {
        if !input.jump_pressed
            || !matches!(self.state.active_mode, ModeId::WALKING | ModeId::FALLING)
        {
            return;
        }
        // Walking off a ledge consumes the ground jump.
        let used = if was_grounded {
            0
        } else {
            self.state.jumps.max(1)
        };
        if used < self.max_jumps {
            self.state.jumps = used + 1;
            self.state.velocity.y = self.jump_speed;
            self.state.grounded = false;
            self.enter_mode(ModeId::FALLING);
            self.events.jump = self.state.jumps;
        }
    }

    fn propose_move(
        &mut self,
        input: &MoverInputCmd,
        sources: &mut MotionSources<'_>,
        dt: f32,
        traversing: bool,
    ) -> (ProposedMove, Option<(RootMotionDelta, bool)>) {
        self.state.dashing = false;
        let move_ctx = MoveContext {
            dt,
            gravity: self.falling.gravity,
        };
        // 1. Base mode proposed move
        let mut proposed = self
            .active_mode_ref()
            .generate_move(input, &self.state, move_ctx);

        // 2. Mix active Layered Moves (Dash / Knockback / custom)
        let layered = !self.layered_moves.is_empty();
        let mut i = 0;
        while !traversing && i < self.layered_moves.len() {
            self.state.dashing |= self.layered_moves[i].flags().contains(LayerFlags::DASH);
            let mix = self.layered_moves[i].mix_mode();
            let (lm_move, finished) = self.layered_moves[i].generate_move(&self.state, dt);
            proposed.mix(mix, lm_move);
            if finished {
                self.layered_moves.remove(i);
            } else {
                i += 1;
            }
        }

        // Apply optional warped root motion directly from UAF when present
        if !traversing && let Some(rm) = input.warped_root_motion {
            if rm.translation.length_squared() > 1e-8 {
                proposed.linear_velocity = rm.translation / dt;
            }
            proposed.delta_yaw += rm.yaw_delta;
        }

        let mut graph_motion = self.graph_step(sources.actions, &mut proposed, dt);
        if let Some(graph) = &mut sources.graph {
            let can_drive = !traversing
                && !layered
                && graph_motion.is_none()
                && input.warped_root_motion.is_none();
            let output = graph.propose(GraphStep {
                entity: self.entity,
                step_id: self.frame.last_step,
                dt,
                state: &self.state,
                command: input,
                trajectory: self.predict(input),
                proposed: proposed.delta(dt),
                previous_accepted: self.frame.player.accepted,
                can_drive,
            });
            if can_drive && let Some(motion) = output {
                graph_motion = proposed.apply_graph(motion, dt);
            }
        }
        (proposed, graph_motion)
    }

    /// Resolve only inward velocity, with automatic grounded step-up over curbs/stairs up to
    /// `self.max_step_height`. A second sweep prevents sliding through a corner.
    fn sweep_and_slide(
        &mut self,
        initial_delta: Vec3,
        query: Option<&dyn PhysicsSceneQuery>,
        traversing: bool,
        was_grounded: bool,
    ) -> Vec3 {
        let Some(q) = query else {
            return initial_delta;
        };
        let hh = self.current_half_height();
        let rad = self.capsule_radius;
        let mut origin = self.state.position + DVec3::Y * f64::from(hh + rad + 0.01);
        let mut remaining = initial_delta;
        let mut delta = Vec3::ZERO;
        let mut stepped = false;
        for _ in 0..3 {
            if remaining.length_squared() < 1e-10 {
                break;
            }
            let Some(hit) = q.sweep_capsule(origin, hh, rad, remaining, Some(self.entity)) else {
                delta += remaining;
                break;
            };
            let safe = remaining * (hit.toi - 0.001 / remaining.length()).clamp(0., 1.);

            // Grounded auto step-up (UE `StepUp` / Quake stair-slide): when hitting a low
            // vertical face (curb, stair riser) while grounded, test lifting up to
            // `max_step_height`, advancing horizontally, and settling onto a walkable top surface.
            if was_grounded
                && !traversing
                && !stepped
                && self.max_step_height > 0.01
                && hit.normal.y.abs() < 0.35
            {
                let horiz = remaining.with_y(0.0);
                if horiz.length_squared() > 1e-8 {
                    let max_step = self.max_step_height;
                    let lift = q
                        .sweep_capsule(origin, hh, rad, Vec3::Y * max_step, Some(self.entity))
                        .map_or(max_step, |up| (max_step * up.toi - 0.002).max(0.0));
                    if lift > 0.02 {
                        let lifted_origin = origin + DVec3::Y * f64::from(lift);
                        let step_fwd = q
                            .sweep_capsule(lifted_origin, hh, rad, horiz, Some(self.entity))
                            .map_or(horiz, |fwd| {
                                horiz * (fwd.toi - 0.001 / horiz.length()).clamp(0., 1.)
                            });
                        if step_fwd.length_squared() > safe.with_y(0.0).length_squared() + 1e-6 {
                            let settled_top = lifted_origin + step_fwd.as_dvec3();
                            let drop_dist = lift + 0.02;
                            if let Some(down) = q.sweep_capsule(
                                settled_top,
                                hh,
                                rad,
                                -Vec3::Y * drop_dist,
                                Some(self.entity),
                            ) && down.normal.y >= 0.65
                            {
                                let rise =
                                    (lift - drop_dist * down.toi + 0.002).clamp(0.0, max_step);
                                let step_delta = Vec3::new(step_fwd.x, rise, step_fwd.z);
                                delta += step_delta;
                                origin += step_delta.as_dvec3();
                                remaining = Vec3::new(
                                    remaining.x - step_fwd.x,
                                    remaining.y.max(0.0),
                                    remaining.z - step_fwd.z,
                                );
                                stepped = true;
                                continue;
                            }
                        }
                    }
                }
            }

            delta += safe;
            origin += safe.as_dvec3();
            remaining -= safe;
            let inward = remaining.dot(hit.normal);
            if inward >= -1e-6 {
                // Touching or grazing a parallel surface: nudge slightly clear along its normal
                // and continue sweeping so another obstacle further along `remaining` is never skipped.
                let nudge = if safe.length_squared() < 1e-12 {
                    0.002
                } else {
                    0.001
                };
                origin += (hit.normal * nudge).as_dvec3();
                continue;
            }
            remaining -= hit.normal * inward;
            if traversing && hit.normal.y < 0.65 {
                self.cancel_traversal();
                break;
            }
        }
        delta
    }

    fn resolve_ground_support(
        &mut self,
        query: Option<&dyn PhysicsSceneQuery>,
        proposed_vy: f32,
        dt: f32,
        was_grounded: bool,
    ) {
        self.state.grounded = false;
        self.state.support = None;
        let can_snap = proposed_vy <= 0.01
            && self
                .state
                .traversal
                .is_none_or(|path| self.state.mode_time + dt >= path.duration_s);
        if let Some(q) = query {
            let down = if was_grounded { 0.22 } else { 0.04 };
            if can_snap && let Some(hit) = q.support(self.state.position, 0.20, down, self.entity) {
                self.state.position.y = hit.point.y;
                self.state.grounded = true;
                self.state.ground_normal = hit.normal;
                self.state.support = hit.hit_entity;
                if let Some(kick) = hit.hit_entity.and_then(|e| q.surface_impulse(e))
                    && kick.y > 0.
                {
                    self.state.velocity.y = 0.;
                    self.state.velocity += kick;
                    self.state.support = None;
                    self.state.grounded = false;
                    self.enter_mode(ModeId::FALLING);
                    self.state.jumps = 1;
                    self.events.jump = 1;
                }
            }
        } else if can_snap && self.state.position.y <= 0. {
            self.state.position.y = 0.;
            self.state.grounded = true;
            self.state.ground_normal = Vec3::Y;
        }
        if self.state.grounded {
            if !was_grounded {
                self.events.landed = true;
                self.events.landing_speed = (-proposed_vy).max(0.);
            }
            self.state.velocity.y = 0.;
            self.state.jumps = 0;
        }
    }

    /// Smooth orientation toward explicit `look_dir` (preserves strafing & backward retreat)
    /// or horizontal movement velocity when not explicitly driven by animation/traversal.
    fn update_orientation(
        &mut self,
        input: &MoverInputCmd,
        delta_yaw: f32,
        drive_facing: bool,
        dt: f32,
    ) {
        if drive_facing || delta_yaw.abs() > 1e-5 {
            self.state.orientation =
                (Quat::from_rotation_y(delta_yaw) * self.state.orientation).normalize();
            return;
        }
        let look_h = input.look_dir.with_y(0.);
        let dir = if look_h.length_squared() > 0.01 {
            look_h
        } else {
            self.state.velocity.with_y(0.)
        };
        if dir.length_squared() > 0.04 {
            let target_q = Quat::from_rotation_y(dir.x.atan2(dir.z));
            self.state.orientation = self.state.orientation.slerp(target_q, (dt * 10.0).min(1.0));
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
        let rotation = self.state.orientation * initial_orientation.inverse();
        let forward = rotation * Vec3::Z;
        let accepted = RootMotionDelta {
            translation: (self.state.position - step_start).as_vec3(),
            yaw_delta: forward.x.atan2(forward.z),
        };
        if graph_motion.is_some() {
            let total = self.events.motion_root.get_or_insert_with(Default::default);
            total.translation += accepted.translation;
            total.yaw_delta += accepted.yaw_delta;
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

    fn evaluate_mode_transition(&mut self, input: &MoverInputCmd, dt: f32) {
        self.state.mode_time += dt;
        let next_mode = self
            .active_mode_ref()
            .evaluate_transition(input, &self.state);
        if let Some(m) = next_mode
            && m != self.state.active_mode
        {
            self.enter_mode(m);
        }
    }

    // The proposal sees pre-sweep velocity. The resolved prediction instead
    // reflects collision and the final orientation of this step.
    fn predict(&self, input: &MoverInputCmd) -> TrajectoryPrediction {
        let inv_rot = self.state.orientation.inverse();
        let target_speed = if input.sprint_down {
            self.walking.sprint_speed
        } else {
            self.walking.walk_speed
        };
        let desired_vel = input.move_intent.with_y(0.) * target_speed;
        let mut pts = [TrajectoryPoint::default(); 3];
        for (idx, t) in [0.2f32, 0.4, 0.6].into_iter().enumerate() {
            let pred_vel = self.state.velocity.lerp(desired_vel, (t * 2.5).min(1.0));
            let world_off = (pred_vel * t).with_y(0.);
            let local_off = inv_rot * world_off;
            let facing_w = if desired_vel.length_squared() > 0.01 {
                desired_vel.normalize()
            } else {
                self.state.orientation * Vec3::Z
            };
            pts[idx] = TrajectoryPoint {
                time_offset_s: t,
                local_offset: local_off,
                facing_dir: (inv_rot * facing_w).normalize_or_zero(),
            };
        }

        TrajectoryPrediction {
            points: pts,
            desired_speed: desired_vel.length(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::time::{EngineClock, FrameInput};
    #[test]
    fn fixed_movement_preserves_short_press_and_frame_rate_independent_travel() {
        let run = |fps: u32| {
            let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
            let mut clock = EngineClock::default();
            for i in 0..fps {
                mover.simulate_frame(
                    &MoverInputCmd {
                        move_intent: Vec3::X,
                        jump_pressed: i == 0,
                        ..Default::default()
                    },
                    None,
                    clock.advance(FrameInput::offline(fps).unwrap()).steps,
                );
                if i == fps / 4 {
                    assert!(mover.state.position.y > 0.5);
                }
            }
            mover.state.position
        };
        let reference = run(60);
        for fps in [30, 144] {
            assert!(reference.distance(run(fps)) < 1e-5);
        }
    }

    #[test]
    fn edge_survives_a_zero_step_and_is_consumed_once_across_six_steps() {
        let mut clock = EngineClock::default();
        let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
        let press = MoverInputCmd {
            jump_pressed: true,
            ..Default::default()
        };
        mover.simulate_frame(
            &press,
            None,
            clock.advance(FrameInput::offline(120).unwrap()).steps,
        );
        assert_eq!(mover.state.jumps, 0);
        let plan = clock.advance(FrameInput::offline(10).unwrap()).steps;
        assert_eq!(plan.count, 6);
        mover.simulate_frame(&MoverInputCmd::default(), None, plan);
        assert_eq!((mover.events.jump, mover.state.jumps), (1, 1));
        assert!(mover.display_pose(plan.alpha).unwrap().0.y < mover.state.position.y);
        mover.reset_frame();
        assert!(mover.display_pose(plan.alpha).is_none());
    }
    #[test]
    fn a_hold_cannot_consume_the_second_jump_and_landing_rearms_both() {
        let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
        let mut clock = EngineClock::default();
        let mut step = |down| {
            mover.simulate_frame(
                &MoverInputCmd {
                    jump_pressed: down,
                    ..Default::default()
                },
                None,
                clock.advance(FrameInput::BENCHMARK).steps,
            );
            (mover.events, mover.state.jumps)
        };
        assert_eq!(step(true).0.jump, 1);
        for _ in 0..12 {
            assert_eq!(step(true).1, 1);
        }
        step(false);
        assert_eq!(step(true).0.jump, 2);
        step(false);
        assert_eq!(step(true).0.jump, 0);
        assert!((0..90).any(|_| step(false).0.landed));
        assert_eq!(step(true).0.jump, 1);
    }

    #[test]
    fn grounded_walker_steps_up_curb_and_stops_at_tall_wall() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut world = QueryWorld::default();
        let mut input = PhysicsInputBuffer::default();
        // Flat road at y = 0.0
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(10, 1),
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([20.0, 0.25, 20.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        // Raised 0.161 m sidewalk curb starting at x = 1.0
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(11, 1),
            position: DVec3::new(3.0, 0.0805, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([2.0, 0.0805, 5.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        // Tall 1.2 m wall starting at x = 4.0 (must NOT be climbed)
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(12, 1),
            position: DVec3::new(4.5, 0.6, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([0.5, 0.6, 5.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&input, 1);
        let view = world.view();
        let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.capsule_radius = 0.34;
        mover.capsule_half_height = 0.45;
        mover.set_speeds(1.8, 2.6);
        let mut clock = EngineClock::default();
        for _ in 0..180 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::X,
                    look_dir: Vec3::X,
                    ..Default::default()
                },
                Some(&view),
                clock.advance(FrameInput::BENCHMARK).steps,
            );
        }
        assert!(
            mover.state.position.x > 2.5,
            "walker must climb the 0.161 m curb instead of snagging (x = {})",
            mover.state.position.x
        );
        assert!(
            (mover.state.position.y - 0.161).abs() < 0.02,
            "walker should stand cleanly on the 0.161 m sidewalk (y = {})",
            mover.state.position.y
        );
        assert!(
            mover.state.position.x < 3.9,
            "walker must stop at the 1.2 m wall (x = {})",
            mover.state.position.x
        );
    }

    #[test]
    fn grounded_character_rides_moving_and_rotating_kinematic_platform() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut world = QueryWorld::default();
        let plat = EntityId::new(90, 1);
        let mut input = PhysicsInputBuffer::default();
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: plat,
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Kinematic,
            shape: PhysicsShape::cuboid([3.0, 0.25, 3.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&input, 1);

        // Stand off-center at (1.5, 0.0, 0.0) so platform rotation exercises orbital carry + yaw.
        let mut mover =
            MoverComponent::new(EntityId::new(1, 1), DVec3::new(1.5, 0.0, 0.0), Quat::IDENTITY);
        let mut clock = EngineClock::default();
        // Establish initial ground contact.
        mover.simulate_frame(
            &MoverInputCmd::default(),
            Some(&world.view()),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert!(mover.state.grounded);
        assert_eq!(mover.state.support, Some(plat));

        // Translate platform +6 m in X and rotate +PI/2 around Y across 60 steps.
        let total_steps = 60u32;
        for step in 1..=total_steps {
            let t = step as f64 / total_steps as f64;
            let px = 6.0 * t;
            let yaw = (std::f32::consts::FRAC_PI_2 as f64 * t) as f32;
            let mut batch = PhysicsInputBuffer::default();
            batch
                .pose_targets
                .push((plat, DVec3::new(px, -0.25, 0.0), Quat::from_rotation_y(yaw)));
            let plan = clock.advance(FrameInput::BENCHMARK).steps;
            world.sync_inputs(&batch, plan.count);
            mover.simulate_frame(&MoverInputCmd::default(), Some(&world.view()), plan);
            assert!(
                mover.state.grounded && mover.state.support == Some(plat),
                "character slipped off platform on step {step}: pos={:?}",
                mover.state.position
            );
        }

        // Local offset (1.5, 0, 0) rotated by +PI/2 around Y is (0, 0, -1.5), shifted by +6 m in X -> (6.0, 0.0, -1.5).
        let expected = DVec3::new(6.0, 0.0, -1.5);
        assert!(
            (mover.state.position - expected).length() < 0.08,
            "expected character carried to {expected:?}, got {:?}",
            mover.state.position
        );
        // Character yaw followed platform rotation (+PI/2).
        let fwd = mover.state.orientation * Vec3::Z;
        let yaw = fwd.x.atan2(fwd.z);
        assert!(
            (yaw - std::f32::consts::FRAC_PI_2).abs() < 0.05,
            "expected yaw ~PI/2, got {yaw}"
        );
        // Standing still on the platform must NOT report spurious locomotion speed.
        assert!(
            mover.state.velocity.length() < 0.05,
            "idle rider must report ~0 own velocity, got {:?}",
            mover.state.velocity
        );
    }
}
