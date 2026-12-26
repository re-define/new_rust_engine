mod playback;
mod simulation;
use crate::TraversalPath;
use crate::layered::{LayerFlags, LayeredMove, MixMode};
use crate::modes::{
    FallingMode, ModeId, MoveContext, MovementMode, SlidingMode, TraversalMode, WalkingMode,
};
use crate::modifiers::{
    ActiveModifier, FloorCheckResult, InstantMovementEffect, ModifierHandle, MovementModifier,
    RelativeBaseAnchor, SimBlackboard,
};
use crate::trajectory::TrajectoryHistory;
use crate::transitions::{MAX_SUBSTEP_REFUNDS, MovementTransition, TransitionEvalResult};
use engine_core::{EntityId, GameplayTag, GameplayTagRegistry};
use engine_core::motion::{MotionCommand, MotionProgram};
pub use engine_core::motion::{RootMotionDelta, TrajectoryPoint, TrajectoryPrediction};
use engine_physics::{BodyKind, PhysicsSceneQuery};
use glam::{DVec3, Quat, Vec3};
pub use playback::{MoverCheckpoint, StepReport};
use serde::{Deserialize, Serialize};
pub use simulation::{GraphMove, GraphStep, MotionSources, ResolvedStep, StepGraph};
use std::collections::HashMap;
use std::sync::Arc;

/// Minimum surface normal Y component considered walkable (~49.5 deg max slope).
const WALKABLE_FLOOR_NORMAL_Y: f32 = 0.65;
/// Vertical hover offset used when starting horizontal capsule sweeps above a walkable floor.
const CAPSULE_SWEEP_HOVER_M: f32 = 0.01;
/// Shape-cast target skin distance used by `QueryWorld::sweep_capsule_filtered`.
const SHAPE_CAST_TARGET_DIST_M: f32 = 0.005;
/// Radius reduction for adjacent-wall rejection during downward floor sweeps (`UFloorQueryUtils`).
const FLOOR_EDGE_REJECT_M: f32 = 0.04;

/// Verify whether a capsule-hemisphere contact `hit` lies on a walkable surface or step tread edge.
/// When a rounded capsule bottom contacts a sharp horizontal step edge at offset `d`, the capsule's
/// radial normal has `normal.y = sqrt(R^2 - d^2) / R < WALKABLE_FLOOR_NORMAL_Y` even though the
/// step's top tread face is completely flat (`face_normal = +Y`). Probing `1.5 cm` inward across
/// the contacted edge distinguishes real walkable stair/curb treads from steep unwalkable wedges
/// and thin vertical barriers.
fn probe_walkable_tread(
    q: &dyn PhysicsSceneQuery,
    capsule_center: DVec3,
    hit: &engine_physics::SweepHit,
    fallback_horiz_dir: Vec3,
    ignore: EntityId,
) -> Option<engine_physics::SweepHit> {
    if hit.normal.y >= WALKABLE_FLOOR_NORMAL_Y {
        return Some(*hit);
    }
    // Fast-path: true collider face normal (e.g., flat cuboid stair tread edge) avoids an extra raycast.
    if hit.surface_normal.y >= WALKABLE_FLOOR_NORMAL_Y && hit.normal.y > 0.08 {
        let mut resolved = *hit;
        resolved.normal = hit.surface_normal;
        return Some(resolved);
    }
    if hit.normal.y <= 0.08 {
        return None;
    }
    let to_edge = Vec3::new(
        (hit.point.x - capsule_center.x) as f32,
        0.0,
        (hit.point.z - capsule_center.z) as f32,
    );
    let dir = to_edge
        .try_normalize()
        .or_else(|| fallback_horiz_dir.with_y(0.0).try_normalize())?;
    let probe_origin = hit.point + DVec3::new(f64::from(dir.x) * 0.015, 0.025, f64::from(dir.z) * 0.015);
    let tread = q.raycast_down(probe_origin, 0.06, Some(ignore))?;
    (tread.normal.y >= WALKABLE_FLOOR_NORMAL_Y && (tread.point.y - hit.point.y).abs() <= 0.03)
        .then_some(tread)
}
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

/// Optional UE6 ChaosMover-inspired physical reaction parameters for dynamic body contacts.
/// When enabled, standing on or pushing into `BodyKind::Dynamic` rigid bodies emits clamped
/// reaction impulses into [`MoverComponent::pending_reactions`] for `PhysicsInputBuffer::impulses`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroundReactionConfig {
    pub enabled: bool,
    /// Simulated character mass (kg) used for downward gravitational support reaction.
    pub character_mass_kg: f32,
    /// Fraction `[0.0, 1.0]` of character weight transferred onto dynamic support surfaces.
    pub fractional_ground_reaction: f32,
    /// Maximum horizontal radial push force (N) exerted when walking into a dynamic body.
    pub radial_force_limit: f32,
}

impl Default for GroundReactionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            character_mass_kg: 75.0,
            fractional_ground_reaction: 0.85,
            radial_force_limit: 400.0,
        }
    }
}

#[derive(Clone, Default)]
struct MovementFrame {
    player: playback::Player,
    reports: playback::ReportStorage,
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
    pub blackboard: SimBlackboard,
    pub trajectory_history: TrajectoryHistory,
    pub max_jumps: u8,
    pub jump_speed: f32,
    /// Maximum vertical curb/stair height (meters) a grounded walker automatically steps onto.
    pub max_step_height: f32,
    pub capsule_half_height: f32,
    pub capsule_radius: f32,
    /// Inherit tangential velocity when jumping or stepping off a moving/rotating platform (`BasedMovementUtils`).
    pub inherit_moving_base_velocity: bool,
    /// Enable horizontal wall-deflection look-ahead during future trajectory rollout.
    pub predict_wall_deflection: bool,
    /// Optional ChaosMover-inspired clamped reaction impulses emitted onto dynamic bodies.
    pub ground_reaction: GroundReactionConfig,
    pub layered_moves: Vec<Box<dyn LayeredMove>>,
    instant_effects: Vec<Box<dyn InstantMovementEffect>>,
    modifiers: Vec<ActiveModifier>,
    next_modifier_handle: u64,
    pending_reactions: Vec<(EntityId, Vec3)>,
    frame: MovementFrame,
    pub(crate) walking: WalkingMode,
    pub(crate) falling: FallingMode,
    pub(crate) sliding: SlidingMode,
    custom_modes: HashMap<ModeId, Arc<dyn MovementMode>>,
    global_transitions: Vec<Arc<dyn MovementTransition>>,
    mode_transitions: HashMap<ModeId, Vec<Arc<dyn MovementTransition>>>,
}

impl MoverComponent {
    pub fn new(entity: EntityId, start_pos: DVec3, start_rot: Quat) -> Self {
        Self {
            entity,
            events: MovementEvents::default(),
            blackboard: SimBlackboard::default(),
            trajectory_history: TrajectoryHistory::default(),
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
            inherit_moving_base_velocity: true,
            predict_wall_deflection: false,
            ground_reaction: GroundReactionConfig::default(),
            layered_moves: Vec::new(),
            instant_effects: Vec::new(),
            modifiers: Vec::new(),
            next_modifier_handle: 1,
            pending_reactions: Vec::new(),
            frame: MovementFrame::default(),
            walking: WalkingMode::default(),
            falling: FallingMode::default(),
            sliding: SlidingMode::default(),
            custom_modes: HashMap::new(),
            global_transitions: Vec::new(),
            mode_transitions: HashMap::new(),
        }
    }

