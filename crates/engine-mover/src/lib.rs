//! Mover 2.0 character & entity locomotion framework (inspired by Unreal Engine Mover 2.0):
//! - Pure-data `MoverSyncState` (rollback & prediction friendly)
//! - Mutually exclusive `MovementMode` trait (`WalkingMode`, `FallingMode`, `SlidingMode`, `TraversalMode`)
//! - Stackable, time-bounded `LayeredMove` trait (`DashMove`)
//! - Deterministic Sweep & Slide collision adjudication against `PhysicsSceneQuery`
//! - Future `TrajectoryPrediction` output consumed by UAF `MotionMatchingTrait`.

pub mod activation;
pub mod layered;
pub mod modes;
pub mod mover;
mod traversal;

pub use activation::MoverActivationConfig;
pub use engine_core::motion::{
    MotionAction, MotionCommand, MotionProgram, MotionSample, Playback, TraversalKind,
    TraversalMotion, TraversalPath, TraversalProbe,
};
pub use layered::{DashMove, LayerFlags, LayeredMove, MixMode};
pub use modes::{
    FallingMode, ModeId, MoveContext, MovementMode, SlidingMode, TraversalMode, WalkingMode,
};
pub use mover::{
    GraphMove, GraphStep, MotionSources, MovementEvents, MoverCheckpoint, MoverComponent,
    MoverInputCmd, MoverSyncState, ProposedMove, ResolvedStep, RootMotionDelta, StepGraph,
    StepReport, TrajectoryPoint, TrajectoryPrediction,
};
