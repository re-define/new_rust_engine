mod ground;
mod playback;
mod policy;
mod simulation;
mod state;
mod step;
mod sweep;
#[cfg(test)]
mod tests;

use crate::layered::LayeredMove;
use crate::modes::{FallingMode, ModeId, MovementMode, SlidingMode, TraversalMode, WalkingMode};
use crate::modifiers::{
    ActiveModifier, InstantMovementEffect, ModifierHandle, MovementModifier, SimBlackboard,
};
use crate::trajectory::TrajectoryHistory;
use crate::transitions::MovementTransition;
use engine_core::motion::MotionProgram;
pub use engine_core::motion::{RootMotionDelta, TrajectoryPoint, TrajectoryPrediction};
use engine_core::{EntityId, GameplayTag, GameplayTagRegistry};
use engine_physics::PhysicsSceneQuery;
use glam::{DVec3, Quat, Vec3};
pub use playback::{MoverCheckpoint, StepReport};
pub use policy::{
    ControlPlan, ControlStep, Launch, MovementPolicy, SnapshotPolicy, VelocityOverride,
};
pub use simulation::{GraphMove, GraphStep, MotionSources, ResolvedStep, StepGraph};
use state::add_opt_root_motion;
pub use state::{
    ActionButtons, GroundReactionConfig, MovementEvents, MoverInputCmd, MoverSyncState,
    ProposedMove,
};
pub(crate) use state::{slerp_yaw_toward, yaw_of};
use std::collections::HashMap;
use std::sync::Arc;

/// Minimum surface normal Y component considered walkable (~49.5 deg max slope).
pub(crate) const WALKABLE_FLOOR_NORMAL_Y: f32 = 0.65;

const BTN_JUMP: u8 = 1 << 0;
const BTN_VAULT: u8 = 1 << 1;
const BTN_SLIDE: u8 = 1 << 2;

#[derive(Clone, Default)]
struct MovementFrame {
    player: playback::Player,
    reports: playback::ReportStorage,
    last_step: u64,
    previous: Option<(DVec3, Quat)>,
    pending_teleport: bool,
    prediction: TrajectoryPrediction,
    last_buttons: u8,
    pending_buttons: u8,
    pending_actions: u32,
    pending_root: Option<RootMotionDelta>,
}

impl MovementFrame {
    fn latch_frame_inputs(&mut self, input: &MoverInputCmd) {
        if let Some(command) = input.animation {
            self.player.pending = Some(command);
        }
        let buttons = (u8::from(input.jump_pressed) * BTN_JUMP)
            | (u8::from(input.vault_pressed) * BTN_VAULT)
            | (u8::from(input.slide_pressed) * BTN_SLIDE);
        self.pending_buttons |= buttons & !self.last_buttons;
        self.last_buttons = buttons;
        self.pending_actions |= input.actions.pressed;
        if let Some(delta) = input.warped_root_motion {
            add_opt_root_motion(&mut self.pending_root, delta);
        }
    }

