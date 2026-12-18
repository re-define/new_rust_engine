//! Rust animation runtime using a shared pose graph, per-actor playback state,
//! and worker-local evaluation programs. See `docs/uaf.md` for graph authoring,
//! update/evaluation boundaries and the supported subset of UAF concepts.

pub mod program;
pub use program::{
    ActiveState, AnimOp, AnimationNotify, AnimationTrait, BlendCurve, BlendMethod, Channel,
    ChannelType, EvaluationGraph, EvaluationStats, EventId, GraphDrive, GraphInputs, GraphResult,
    InterfaceQuery, LayerId, LayerPhase, LayerView, LoopMode, NodeSet, NotifyKind, NotifyOutput,
    OpBindings, OpSignature, Parameter, ParameterId, PoseTrait, PoseValues, SequenceState,
    SimulationState, SlotSelection, StateChange, StateChangeKind, StepRig, SyncInputs,
    TraitRegistry, TraitUpdate, TraitView, UpdateStats, Value,
};
mod history;
pub use history::{HistoryScope, PoseHistory, PoseStage};
pub mod graph;
pub use graph::{AnimState, AnimationGraph, GraphPlayer};
mod full_body_ik;
pub mod motion_bank;
pub mod traits;
pub use full_body_ik::{ContactReport, FullBodyRig};
mod traversal;
pub mod warping;
pub use traversal::TraversalPose;

pub use motion_bank::{
    BoneMask, CharacterProfile, DatabaseId, DatabaseSet, MirrorBoneTable, MotionBank, MotionPose,
    PcaKdTree, PoseQuery, SearchHit, SkeletonBankBinding,
};
pub use traits::{
    CompactPose, FootIkTrait, InertializationTrait, MotionDecision, MotionMatchingTrait,
    PhysicsAnimFeedback, PoseJob, SearchOutcome, SelectionReason, TraitStack, UafEvalContext,
    UafInstance, UpperBodyOverlayTrait, bake_skin_matrices_bound, evaluate_pose_jobs,
};
pub use warping::{MotionWarpingTrait, WarpMode, WarpTarget, WarpWindow};

#[cfg(test)]
#[path = "../tests/support/motion.rs"]
mod test_motion;
