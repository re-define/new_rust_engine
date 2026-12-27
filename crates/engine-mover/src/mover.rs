mod playback;
mod simulation;
mod step;
mod sweep;
#[cfg(test)]
mod tests;
use crate::TraversalPath;
use crate::layered::{LayeredMove, MixMode};
use crate::modes::{
    FallingMode, ModeId, MovementMode, SlidingMode, TraversalMode, WalkingMode,
};
use crate::modifiers::{
    ActiveModifier, InstantMovementEffect, ModifierHandle, MovementModifier, SimBlackboard,
};
use crate::trajectory::TrajectoryHistory;
use crate::transitions::MovementTransition;
use engine_core::{EntityId, GameplayTag, GameplayTagRegistry};
use engine_core::motion::{MotionCommand, MotionProgram};
pub use engine_core::motion::{RootMotionDelta, TrajectoryPoint, TrajectoryPrediction};
use engine_physics::PhysicsSceneQuery;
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
            let total_steps = steps as usize;
            for (step_pos, (index, step_id)) in plan
                .ids()
                .enumerate()
                .skip((plan.count - steps) as usize)
                .enumerate()
            {
                self.frame.last_step = step_id;
                cmd.jump_pressed = self.frame.pending_buttons & 1 != 0;
                cmd.vault_pressed = self.frame.pending_buttons & 2 != 0;
                cmd.slide_pressed = self.frame.pending_buttons & 4 != 0;
                self.frame.pending_buttons = 0;
                self.frame.previous = Some((self.state.position, self.state.orientation));
                let substep = query.map(|q| engine_physics::SubstepQuery::new(q, index as u32));
                let has_graph = sources.graph.is_some();
                let want_prediction = has_graph || step_pos + 1 == total_steps;
                let accumulated = has_graph.then(|| std::mem::take(&mut self.events));
                if let Some(pred) = self.integrate(
                    &cmd,
                    substep.as_ref().map(|q| q as &dyn PhysicsSceneQuery),
                    &mut sources,
                    engine_core::time::FIXED_DT,
                    want_prediction,
                ) {
                    self.frame.prediction = pred;
                }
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
}