    fn take_step_buttons(&mut self, cmd: &mut MoverInputCmd) {
        cmd.jump_pressed = self.pending_buttons & BTN_JUMP != 0;
        cmd.vault_pressed = self.pending_buttons & BTN_VAULT != 0;
        cmd.slide_pressed = self.pending_buttons & BTN_SLIDE != 0;
        cmd.actions.pressed = std::mem::take(&mut self.pending_actions);
        self.pending_buttons = 0;
    }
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
    policy: Option<Box<dyn MovementPolicy>>,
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
            policy: None,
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
        self.cancel_modifiers_where(|m| m.handle == handle) > 0
    }

    fn retire_modifiers(
        &mut self,
        mut retire: impl FnMut(&mut ActiveModifier, &MoverSyncState) -> bool,
    ) -> usize {
        let before = self.modifiers.len();
        self.modifiers.retain_mut(|active| {
            if !retire(active, &self.state) {
                return true;
            }
            active
                .modifier
                .on_end(&mut self.state, &mut self.blackboard);
            false
        });
        before - self.modifiers.len()
    }

    fn cancel_modifiers_where(
        &mut self,
        mut predicate: impl FnMut(&ActiveModifier) -> bool,
    ) -> usize {
        let removed = self.retire_modifiers(|active, _| predicate(active));
        if removed > 0 {
            self.refresh_modifier_blackboard();
        }
        removed
    }

    /// Hierarchically cancel every active modifier matching `tag` in `registry`
    /// (e.g. cancelling `"Movement.Stance"` cancels `"Movement.Stance.Crouch"`).
    pub fn cancel_modifiers_by_tag(
        &mut self,
        tag: GameplayTag,
        registry: &GameplayTagRegistry,
    ) -> usize {
        self.cancel_modifiers_where(|m| m.matches_tag_hierarchical(tag, registry))
    }

    /// Cancel every active modifier carrying the exact `GameplayTag` without requiring a registry lookup.
    pub fn cancel_modifiers_by_exact_tag(&mut self, tag: GameplayTag) -> usize {
        self.cancel_modifiers_where(|m| m.matches_exact_tag(tag))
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
        self.retire_modifiers(|active, state| active.modifier.tick(state, dt));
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
        self.frame.latch_frame_inputs(input);
        let steps =
            (plan.count as u64).min(plan.last_step.saturating_sub(self.frame.last_step)) as u32;
        if steps == 0 {
            return self.frame.prediction;
        }

        let mut base_cmd = *input;
        base_cmd.warped_root_motion = self.frame.pending_root.take().map(|mut root| {
            root.translation /= steps as f32;
            root.yaw_delta /= steps as f32;
            root
        });
        let total_steps = steps as usize;
        let has_graph = sources.graph.is_some();
        for (step_pos, (index, step_id)) in plan
            .ids()
            .enumerate()
            .skip((plan.count - steps) as usize)
            .enumerate()
        {
            self.frame.last_step = step_id;
            let mut cmd = base_cmd;
            self.frame.take_step_buttons(&mut cmd);
            self.frame.previous = Some((self.state.position, self.state.orientation));
            let substep = query.map(|q| engine_physics::SubstepQuery::new(q, index as u32));
            let want_prediction = has_graph || step_pos + 1 == total_steps;
            let accumulated = has_graph.then(|| std::mem::take(&mut self.events));
            if let Some(pred) = self.integrate(
                &mut cmd,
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

    /// Discard simulation history on wake. A pending transform still needs
    /// publication to the world and physics even if a step never runs.
    pub fn reset_frame(&mut self) {
        self.events = MovementEvents::default();
        self.frame = MovementFrame {
            pending_teleport: self.frame.pending_teleport,
            ..MovementFrame::default()
        };
        self.pending_reactions.clear();
    }

    pub fn display_pose(&self, alpha: f32) -> Option<(DVec3, Quat)> {
        let (pos, rot) = self.frame.previous?;
        Some((
            pos.lerp(self.state.position, alpha as f64),
            rot.slerp(self.state.orientation, alpha),
        ))
    }

    /// True until the host has synchronized this discontinuity to its other
    /// representations. Independent of fixed steps and animation cadence.
    pub fn has_pending_teleport(&self) -> bool {
        self.frame.pending_teleport
    }

    /// Consume the final transform once, including while simulation is paused.
    pub fn take_teleport(&mut self) -> Option<DVec3> {
        std::mem::take(&mut self.frame.pending_teleport).then_some(self.state.position)
    }

    /// Move immediately. Multiple changes before the host commits collapse to
    /// the final pose. No displacement from the previous pose is interpolated.
    pub fn teleport(&mut self, feet: DVec3) {
        self.reset_frame();
        self.frame.pending_teleport = true;
        if let Some(policy) = &mut self.policy {
            policy.teleport();
        }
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
