//! Unreal Animation Framework (UAF / AnimNext) implementation:
//! - Strict read-only `UafEvalContext` Data Interface
//! - Composable `AnimTrait` & `TraitStack` (`MotionMatchingTrait`, `InertializationTrait`,
//!   `MotionWarpingTrait` with `SkewWarp` / `ScaleWarp` / `DirectBlend`, `FootIkTrait`,
//!   `UpperBodyOverlayTrait`)
//! - Native loader for Kimodo-SOMA `bank.json` + `poses.bin` + 24D->6D PCA KD-Tree `search.json`
//!   + `character-profile.json` + declarative `pose-graphs/*.json`
//! - Parallel multi-character evaluation via `WorkerPool` -> flat GPU skinning matrix buffer.

pub mod motion_bank;
pub mod traits;
pub mod warping;

pub use motion_bank::{
    BoneMask, CharacterProfile, MirrorBoneTable, MotionBank, MotionPose, PcaKdTree, SearchHit,
    SkeletonBankBinding,
};
pub use traits::{
    AnimTrait, CompactPose, FootIkTrait, InertializationTrait, MotionMatchingTrait,
    PhysicsAnimFeedback, TraitStack, UafEvalContext, UafInstance, UpperBodyOverlayTrait,
    bake_skin_matrices, bake_skin_matrices_bound, evaluate_uaf_batch, evaluate_uaf_batch_bound,
};
pub use warping::{MotionWarpingTrait, WarpMode, WarpTarget, WarpWindow};
