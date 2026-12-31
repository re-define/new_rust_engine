//! Pure-CPU agent behavior, fixed-step animation handshake, scene query, and frame-timing contracts.

use crate::PlayerInput;
use engine_core::EntityId;
use engine_core::time::FrameTime;
pub use engine_core::time::QueryStamp;
use engine_mover::{MoverComponent, MoverSyncState};
use engine_physics::{PhysicsStamp, QueryWorld};
use engine_uaf::{MotionBank, UafInstance, WarpTarget};
use glam::{DVec3, Quat};
use std::collections::HashMap;
use std::sync::Arc;

/// Scene construction bundle. The runtime stores each component in the World.
pub struct NpcAgent {
    pub entity: EntityId,
    pub mover: MoverComponent,
    pub uaf: UafInstance,
    pub mesh_root_rot: Quat,
    pub behavior: Box<dyn AgentBehavior>,
    pub warp_targets: Vec<WarpTarget>,
}

/// Scene intent and visual attachment configuration. Mover and UAF state
/// live in their own typed World columns and have independent change ticks.
pub struct AgentController {
    pub behavior: Box<dyn AgentBehavior>,
    pub mesh_root_rot: Quat,
    pub warp_targets: Vec<WarpTarget>,
    /// Exponentially smoothed vertical floor offset for `FootIkTrait` so crossing a sharp
    /// curb or stair edge never snaps the character hip in a single frame.
    pub(crate) smoothed_ground_offset: f32,
}

pub struct AgentView<'a> {
    pub entity: EntityId,
    pub mover: &'a MoverComponent,
    pub uaf: &'a UafInstance,
}

/// Atomic opt-in rollback checkpoint uniting a character's `MoverComponent` (including
/// `SimBlackboard`, `TrajectoryHistory`, `MovementModifier`s, `LayeredMove`s, and pending effects)
/// with its `UafInstance` (graph node state, pose history, and dual fixed-step endpoints).
/// Validates compatibility before mutating either component so rollback is strictly all-or-nothing.
#[derive(Clone)]
pub struct MoverUafCheckpoint {
    mover: engine_mover::MoverCheckpoint,
    animation: UafInstance,
    step_id: Option<u64>,
    source_matches: bool,
}

impl AgentView<'_> {
    pub fn checkpoint(&self) -> MoverUafCheckpoint {
        let step_id = self.mover.last_step_id();
        let accepted = self.uaf.simulation().and_then(|s| s.latest());
        // A freshly enabled graph may not have accepted a step yet. An
        // external teleport clears the mover clock immediately and carries
        // the matching UAF reset in the pending publication to the host.
        let aligned = self.mover.has_pending_teleport()
            || accepted.is_none_or(|step| Some(step.step_id) == step_id);
        MoverUafCheckpoint {
            step_id,
            // AgentView is public. Its rows may not have been selected together.
            source_matches: self.entity == self.mover.entity
                && self.entity == self.uaf.entity
                && aligned,
            mover: self.mover.checkpoint(),
            animation: self.uaf.clone(),
        }
    }
}

impl MoverUafCheckpoint {
    #[inline]
    pub fn step_id(&self) -> Option<u64> {
        self.step_id
    }

    #[inline]
    pub fn can_restore(&self, mover: &MoverComponent, animation: &UafInstance) -> bool {
        self.source_matches
            && mover.entity == animation.entity
            && animation.can_restore(&self.animation)
    }

    pub fn restore(&self, mover: &mut MoverComponent, animation: &mut UafInstance) -> bool {
        if !self.can_restore(mover, animation) || !mover.restore(&self.mover) {
            return false;
        }
        animation.clone_from(&self.animation);
        true
    }
}

/// Stable per-frame output, grouped by entity then ordered by sub-frame crossing time.
#[derive(Default)]
pub struct AnimationEvents {
    pub frame_id: u64,
    pub entries: Vec<(EntityId, engine_uaf::AnimationNotify)>,
}

/// Scene input hook. Called once for each admitted tick, before graph Update.
/// Use the graph's handles to drive parameters, events or dynamic layers.
pub struct AgentGraphStep<'a> {
    pub id: u64,
    pub dt: f32,
    pub state: &'a MoverSyncState,
    pub command: &'a engine_mover::MoverInputCmd,
    pub bank: &'a MotionBank,
    pub actor: &'a mut UafInstance,
}

/// The application supplies intent, clip choices and any custom movement.
pub trait AgentBehavior: Send + Sync {
    /// Opt in only if update has no cross-actor side effects or ordering dependencies.
    fn parallel_safe(&self) -> bool {
        false
    }
    /// Low-rate planning for actors outside simulation. This callback has no
    /// mutable access to the Mover or to physics.
    fn background(&mut self, _feet: DVec3, _elapsed_s: f32, _dt: f32) {}
    /// Optional input hook for fixed-step graphs. Only the actor's own row
    /// is writable. Side effects outside the graph must be replay-safe.
    fn animation_step(&mut self, _step: AgentGraphStep<'_>) {}
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion;
}

pub struct AgentUpdate<'a> {
    pub mover: &'a MoverComponent,
    pub motion_graph: Option<&'a engine_uaf::EvaluationGraph>,
    pub query: Option<&'a dyn engine_physics::PhysicsSceneQuery>,
    pub time: FrameTime,
    pub impact: f32,
    pub player: Option<PlayerInput>,
}

/// Scene decisions contain intent only. The fixed-step Mover resolves the motion.
#[derive(Default)]
pub struct AgentMotion {
    pub input: engine_mover::MoverInputCmd,
    pub speeds: Option<(f32, f32)>,
    pub clip: Option<(&'static str, f32)>,
    pub dash: Option<engine_mover::DashMove>,
    pub teleport: Option<DVec3>,
}

/// CPU stages in milliseconds. The physics solve runs on a separate thread
/// and belongs to the previous submission. It overlaps game and render work.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTimings {
    pub physics_receive: f32,
    pub physics_solve: f32,
    pub physics_query_sync: f32,
    pub streaming: f32,
    /// Wall time of named scene waves including the ordered command commits.
    pub scene_systems: f32,
    pub movement: f32,
    pub animation: f32,
    pub migration: f32,
    pub extraction: f32,
}

/// Game-side collision data. Views are borrowed, so a system cannot retain an old
/// tree across a write boundary. Only the scoped controller jobs hold an Arc.
#[derive(Default)]
pub struct SceneQueries {
    pub spatial: Arc<QueryWorld>,
}

impl SceneQueries {
    pub fn writer(&mut self) -> &mut QueryWorld {
        Arc::get_mut(&mut self.spatial).expect("controller jobs must join before query edits")
    }
}

/// Events belong to the last *completed* solve, independently of scene query freshness.
#[derive(Default)]
pub struct PhysicsFeedback {
    pub source: Option<PhysicsStamp>,
    pub impulses: HashMap<EntityId, engine_physics::StepImpulses>,
}

impl PhysicsFeedback {
    pub fn stamp(&self) -> Option<PhysicsStamp> {
        self.source
    }
    pub fn samples(&self, id: EntityId) -> engine_physics::StepImpulses {
        self.impulses.get(&id).copied().unwrap_or_default()
    }
}
