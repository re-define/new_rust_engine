//! Mover 2.0 character & entity locomotion framework (inspired by Unreal Engine Mover 2.0):
//! - Pure-data `MoverSyncState` (rollback & prediction friendly)
//! - Mutually exclusive `MovementMode` trait (`WalkingMode`, `FallingMode`, `VaultingMode`)
//! - Stackable, time-bounded `LayeredMove` trait (`DashMove`, `KnockbackMove`, `RootMotionWarpMove`)
//! - Deterministic Sweep & Slide collision adjudication against `PhysicsSceneQuery`
//! - Future `TrajectoryPrediction` output consumed by UAF `MotionMatchingTrait`.

pub mod layered;
pub mod modes;
pub mod mover;

pub use layered::{DashMove, KnockbackMove, LayeredMove, MixMode, RootMotionWarpMove};
pub use modes::{FallingMode, ModeId, MovementMode, VaultingMode, WalkingMode};
pub use mover::{
    MovementEvents, MoverComponent, MoverInputCmd, MoverSyncState, ProposedMove, RootMotionDelta,
    TrajectoryPoint, TrajectoryPrediction, VaultPath,
};