    /// Register a custom (or replacement) `MovementMode` under an open `ModeId`.
    pub fn register_mode(&mut self, id: ModeId, mode: Arc<dyn MovementMode>) {
        self.custom_modes.insert(id, mode);
    }

    /// Register a pluggable global [`MovementTransition`] evaluated regardless of active mode.
    pub fn add_global_transition(&mut self, transition: Arc<dyn MovementTransition>) {
        self.global_transitions.push(transition);
    }

    /// Register a pluggable [`MovementTransition`] evaluated whenever `mode` is active.
    pub fn add_mode_transition(&mut self, mode: ModeId, transition: Arc<dyn MovementTransition>) {
        self.mode_transitions
            .entry(mode)
            .or_default()
            .push(transition);
    }

    /// Queue a single-tick rollback-safe [`InstantMovementEffect`] applied at the next fixed step.
    pub fn queue_instant_effect(&mut self, effect: Box<dyn InstantMovementEffect>) {
        self.instant_effects.push(effect);
    }

    /// Attach a timed or indefinite [`MovementModifier`] (e.g. [`crate::StanceModifier`]) and
    /// immediately refresh `SimBlackboard` aggregates.
    pub fn add_modifier(&mut self, modifier: Box<dyn MovementModifier>) -> ModifierHandle {
        let handle = ModifierHandle(self.next_modifier_handle);
        self.next_modifier_handle = self.next_modifier_handle.wrapping_add(1).max(1);
        self.modifiers.push(ActiveModifier { handle, modifier });
        self.refresh_modifier_blackboard();
        handle
    }

    /// Cancel an active modifier by [`ModifierHandle`].
    pub fn cancel_modifier(&mut self, handle: ModifierHandle) -> bool {
        if let Some(pos) = self.modifiers.iter().position(|m| m.handle == handle) {
            let mut active = self.modifiers.remove(pos);
            active
                .modifier
                .on_end(&mut self.state, &mut self.blackboard);
            self.refresh_modifier_blackboard();
            true
        } else {
            false
        }
    }

    /// Hierarchically cancel every active modifier matching `tag` in `registry`
    /// (e.g. cancelling `"Movement.Stance"` cancels `"Movement.Stance.Crouch"`).
    pub fn cancel_modifiers_by_tag(
        &mut self,
        tag: GameplayTag,
        registry: &GameplayTagRegistry,
    ) -> usize {
        let mut removed = 0usize;
        let mut i = 0;
        while i < self.modifiers.len() {
            if self.modifiers[i].matches_tag_hierarchical(tag, registry) {
                let mut active = self.modifiers.remove(i);
                active
                    .modifier
                    .on_end(&mut self.state, &mut self.blackboard);
                removed += 1;
            } else {
                i += 1;
            }
        }
        if removed > 0 {
            self.refresh_modifier_blackboard();
        }
        removed
    }

    /// Cancel every active modifier carrying the exact `GameplayTag` without requiring a registry lookup.
    pub fn cancel_modifiers_by_exact_tag(&mut self, tag: GameplayTag) -> usize {
        let mut removed = 0usize;
        let mut i = 0;
        while i < self.modifiers.len() {
            if self.modifiers[i].matches_exact_tag(tag) {
                let mut active = self.modifiers.remove(i);
                active
                    .modifier
                    .on_end(&mut self.state, &mut self.blackboard);
                removed += 1;
            } else {
                i += 1;
            }
        }
        if removed > 0 {
            self.refresh_modifier_blackboard();
        }
        removed
    }

    #[inline]
    pub fn active_modifier_count(&self) -> usize {
        self.modifiers.len()
    }

    /// Pending clamped dynamic-body reaction impulses collected during this frame's fixed steps.
    #[inline]
    pub fn pending_reactions(&self) -> &[(EntityId, Vec3)] {
        &self.pending_reactions
    }

