//! Mover 2.0 character & entity locomotion framework (modeled on UE6 Mover / ChaosMover / MoverAnimNext):
//! - Pure-data `MoverSyncState` + rollback-safe `SimBlackboard` & `2.0 s` `TrajectoryHistory`
//! - Mutually exclusive `MovementMode` + decoupled `MovementTransition` with `RemainingMs` time refunding
//! - Stackable `LayeredMove`, atomic `InstantMovementEffect`, & tag-cancellable `MovementModifier` (`StanceModifier`)
//! - Optional `ChaosMover`-inspired `GroundReactionConfig` physical reaction impulses on dynamic bodies
//! - Deterministic Sweep & Slide + moving-platform velocity inheritance (`BasedMovementUtils`)
//! - Mode-simulated past+future `TrajectoryPrediction` & `TrajectoryAnalysis` for UAF Motion Matching.

pub mod activation;
pub mod layered;
pub mod modes;
pub mod modifiers;
pub mod mover;
pub mod trajectory;
pub mod transitions;
mod traversal;

pub use activation::MoverActivationConfig;
pub use engine_core::motion::{
    MotionAction, MotionCommand, MotionProgram, MotionSample, Playback, TrajectoryAnalysis,
    TraversalKind, TraversalMotion, TraversalPath, TraversalProbe,
};
pub use layered::{DashMove, LayerFlags, LayeredMove, MixMode};
pub use modes::{
    FallingMode, ModeId, MoveContext, MovementMode, SlidingMode, TraversalMode, WalkingMode,
};
pub use modifiers::{
    InstantMovementEffect, JumpImpulseEffect, KnockbackImpulseEffect, ModifierHandle,
    MovementModifier, RelativeBaseAnchor, SimBlackboard, SnapshotInstantEffect, SnapshotModifier,
    StanceModifier,
};
pub use mover::{
    ActionButtons, ControlPlan, ControlStep, GraphMove, GraphStep, GroundReactionConfig, Launch,
    MotionSources, MovementEvents, MovementPolicy, MoverCheckpoint, MoverComponent, MoverInputCmd,
    MoverSyncState, ProposedMove, ResolvedStep, RootMotionDelta, SnapshotPolicy, StepGraph,
    StepReport, TrajectoryPoint, TrajectoryPrediction, VelocityOverride,
};
pub use trajectory::{TRAJECTORY_HISTORY_CAPACITY, TrajectoryHistory, TrajectorySample};
pub use transitions::{MAX_SUBSTEP_REFUNDS, MovementTransition, TransitionEvalResult};
