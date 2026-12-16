//! Mover 2.0 character & entity locomotion framework (inspired by Unreal Engine Mover 2.0):
//! - Pure-data `MoverSyncState` (rollback & prediction friendly)
//! - Mutually exclusive `MovementMode` trait (`WalkingMode`, `FallingMode`, `SlidingMode`, `TraversalMode`)
//! - Stackable, time-bounded `LayeredMove` trait (`DashMove`, `KnockbackMove`)
//! - Deterministic Sweep & Slide collision adjudication against `PhysicsSceneQuery`
//! - Future `TrajectoryPrediction` output consumed by UAF `MotionMatchingTrait`.

pub mod layered;
pub mod modes;
pub mod mover;
mod traversal;

pub use engine_core::motion::{TraversalKind, TraversalMotion, TraversalPath, TraversalProbe};
pub use layered::{DashMove, KnockbackMove, LayeredMove, MixMode};
pub use modes::{FallingMode, ModeId, MovementMode, SlidingMode, TraversalMode, WalkingMode};
pub use mover::{
    MovementEvents, MoverComponent, MoverInputCmd, MoverSyncState, ProposedMove, RootMotionDelta,
    TrajectoryPoint, TrajectoryPrediction,
};