    /// Drain collected dynamic-body reaction impulses to submit into `PhysicsInputBuffer::impulses`.
    pub fn drain_reactions(&mut self) -> std::vec::Drain<'_, (EntityId, Vec3)> {
        self.pending_reactions.drain(..)
    }

    fn push_reaction(&mut self, entity: EntityId, impulse: Vec3) {
        if !impulse.is_finite() || impulse.length_squared() < 1e-10 {
            return;
        }
        if let Some((_, existing)) = self
            .pending_reactions
            .iter_mut()
            .find(|(id, _)| *id == entity)
        {
            *existing += impulse;
        } else {
            self.pending_reactions.push((entity, impulse));
        }
    }

    fn refresh_modifier_blackboard(&mut self) {
        self.blackboard.reset_modifier_aggregates();
        for active in &self.modifiers {
            active.modifier.contribute_blackboard(&mut self.blackboard);
        }
    }

    fn tick_modifiers(&mut self, dt: f32) {
        let mut i = 0;
        while i < self.modifiers.len() {
            if self.modifiers[i].modifier.tick(&self.state, dt) {
                let mut active = self.modifiers.remove(i);
                active
                    .modifier
                    .on_end(&mut self.state, &mut self.blackboard);
            } else {
                i += 1;
            }
        }
        self.refresh_modifier_blackboard();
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

    pub(crate) fn active_mode_ref(&self) -> &dyn MovementMode {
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
        self.pending_reactions.clear();
    }

    pub fn reset_frame(&mut self) {
        self.events = MovementEvents::default();
        self.frame = MovementFrame::default();
        self.pending_reactions.clear();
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
        self.instant_effects.clear();
        self.trajectory_history.clear();
        self.blackboard.relative_base = None;
        self.state = MoverSyncState {
            position: feet,
            orientation: self.state.orientation,
            ..Default::default()
        };
    }

    fn apply_support_carry(&mut self, query: Option<&dyn PhysicsSceneQuery>, dt: f32) {
        let (Some(support), Some(q)) = (self.state.support, query) else {
            self.blackboard.relative_base = None;
            return;
        };
        let Some((carry, yaw_delta)) = q.support_delta(support, self.state.position) else {
            self.blackboard.relative_base = None;
            return;
        };
        let base_vel = carry.as_vec3() / dt.max(1e-4);
        let base_yaw_rate = yaw_delta / dt.max(1e-4);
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
            self.state.orientation =
                (Quat::from_rotation_y(yaw_delta) * self.state.orientation).normalize();
        }
    }

    fn apply_instant_effects(&mut self) {
        if self.instant_effects.is_empty() {
            return;
        }
        let effects = std::mem::take(&mut self.instant_effects);
        for effect in effects {
            effect.apply(&mut self.state, &mut self.blackboard);
        }
    }

    fn evaluate_pluggable_transitions(
        &mut self,
        input: &MoverInputCmd,
        dt: f32,
    ) -> TransitionEvalResult {
        if let Some((tr, res)) = self.global_transitions.iter().find_map(|tr| {
            let res = tr.evaluate(input, &self.state, &self.blackboard, dt);
            res.next_mode
                .filter(|&next| next != self.state.active_mode)
                .map(|_| (Arc::clone(tr), res))
        }) {
            tr.on_trigger(&mut self.state, &mut self.blackboard);
            if let Some(next) = res.next_mode {
                self.enter_mode(next);
            }
            return res;
        }
        let active = self.state.active_mode;
        if let Some((tr, res)) = self.mode_transitions.get(&active).and_then(|list| {
            list.iter().find_map(|tr| {
                let res = tr.evaluate(input, &self.state, &self.blackboard, dt);
                res.next_mode
                    .filter(|&next| next != self.state.active_mode)
                    .map(|_| (Arc::clone(tr), res))
            })
        }) {
            tr.on_trigger(&mut self.state, &mut self.blackboard);
            if let Some(next) = res.next_mode {
                self.enter_mode(next);
            }
            return res;
        }
        TransitionEvalResult::NONE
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
        self.apply_instant_effects();
        self.tick_modifiers(dt);
        let initial_grounded = self.state.grounded;
        if initial_grounded && self.state.traversal.is_none() {
            self.apply_support_carry(query, dt);
        } else if !initial_grounded {
            self.blackboard.relative_base = None;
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
        self.try_consume_jump(input, initial_grounded);

        let traversal = self.state.traversal;
        let traversing = traversal.is_some();
        let traversal_phase = traversal.map_or(0., |path| {
            ((self.state.mode_time + dt) / path.duration_s).min(1.)
        });
        let step_start = (self.state.position, self.state.orientation);

        // UE6-modeled `RemainingMs` substep refund loop (up to `MAX_SUBSTEP_REFUNDS = 3` intra-tick
        // mode handoffs per 16.67 ms fixed tick, strictly conserving total simulated time `dt`).
        let mut remaining_dt = dt;
        let mut refunds = 0u8;
        let mut total_proposed = RootMotionDelta::default();
        let mut first_graph_motion: Option<(RootMotionDelta, bool)> = None;
        let mut was_grounded = self.state.grounded;

        loop {
            // Allow pre-step pluggable transitions before proposing the sub-slice move.
            if !traversing {
                let pre_tr = self.evaluate_pluggable_transitions(input, remaining_dt);
                if pre_tr.next_mode.is_some() {
                    was_grounded = self.state.grounded;
                }
            }

            let (proposed, graph_motion) =
                self.propose_move(input, sources, remaining_dt, traversing, refunds == 0, query);
            if refunds == 0 {
                first_graph_motion = graph_motion;
            }
            let slice_prop = proposed.delta(remaining_dt);
            total_proposed.translation += slice_prop.translation;
            total_proposed.yaw_delta += slice_prop.yaw_delta;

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
            self.resolve_ground_support(query, proposed.linear_velocity.y, consumed_dt, was_grounded);

            // Departing moving-platform walk-off momentum inheritance (`BasedMovementUtils`).
            if was_grounded
                && !self.state.grounded
                && !traversing
                && self.inherit_moving_base_velocity
                && let Some(base) = self.blackboard.relative_base.take()
            {
                self.state.velocity.x += base.base_velocity.x;
                self.state.velocity.z += base.base_velocity.z;
                if base.base_velocity.y > 0.0 {
                    self.state.velocity.y += base.base_velocity.y;
                }
            }

            let drive_facing = traversing || graph_motion.is_some_and(|(_, facing)| facing);
            self.update_orientation(input, proposed.delta_yaw, drive_facing, consumed_dt);

            let refunded_dt = (remaining_dt - consumed_dt).max(0.0);
            let transitioned = self.evaluate_mode_transition(input, consumed_dt);

            if !traversing
                && refunds < MAX_SUBSTEP_REFUNDS
                && refunded_dt > 1e-4
                && (transitioned.next_mode.is_some()
                    || (landing_toi.is_some() && self.state.grounded))
                && (transitioned.refund_time || (landing_toi.is_some() && self.state.grounded))
            {
                refunds += 1;
                remaining_dt = refunded_dt;
                was_grounded = self.state.grounded;
                continue;
            }
            break;
        }

        if traversing {
            // Include any support correction in the final accepted root delta.
            self.events.traversal_root.translation +=
                (self.state.position - step_start.0).as_vec3();
            self.events.traversal_root.yaw_delta += total_proposed.yaw_delta;
        }

        self.trajectory_history
            .push(self.state.position, self.state.orientation, self.state.velocity, dt);

        self.record_step_report(
            step_start,
            (traversal, traversal_phase),
            first_graph_motion,
            input.warped_root_motion,
            total_proposed,
        );
        self.predict_with_query(input, query)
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
            let mut upward_lift = 0.0f32;
            if was_grounded
                && self.inherit_moving_base_velocity
                && let Some(base) = self.blackboard.relative_base.take()
            {
                self.state.velocity.x += base.base_velocity.x;
                self.state.velocity.z += base.base_velocity.z;
                upward_lift = base.base_velocity.y.max(0.0);
            }
            self.state.jumps = used + 1;
            self.state.velocity.y = self.jump_speed + upward_lift;
            self.state.grounded = false;
            self.state.support = None;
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
        allow_graph_drive: bool,
        query: Option<&dyn PhysicsSceneQuery>,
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

        // 1b. Apply active MovementModifiers (e.g. StanceModifier speed scaling)
        if !traversing {
            for active in &self.modifiers {
                active.modifier.modify_move(&self.state, &mut proposed);
            }
        }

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
        if !traversing && allow_graph_drive && let Some(rm) = input.warped_root_motion {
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
        if allow_graph_drive && let Some(graph) = &mut sources.graph {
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
                trajectory: self.predict_with_query(input, query),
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

    /// UE6-modeled (`UWalkingMode` + `UGroundMovementUtils` + `FMovementRecord`) sweep, ramp
    /// deflection, grounded `TryMoveToStepUp`, horizontal surface slide, and optional `ChaosMover`
    /// dynamic-body push reaction impulse emission.
    ///
    /// Returns `(total_delta, relevant_delta, landing_toi)` where `landing_toi` reports the
    /// fraction `t in (0.05, 0.95)` of an airborne walkable landing so the caller can refund
    /// unconsumed `RemainingMs` to the newly entered `WalkingMode`.
    fn sweep_and_slide(
        &mut self,
        initial_delta: Vec3,
        query: Option<&dyn PhysicsSceneQuery>,
        traversing: bool,
        was_grounded: bool,
        dt: f32,
    ) -> (Vec3, Vec3, Option<f32>) {
        let Some(q) = query else {
            return (initial_delta, initial_delta, None);
        };
        let hh = self.current_half_height();
        let rad = self.capsule_radius;
        let hover_offset = f64::from(hh + rad + CAPSULE_SWEEP_HOVER_M);
        let mut origin = self.state.position + DVec3::Y * hover_offset;
        let mut remaining = initial_delta;
        let mut total_delta = Vec3::ZERO;
        let mut relevant_delta = Vec3::ZERO;
        let mut landing_toi: Option<f32> = None;

        for iter in 0..4 {
            if remaining.length_squared() < 1e-10 {
                break;
            }
            let Some(hit) = q.sweep_capsule(origin, hh, rad, remaining, Some(self.entity)) else {
                total_delta += remaining;
                relevant_delta += remaining;
                break;
            };
            let safe = if !hit.started_penetrating && hit.toi > 0.0 {
                remaining * (hit.toi - 0.001 / remaining.length()).clamp(0.0, 1.0)
            } else {
                Vec3::ZERO
            };

            // Optional ChaosMover-inspired horizontal push reaction impulse on dynamic bodies.
            if self.ground_reaction.enabled
                && !traversing
                && let Some(hit_entity) = hit.hit_entity
                && q.body_kind(hit_entity) == Some(BodyKind::Dynamic)
            {
                let push_dir = (-hit.normal).with_y(0.).normalize_or_zero();
                let approach_speed = (remaining / dt.max(1e-4)).dot(push_dir).max(0.0);
                if approach_speed > 0.05 && push_dir.length_squared() > 0.25 {
                    let desired_force =
                        self.ground_reaction.character_mass_kg * (approach_speed / dt.max(1e-4));
                    let clamped_force = desired_force.min(self.ground_reaction.radial_force_limit);
                    self.push_reaction(hit_entity, push_dir * (clamped_force * dt));
                }
            }

            // Airborne walkable landing mid-step: stop vertical descent cleanly and report `toi`
            // so `integrate` can refund `remaining_dt * (1.0 - toi)` into `WalkingMode`.
            if !was_grounded
                && !traversing
                && iter == 0
                && remaining.y < -1e-4
                && hit.toi > 0.05
                && hit.toi < 0.95
                && (hit.normal.y >= WALKABLE_FLOOR_NORMAL_Y
                    || hit.surface_normal.y >= WALKABLE_FLOOR_NORMAL_Y)
            {
                total_delta += safe;
                relevant_delta += safe;
                landing_toi = Some(hit.toi);
                break;
            }

            // 1. Walkable ramp deflection (`UGroundMovementUtils::ComputeDeflectedMoveOntoRamp`):
            // preserve horizontal direction projected onto the walkable ramp plane.
            let ramp_normal = if hit.normal.y >= WALKABLE_FLOOR_NORMAL_Y {
                Some(hit.normal)
            } else if hit.surface_normal.y >= WALKABLE_FLOOR_NORMAL_Y && hit.normal.y > 0.08 {
                Some(hit.surface_normal)
            } else {
                None
            };
            if was_grounded
                && !traversing
                && !hit.started_penetrating
                && hit.toi > 0.0
                && let Some(rn) = ramp_normal
            {
                total_delta += safe;
                relevant_delta += safe;
                origin += safe.as_dvec3();
                let rem = remaining - safe;
                let rem_h = rem.with_y(0.0);
                if rem_h.length_squared() > 1e-10 {
                    let ramp_y = -(rn.x * rem_h.x + rn.z * rem_h.z) / rn.y;
                    let mut deflected = Vec3::new(rem_h.x, ramp_y, rem_h.z);
                    if self.max_step_height > 0.01 && deflected.y > self.max_step_height {
                        deflected *= self.max_step_height / deflected.y;
                    }
                    remaining = deflected;
                    continue;
                }
                break;
            }

            // 2. Grounded auto step-up (`UGroundMovementUtils::TryMoveToStepUp`):
            // handles both vertical risers and rounded lower-hemisphere contacts on low curbs/stairs
            // where `0 < hit.normal.y < WALKABLE_FLOOR_NORMAL_Y` (or `hit.toi == 0.0`).
            let current_feet_y = origin.y - hover_offset;
            let upper_cyl_top_y = current_feet_y + f64::from(rad + 2.0 * hh);
            if was_grounded
                && !traversing
                && self.max_step_height > 0.01
                && hit.point.y > current_feet_y + 0.002
                && hit.point.y <= upper_cyl_top_y
            {
                let step_origin = origin + safe.as_dvec3();
                let rem_after_safe = remaining - safe;
                let horiz = rem_after_safe.with_y(0.0);
                if horiz.length_squared() > 1e-10 {
                    let max_step = self.max_step_height;
                    let lift = q
                        .sweep_capsule(step_origin, hh, rad, Vec3::Y * max_step, Some(self.entity))
                        .map_or(max_step, |up| (max_step * up.toi - 0.002).max(0.0));
                    if lift > 0.015 {
                        let lifted_origin = step_origin + DVec3::Y * f64::from(lift);
                        let mut step_fwd = match q.sweep_capsule(
                            lifted_origin,
                            hh,
                            rad,
                            horiz,
                            Some(self.entity),
                        ) {
                            None => horiz,
                            Some(fwd_hit) => {
                                let first = if fwd_hit.toi > 0.0 {
                                    horiz * (fwd_hit.toi - 0.001 / horiz.length()).clamp(0.0, 1.0)
                                } else {
                                    Vec3::ZERO
                                };
                                // Lifted lateral wall-slide (`GroundMovementUtils.cpp:200`) so diagonal
                                // stair climbing along a handrail or side wall still advances up the stairs.
                                let rem_fwd = horiz - first;
                                let wall_n = fwd_hit.normal.with_y(0.0).normalize_or_zero();
                                let slide_h = if wall_n.length_squared() > 0.25 {
                                    let inward = rem_fwd.dot(wall_n);
                                    if inward < 0.0 {
                                        rem_fwd - wall_n * inward
                                    } else {
                                        Vec3::ZERO
                                    }
                                } else {
                                    Vec3::ZERO
                                };
                                if slide_h.length_squared() > 1e-10
                                    && slide_h.dot(horiz) > 0.0
                                {
                                    let mid = lifted_origin + first.as_dvec3();
                                    let second = q
                                        .sweep_capsule(mid, hh, rad, slide_h, Some(self.entity))
                                        .map_or(slide_h, |h2| {
                                            if h2.toi > 0.0 {
                                                slide_h
                                                    * (h2.toi - 0.001 / slide_h.length())
                                                        .clamp(0.0, 1.0)
                                            } else {
                                                Vec3::ZERO
                                            }
                                        });
                                    first + second
                                } else {
                                    first
                                }
                            }
                        };
                        if step_fwd.length_squared() > 1e-8 {
                            let settled_top = lifted_origin + step_fwd.as_dvec3();
                            let drop_dist = lift + CAPSULE_SWEEP_HOVER_M + 0.02;
                            if let Some(down) = q.sweep_capsule(
                                settled_top,
                                hh,
                                rad,
                                -Vec3::Y * drop_dist,
                                Some(self.entity),
                            ) && let Some(tread) =
                                probe_walkable_tread(q, settled_top, &down, step_fwd, self.entity)
                            {
                                let tread_step = (tread.point.y - current_feet_y) as f32;
                                let center_bot_y = (settled_top.y - f64::from(hh))
                                    - f64::from(drop_dist * down.toi);
                                let new_feet_y =
                                    center_bot_y - f64::from(rad + SHAPE_CAST_TARGET_DIST_M);
                                let rise = (new_feet_y - current_feet_y) as f32;
                                if tread_step <= max_step + 0.015
                                    && rise >= -0.01
                                    && rise <= max_step + 0.01
                                {
                                    step_fwd.y = 0.0;
                                    let step_total =
                                        safe + Vec3::new(step_fwd.x, rise.max(0.0), step_fwd.z);
                                    let step_relevant = safe + step_fwd;
                                    total_delta += step_total;
                                    relevant_delta += step_relevant;
                                    origin += step_total.as_dvec3();
                                    remaining = Vec3::new(
                                        rem_after_safe.x - step_fwd.x,
                                        rem_after_safe.y.max(0.0),
                                        rem_after_safe.z - step_fwd.z,
                                    );
                                    continue;
                                }
                            }
                        }
                    }
                }
            }

            // 3. Surface slide (`UGroundMovementUtils::TryWalkToSlideAlongSurface`):
            // never push a grounded walker upward along an unwalkable barrier that rejected StepUp.
            total_delta += safe;
            relevant_delta += safe;
            origin += safe.as_dvec3();
            remaining -= safe;

            let slide_normal = if was_grounded
                && !traversing
                && hit.normal.y > 0.0
                && hit.normal.y < WALKABLE_FLOOR_NORMAL_Y
            {
                hit.normal
                    .with_y(0.0)
                    .try_normalize()
                    .unwrap_or(hit.normal)
            } else {
                hit.normal
            };

            let inward = remaining.dot(slide_normal);
            if inward >= -1e-6 || hit.started_penetrating {
                // Resting inside the shape-cast `target_distance` skin (`5 mm`) or embedded:
                // nudge both `origin` and `total_delta` clear so subsequent frames never trap.
                let nudge_dist = if hit.started_penetrating || safe.length_squared() < 1e-12 {
                    SHAPE_CAST_TARGET_DIST_M + 0.0005
                } else {
                    0.001
                };
                let nudge = slide_normal * nudge_dist;
                origin += nudge.as_dvec3();
                total_delta += nudge;
                if inward < -1e-6 {
                    remaining -= slide_normal * inward;
                }
                continue;
            }
            remaining -= slide_normal * inward;
            if traversing && hit.normal.y < WALKABLE_FLOOR_NORMAL_Y {
                self.cancel_traversal();
                break;
            }
        }
        (total_delta, relevant_delta, landing_toi)
    }

    /// UE6-modeled (`UFloorQueryUtils::FindFloor` + `TryMoveToAdjustHeightAboveFloor`) capsule
    /// floor sweep with adjacent-wall edge rejection and perch radius validation.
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
            let down = if was_grounded {
                self.max_step_height.max(0.22) + 0.02
            } else {
                0.04
            };
            if can_snap {
                let hh = self.current_half_height();
                let rad = self.capsule_radius;
                let origin =
                    self.state.position + DVec3::Y * f64::from(hh + rad + CAPSULE_SWEEP_HOVER_M);
                let sweep_dist = down + CAPSULE_SWEEP_HOVER_M + SHAPE_CAST_TARGET_DIST_M;
                let perch_rad = (rad * 0.60).clamp(0.08, rad);

                let mut resolved_floor: Option<(f64, Vec3, Option<EntityId>)> = None;

                if let Some(full_hit) =
                    q.sweep_capsule(origin, hh, rad, -Vec3::Y * sweep_dist, Some(self.entity))
                {
                    if (full_hit.started_penetrating || full_hit.toi == 0.0)
                        && let Some(pop) = q.support(self.state.position, 0.20, 0.02, self.entity)
                        && pop.point.y > self.state.position.y
                    {
                        // Depenetrate upward if a rising floor or spawn embedded the feet slightly.
                        resolved_floor = Some((pop.point.y, pop.normal, pop.hit_entity));
                    } else if let Some(tread) =
                        probe_walkable_tread(q, origin, &full_hit, Vec3::ZERO, self.entity)
                    {
                        let center_bot_y = (origin.y - f64::from(hh))
                            - f64::from(sweep_dist * full_hit.toi);
                        let floor_y =
                            center_bot_y - f64::from(rad + SHAPE_CAST_TARGET_DIST_M);
                        let horiz_dist_sq = ((full_hit.point.x - origin.x).powi(2)
                            + (full_hit.point.z - origin.z).powi(2))
                            as f32;
                        let valid_perch = if horiz_dist_sq <= perch_rad * perch_rad {
                            true
                        } else {
                            // Contact is near the outer capsule rim: accept if an inner perch sweep
                            // confirms a lower stair tread/road within `max_step_height` (straddling
                            // a step), otherwise reject so characters cleanly fall off tall cliffs.
                            let perch_dist =
                                self.max_step_height.max(0.22) + 0.08 + CAPSULE_SWEEP_HOVER_M;
                            q.sweep_capsule(
                                origin,
                                hh,
                                perch_rad,
                                -Vec3::Y * perch_dist,
                                Some(self.entity),
                            )
                            .and_then(|ph| {
                                probe_walkable_tread(q, origin, &ph, Vec3::ZERO, self.entity)
                            })
                            .is_some()
                        };
                        if valid_perch {
                            resolved_floor = Some((
                                floor_y,
                                tread.normal,
                                tread.hit_entity.or(full_hit.hit_entity),
                            ));
                        }
                    } else {
                        // Full-radius sweep grazed an adjacent vertical wall or unwalkable obstacle:
                        // retry with a slightly narrower capsule (`SWEEP_EDGE_REJECT_DISTANCE`).
                        let inner_rad = (rad - FLOOR_EDGE_REJECT_M).max(0.08);
                        if inner_rad < rad
                            && let Some(inner_hit) = q.sweep_capsule(
                                origin,
                                hh,
                                inner_rad,
                                -Vec3::Y * sweep_dist,
                                Some(self.entity),
                            )
                            && let Some(tread) =
                                probe_walkable_tread(q, origin, &inner_hit, Vec3::ZERO, self.entity)
                        {
                            let inner_bot_y = (origin.y - f64::from(hh))
                                - f64::from(sweep_dist * inner_hit.toi);
                            let floor_y =
                                inner_bot_y - f64::from(inner_rad + SHAPE_CAST_TARGET_DIST_M);
                            resolved_floor = Some((
                                floor_y,
                                tread.normal,
                                tread.hit_entity.or(inner_hit.hit_entity),
                            ));
                        }
                    }
                }

                if let Some((floor_y, normal, support_entity)) = resolved_floor {
                    let prev_y = self.state.position.y;
                    self.state.position.y = floor_y;
                    self.state.grounded = true;
                    self.state.ground_normal = normal;
                    self.state.support = support_entity;
                    self.blackboard.last_floor = FloorCheckResult {
                        blocking_hit: true,
                        walkable_floor: true,
                        floor_dist: (prev_y - floor_y).max(0.0) as f32,
                        hit_normal: normal,
                        surface_normal: normal,
                        hit_point: DVec3::new(self.state.position.x, floor_y, self.state.position.z),
                        support_entity,
                    };
                    // Optional ChaosMover-inspired downward gravitational reaction on dynamic floors.
                    if self.ground_reaction.enabled
                        && let Some(sup) = support_entity
                        && q.body_kind(sup) == Some(BodyKind::Dynamic)
                    {
                        let weight = self.ground_reaction.character_mass_kg
                            * self.falling.gravity.abs()
                            * self.ground_reaction.fractional_ground_reaction.clamp(0.0, 1.0);
                        let impulse = (-normal * (weight * dt))
                            .clamp_length_max(self.ground_reaction.radial_force_limit * dt);
                        self.push_reaction(sup, impulse);
                    }
                    if let Some(kick) = support_entity.and_then(|e| q.surface_impulse(e))
                        && kick.y > 0.
                    {
                        self.state.velocity.y = 0.;
                        self.state.velocity += kick;
                        self.state.support = None;
                        self.state.grounded = false;
                        self.blackboard.relative_base = None;
                        self.enter_mode(ModeId::FALLING);
                        self.state.jumps = 1;
                        self.events.jump = 1;
                    }
                } else {
                    self.blackboard.last_floor = FloorCheckResult::default();
                }
            } else {
                self.blackboard.last_floor = FloorCheckResult::default();
            }
        } else if can_snap && self.state.position.y <= 0. {
            self.state.position.y = 0.;
            self.state.grounded = true;
            self.state.ground_normal = Vec3::Y;
            self.blackboard.last_floor = FloorCheckResult {
                blocking_hit: true,
                walkable_floor: true,
                floor_dist: 0.0,
                hit_normal: Vec3::Y,
                surface_normal: Vec3::Y,
                hit_point: self.state.position,
                support_entity: None,
            };
        } else {
            self.blackboard.last_floor = FloorCheckResult::default();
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

    #[test]
    fn slow_and_diagonal_walkers_climb_and_descend_narrow_tread_staircase_without_sticking() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut world = QueryWorld::default();
        let mut input = PhysicsInputBuffer::default();
        // Ground floor at y = 0.0
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(100, 1),
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([25.0, 0.25, 25.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        // 8-step narrow-tread staircase: tread depth 0.26 m (< capsule_radius 0.34 m!), riser 0.18 m.
        let step_count = 8usize;
        let tread = 0.26f64;
        let riser = 0.18f64;
        let start_x = 1.0f64;
        for s in 0..step_count {
            let top_y = (s + 1) as f64 * riser;
            let x0 = start_x + s as f64 * tread;
            // Extend top landing for 3.0 m so character can turn around and walk back down.
            let width = if s + 1 == step_count { 3.0 } else { tread };
            input.spawn_bodies.push(PhysicsBodySpawn {
                entity: EntityId::new(101 + s as u32, 1),
                position: DVec3::new(x0 + width * 0.5, top_y * 0.5, 0.0),
                rotation: Quat::IDENTITY,
                kind: BodyKind::Static,
                shape: PhysicsShape::cuboid([(width * 0.5) as f32, (top_y * 0.5) as f32, 8.0]),
                mass: 0.0,
                friction: 0.8,
                restitution: 0.0,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            });
        }
        // Unclimbable 0.38 m barrier (> max_step_height 0.28 m) at the far end of the top landing
        let top_y = step_count as f64 * riser;
        let barrier_x = start_x + (step_count - 1) as f64 * tread + 2.6;
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(130, 1),
            position: DVec3::new(barrier_x + 0.25, top_y + 0.19, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([0.25, 0.19, 8.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&input, 1);
        let view = world.view();

        // Test both slow pedestrian speed (0.96 m/s, which previously froze in the 5 mm target_distance
        // band on 0.161 m curbs!) and diagonal 22-degree approach angle.
        for (speed, z_bias) in [(0.96f32, 0.0f32), (1.17f32, 0.40f32), (3.2f32, -0.25f32)] {
            let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
            mover.capsule_radius = 0.34;
            mover.capsule_half_height = 0.45;
            mover.max_step_height = 0.28;
            mover.set_speeds(speed, speed * 1.4);
            let dir = Vec3::new(1.0, 0.0, z_bias).normalize();
            let mut clock = EngineClock::default();

            // Ascend all 8 steps up onto the top landing (`y = 1.44 m`).
            for frame in 0..420 {
                mover.simulate_frame(
                    &MoverInputCmd {
                        move_intent: dir,
                        look_dir: dir,
                        ..Default::default()
                    },
                    Some(&view),
                    clock.advance(FrameInput::BENCHMARK).steps,
                );
                assert!(
                    mover.state.grounded,
                    "lost grounded while ascending stairs at speed={speed} frame={frame} pos={:?}",
                    mover.state.position
                );
            }
            assert!(
                (mover.state.position.y - top_y).abs() < 0.02,
                "expected top landing y={top_y} at speed={speed}, got pos={:?}",
                mover.state.position
            );
            assert!(
                mover.state.position.x < barrier_x - 0.25,
                "must NOT climb the 0.38 m > max_step_height barrier (x={}, barrier_x={barrier_x})",
                mover.state.position.x
            );

            // Walk back DOWN all 8 steps to y = 0.0 while remaining grounded on every step.
            let back_dir = Vec3::new(-1.0, 0.0, -z_bias * 0.5).normalize();
            for frame in 0..420 {
                mover.simulate_frame(
                    &MoverInputCmd {
                        move_intent: back_dir,
                        look_dir: back_dir,
                        ..Default::default()
                    },
                    Some(&view),
                    clock.advance(FrameInput::BENCHMARK).steps,
                );
                assert!(
                    mover.state.grounded,
                    "lost grounded while descending stairs at speed={speed} frame={frame} pos={:?}",
                    mover.state.position
                );
                if mover.state.position.x < 0.1 {
                    break;
                }
            }
            assert!(
                mover.state.position.x < 0.25 && mover.state.position.y.abs() < 0.02,
                "expected clean descent back to ground floor at speed={speed}, got pos={:?}",
                mover.state.position
            );
        }
    }

    #[test]
    fn unwalkable_steep_slope_is_rejected_and_cliff_edge_drops_past_perch() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut world = QueryWorld::default();
        let mut input = PhysicsInputBuffer::default();
        // Elevated 2.5 m cliff platform ending at x = 2.0 m (spanning x in [-4.0, 2.0])
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(200, 1),
            position: DVec3::new(-1.0, 1.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([3.0, 1.25, 4.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        // Steep 65-degree unwalkable ramp leaning against x = -2.2 m on top of the platform
        let slope_angle = 65.0f32.to_radians();
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(201, 1),
            position: DVec3::new(-2.8, 2.5 + 0.6, 0.0),
            rotation: Quat::from_rotation_z(-slope_angle),
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([2.0, 0.12, 3.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        // Lower abyss floor at y = 0.0
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(202, 1),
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
        world.sync_inputs(&input, 1);
        let view = world.view();

        let mut mover =
            MoverComponent::new(EntityId::new(1, 1), DVec3::new(-0.5, 2.5, 0.0), Quat::IDENTITY);
        mover.capsule_radius = 0.34;
        mover.capsule_half_height = 0.45;
        mover.max_step_height = 0.28;
        mover.set_speeds(2.2, 3.0);
        let mut clock = EngineClock::default();

        // 1. Walk -X into the 65-degree steep slope: must NOT scale it above platform height + 0.05 m.
        for _ in 0..120 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: -Vec3::X,
                    look_dir: -Vec3::X,
                    ..Default::default()
                },
                Some(&view),
                clock.advance(FrameInput::BENCHMARK).steps,
            );
        }
        assert!(
            mover.state.position.y < 2.58,
            "walker must not climb 65-deg unwalkable slope (pos={:?})",
            mover.state.position
        );

        // 2. Walk +X off the 2.5 m cliff edge at x = 2.0 m: must detach past perch radius and land on y = 0.0.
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
            mover.state.position.x > 2.5 && mover.state.position.y.abs() < 0.03 && mover.state.grounded,
            "walker should drop off the 2.5 m cliff and land on y = 0.0, got pos={:?}",
            mover.state.position
        );
    }

    #[test]
    fn pluggable_transition_and_remaining_ms_refund_advance_new_mode_same_tick() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        // 1. Mid-tick landing refund: airborne falling character touches floor at ~40% of FIXED_DT
        //    and spends the remaining ~60% of the same fixed tick advancing in WALKING mode.
        let mut world = QueryWorld::default();
        let mut phys_in = PhysicsInputBuffer::default();
        phys_in.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(300, 1),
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
        world.sync_inputs(&phys_in, 1);
        let view = world.view();

        let mut mover =
            MoverComponent::new(EntityId::new(1, 1), DVec3::new(0.0, 0.04, 0.0), Quat::IDENTITY);
        mover.state.grounded = false;
        mover.state.active_mode = ModeId::FALLING;
        mover.state.velocity = Vec3::new(0.0, -6.0, 0.0);
        mover.set_speeds(6.0, 8.0);
        mover.walking.accel = 200.0;
        let mut clock = EngineClock::default();

        mover.simulate_frame(
            &MoverInputCmd {
                move_intent: Vec3::X,
                ..Default::default()
            },
            Some(&view),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert!(mover.state.grounded, "should land on the floor");
        assert_eq!(mover.state.active_mode, ModeId::WALKING);
        assert!(mover.events.landed);
        assert_eq!(mover.steps().len(), 1, "one fixed step yields one StepReport");
        assert!(
            mover.state.position.x > 0.015,
            "refunded slice should advance horizontally in WALKING same tick, got x={}",
            mover.state.position.x
        );

        // 2. Pluggable MovementTransition into a custom mode with blackboard trigger & on_trigger.
        const FLYING: ModeId = ModeId::from_name("flying");
        struct SimpleFlyMode;
        impl MovementMode for SimpleFlyMode {
            fn generate_move(
                &self,
                input: &MoverInputCmd,
                _state: &MoverSyncState,
                _ctx: MoveContext,
            ) -> ProposedMove {
                ProposedMove {
                    linear_velocity: input.move_intent * 6.0,
                    delta_yaw: 0.0,
                }
            }
            fn evaluate_transition(
                &self,
                _input: &MoverInputCmd,
                _state: &MoverSyncState,
            ) -> Option<ModeId> {
                None
            }
        }
        struct BoostFlyTransition;
        impl MovementTransition for BoostFlyTransition {
            fn evaluate(
                &self,
                _input: &MoverInputCmd,
                _state: &MoverSyncState,
                blackboard: &SimBlackboard,
                _dt: f32,
            ) -> TransitionEvalResult {
                if blackboard.get_scalar("boost").unwrap_or(0.0) > 0.5 {
                    TransitionEvalResult::to(FLYING, true)
                } else {
                    TransitionEvalResult::NONE
                }
            }

            fn on_trigger(&self, state: &mut MoverSyncState, blackboard: &mut SimBlackboard) {
                state.grounded = false;
                blackboard.set_scalar("boost_triggered", 1.0);
            }
        }

        mover.register_mode(FLYING, Arc::new(SimpleFlyMode));
        mover.add_mode_transition(ModeId::WALKING, Arc::new(BoostFlyTransition));
        mover.blackboard.set_scalar("boost", 1.0);
        mover.simulate_frame(
            &MoverInputCmd {
                move_intent: Vec3::Y,
                ..Default::default()
            },
            Some(&view),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert_eq!(mover.state.active_mode, FLYING);
        assert_eq!(mover.blackboard.get_scalar("boost_triggered"), Some(1.0));
    }

    #[test]
    fn instant_effects_modifiers_stance_and_hierarchical_gameplay_tag_cancellation() {
        use crate::{JumpImpulseEffect, KnockbackImpulseEffect, StanceModifier};

        let mut reg = engine_core::GameplayTagRegistry::new();
        let stance_parent = reg.register("Movement.Stance");
        let crouch_tag = reg.register("Movement.Stance.Crouch");
        let hit_tag = reg.register("Combat.HitReact");

        let mut mover = MoverComponent::new(EntityId::new(2, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.set_speeds(6.0, 8.0);
        mover.walking.accel = 200.0;
        let mut clock = EngineClock::default();

        // Mount crouch stance modifier + verify capsule height, speed scaling, and active tag.
        let handle = mover.add_modifier(Box::new(StanceModifier::crouch(0.28, 0.5, crouch_tag)));
        mover.blackboard.set_scalar("stamina", 42.0);
        for _ in 0..10 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::X,
                    ..Default::default()
                },
                None,
                clock.advance(FrameInput::BENCHMARK).steps,
            );
        }
        assert!((mover.current_half_height() - 0.28).abs() < 1e-5);
        assert!((mover.blackboard.speed_scale - 0.5).abs() < 1e-5);
        assert!(mover.blackboard.active_tags.has_exact(crouch_tag));
        assert!(
            (mover.state.velocity.x - 3.0).abs() < 0.2,
            "crouch speed_scale=0.5 should cap speed near 3.0 m/s, got {}",
            mover.state.velocity.x
        );

        let cp = mover.checkpoint();
        // Hierarchical cancellation by parent tag "Movement.Stance" cancels "Movement.Stance.Crouch".
        assert_eq!(mover.cancel_modifiers_by_tag(hit_tag, &reg), 0);
        assert_eq!(mover.cancel_modifiers_by_tag(stance_parent, &reg), 1);
        assert!(!mover.cancel_modifier(handle));
        assert!((mover.current_half_height() - mover.capsule_half_height).abs() < 1e-5);

        // Queue instant effects (knockback + jump) and apply on next step.
        mover.queue_instant_effect(Box::new(KnockbackImpulseEffect {
            impulse_velocity: Vec3::new(-4.0, 0.0, 0.0),
            override_existing: true,
        }));
        mover.queue_instant_effect(Box::new(JumpImpulseEffect { upward_speed: 7.5 }));
        mover.simulate_frame(
            &MoverInputCmd::default(),
            None,
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert_eq!(mover.state.active_mode, ModeId::FALLING);
        assert!(mover.state.position.y > 0.05);

        // Atomic rollback restores modifier, capsule height, blackboard tags, and scalars.
        mover.restore(&cp);
        assert!((mover.current_half_height() - 0.28).abs() < 1e-5);
        assert!(mover.blackboard.active_tags.has_exact(crouch_tag));
        assert_eq!(mover.blackboard.get_scalar("stamina"), Some(42.0));
    }

    #[test]
    fn departing_moving_platform_inherits_tangential_velocity_on_jump_and_walkoff() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let platform_id = EntityId::new(400, 1);
        let speed_x = 6.0f32;
        let dt = engine_core::time::FIXED_DT;

        let setup_mover_on_platform = || {
            let mut world = QueryWorld::default();
            let mut phys_in = PhysicsInputBuffer::default();
            phys_in.spawn_bodies.push(PhysicsBodySpawn {
                entity: platform_id,
                position: DVec3::new(0.0, -0.25, 0.0),
                rotation: Quat::IDENTITY,
                kind: BodyKind::Kinematic,
                shape: PhysicsShape::cuboid([1.5, 0.25, 2.0]),
                mass: 0.0,
                friction: 0.8,
                restitution: 0.0,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            });
            world.sync_inputs(&phys_in, 1);
            let mut mover =
                MoverComponent::new(EntityId::new(3, 1), DVec3::new(0.0, 0.0, 0.0), Quat::IDENTITY);
            mover.inherit_moving_base_velocity = true;
            mover.falling.air_control = 0.0;
            let mut clock = EngineClock::default();
            let mut plat_x = 0.0f64;
            // Ride platform for 6 ticks to establish support & relative_base velocity.
            for _ in 0..6 {
                plat_x += f64::from(speed_x * dt);
                let mut step_in = PhysicsInputBuffer::default();
                step_in
                    .pose_targets
                    .push((platform_id, DVec3::new(plat_x, -0.25, 0.0), Quat::IDENTITY));
                world.sync_inputs(&step_in, 1);
                let view = world.view();
                mover.simulate_frame(
                    &MoverInputCmd::default(),
                    Some(&view),
                    clock.advance(FrameInput::BENCHMARK).steps,
                );
            }
            assert_eq!(mover.state.support, Some(platform_id));
            (world, mover, clock, plat_x)
        };

        // Case 1: Jump straight up off the moving platform -> must inherit +6 m/s along X!
        let (mut world, mut mover, mut clock, mut plat_x) = setup_mover_on_platform();
        plat_x += f64::from(speed_x * dt);
        let mut step_in = PhysicsInputBuffer::default();
        step_in
            .pose_targets
            .push((platform_id, DVec3::new(plat_x, -0.25, 0.0), Quat::IDENTITY));
        world.sync_inputs(&step_in, 1);
        let view = world.view();
        mover.simulate_frame(
            &MoverInputCmd {
                jump_pressed: true,
                ..Default::default()
            },
            Some(&view),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert!(!mover.state.grounded);
        assert!(
            (mover.state.velocity.x - speed_x).abs() < 0.35,
            "jump off moving platform must inherit tangential +6 m/s, got vx={}",
            mover.state.velocity.x
        );

        // Case 2: Walk off the side edge (+Z) of the moving platform -> must inherit +6 m/s X!
        let (mut world, mut mover, mut clock, mut plat_x) = setup_mover_on_platform();
        mover.set_speeds(5.0, 5.0);
        mover.walking.accel = 200.0;
        let mut walked_off_vx = None;
        for _ in 0..60 {
            plat_x += f64::from(speed_x * dt);
            let mut step_in = PhysicsInputBuffer::default();
            step_in
                .pose_targets
                .push((platform_id, DVec3::new(plat_x, -0.25, 0.0), Quat::IDENTITY));
            world.sync_inputs(&step_in, 1);
            let view = world.view();
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::Z,
                    ..Default::default()
                },
                Some(&view),
                clock.advance(FrameInput::BENCHMARK).steps,
            );
            if !mover.state.grounded {
                walked_off_vx = Some(mover.state.velocity.x);
                break;
            }
        }
        let vx = walked_off_vx.expect("walker should walk off the +Z edge of platform");
        assert!(
            (vx - speed_x).abs() < 0.5,
            "walk-off from moving platform must inherit tangential +6 m/s, got vx={vx}"
        );
    }

    #[test]
    fn ground_reaction_emits_clamped_impulses_on_dynamic_support_and_push() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let floor_id = EntityId::new(500, 1);
        let crate_id = EntityId::new(501, 1);
        let mut world = QueryWorld::default();
        let mut phys_in = PhysicsInputBuffer::default();
        phys_in.spawn_bodies.push(PhysicsBodySpawn {
            entity: floor_id,
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Dynamic,
            shape: PhysicsShape::cuboid([8.0, 0.25, 8.0]),
            mass: 500.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        phys_in.spawn_bodies.push(PhysicsBodySpawn {
            entity: crate_id,
            position: DVec3::new(0.85, 0.6, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Dynamic,
            shape: PhysicsShape::cuboid([0.45, 0.6, 0.8]),
            mass: 40.0,
            friction: 0.5,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&phys_in, 1);
        let view = world.view();

        let mut mover = MoverComponent::new(EntityId::new(4, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.ground_reaction = GroundReactionConfig {
            enabled: true,
            character_mass_kg: 80.0,
            fractional_ground_reaction: 0.5,
            radial_force_limit: 500.0,
        };
        mover.set_speeds(5.0, 6.0);
        mover.walking.accel = 200.0;
        let mut clock = EngineClock::default();

        let mut saw_floor_weight = false;
        let mut saw_crate_push = false;
        let max_impulse =
            mover.ground_reaction.radial_force_limit * engine_core::time::FIXED_DT + 1e-4;
        for _ in 0..8 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::X,
                    ..Default::default()
                },
                Some(&view),
                clock.advance(FrameInput::BENCHMARK).steps,
            );
            for (ent, imp) in mover.drain_reactions() {
                assert!(
                    imp.length() <= max_impulse,
                    "reaction impulse {} exceeded clamp {max_impulse}",
                    imp.length()
                );
                if ent == floor_id && imp.y < -0.5 {
                    saw_floor_weight = true;
                }
                if ent == crate_id && imp.x > 0.1 {
                    saw_crate_push = true;
                }
            }
        }
        assert!(
            saw_floor_weight,
            "expected downward weight impulse on dynamic floor"
        );
        assert!(
            saw_crate_push,
            "expected horizontal push impulse on dynamic crate"
        );
    }

    #[test]
    fn trajectory_history_mode_prediction_wall_deflection_and_stop_pivot_analysis() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut mover = MoverComponent::new(EntityId::new(5, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.set_speeds(4.0, 6.0);
        mover.walking.accel = 12.0;
        let mut clock = EngineClock::default();

        // 1. Walk steadily +Z for 45 ticks (0.75 s) to populate past_points [-0.6, -0.4, -0.2].
        let mut last_pred = TrajectoryPrediction::default();
        for _ in 0..45 {
            last_pred = mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::Z,
                    ..Default::default()
                },
                None,
                clock.advance(FrameInput::BENCHMARK).steps,
            );
        }
        assert_eq!(mover.trajectory_history.len(), 45);
        assert!(last_pred.past_points[0].local_offset.z < last_pred.past_points[1].local_offset.z);
        assert!(last_pred.past_points[1].local_offset.z < last_pred.past_points[2].local_offset.z);
        assert!(last_pred.past_points[2].local_offset.z < -0.5);
        assert!(!last_pred.analysis.is_stopping);
        assert!(!last_pred.analysis.is_pivoting);

        // Checkpoint & rollback verifies TrajectoryHistory restores cleanly.
        let cp = mover.checkpoint();
        for _ in 0..5 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::Z,
                    ..Default::default()
                },
                None,
                clock.advance(FrameInput::BENCHMARK).steps,
            );
        }
        assert_eq!(mover.trajectory_history.len(), 50);
        mover.restore(&cp);
        assert_eq!(mover.trajectory_history.len(), 45);

        // 2. Stopping analysis when move_intent drops to zero.
        let stop_pred = mover.predict_with_query(&MoverInputCmd::default(), None);
        assert!(stop_pred.analysis.is_stopping);
        assert!(stop_pred.analysis.time_to_stop_s > 0.0);
        assert!(stop_pred.analysis.projected_stop_offset.z > 0.1);

        // 3. Pivot analysis (> 110 deg reversal).
        let pivot_pred = mover.predict_with_query(
            &MoverInputCmd {
                move_intent: -Vec3::Z,
                ..Default::default()
            },
            None,
        );
        assert!(pivot_pred.analysis.is_pivoting);
        assert!(pivot_pred.analysis.pivot_angle_rad.abs() > 110.0f32.to_radians());

        // 4. Optional wall-deflection look-ahead against an angled wall ahead.
        let mut world = QueryWorld::default();
        let mut phys_in = PhysicsInputBuffer::default();
        phys_in.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(600, 1),
            position: mover.state.position + DVec3::new(0.0, 1.0, 0.9),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([4.0, 2.0, 0.1]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&phys_in, 1);
        let view = world.view();
        mover.predict_wall_deflection = true;
        let wall_pred = mover.predict_with_query(
            &MoverInputCmd {
                move_intent: Vec3::new(0.6, 0.0, 0.8).normalize(),
                ..Default::default()
            },
            Some(&view),
        );
        assert!(
            wall_pred.analysis.wall_deflected,
            "expected future trajectory look-ahead to detect and deflect along the wall"
        );
        assert!(
            wall_pred.points[2].local_offset.z < 1.1,
            "deflected future point should not penetrate deep past the wall: {:?}",
            wall_pred.points[2].local_offset
        );
    }
}
