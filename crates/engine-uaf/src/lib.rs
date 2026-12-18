//! Rust animation runtime using a shared pose graph, per-actor playback state,
//! and worker-local evaluation programs. See `docs/uaf.md` for graph authoring,
//! update/evaluation boundaries and the supported subset of UAF concepts.

pub mod abstract_skeleton;
pub use abstract_skeleton::{
    AbstractBlendMask, AbstractLabel, AbstractSet, AbstractSetSpec, AbstractSkeletonConfig,
    AbstractSkeletonLabelBinding, AbstractSkeletonLabelCollection, AbstractSkeletonSetBinding,
    AbstractSkeletonSetCollection, AttributeBindingIndex, AttributeSchema, AttributeSetIndex,
    AttributeType, BlendProfileType, BlendRotationSpace, BoneSetBinding, BoneSpace,
    ConcreteLabelBinding, DefaultAbstractSkeleton, LabelBinding, LabelGuid, LabelReference,
    MixedSpaceFlags, NamedSetSchema, NamedSetWeight, STANDARD_BONE_LABELS, SetGuid, SetReference,
    SkeletonBlendMask, TranslationRetargetMode, TypedSetSchema, ValueSpace, ValueSpaceType,
    WeightValueBundle, create_default_bindings,
};
pub mod module;
pub use module::{
    CompiledModuleEvent, CrossModuleDependency, DependencyTarget, EventDependencyOrdering,
    ModuleActionEvent, ModuleEventDependency, ModuleEventKind, ModuleEventTickFunction,
    ModuleInitMethod, ModuleInitState, ModuleTask, ModuleTaskContext, ModuleVariableContainer,
    ModuleVariableLayout, ScheduledModuleEvent, ScriptEventPhase, SystemDependency,
    TaskRunLocation, TickGroup, TraitEvent, TraitEventLifetime, TraitEventPayload, UafModule,
    UafModuleInstance, UafModuleSpec, UserEventSpec, VariableHandle, VariableScope, VariableSpec,
    VariableValue, schedule_module_waves,
};
pub mod program;
pub use program::{
    ActiveState, AnimOp, AnimationNotify, AnimationTrait, BlendCurve, BlendMethod, Channel,
    ChannelType, ChooserSelectionMode, EvaluationFrequency, EvaluationGraph, EvaluationStats,
    EventId, GraphDrive, GraphInputs, GraphResult, InterfaceQuery, LayerId, LayerPhase, LayerView,
    LoopMode, NodeSet, NotifyKind, NotifyOutput, OpBindings, OpSignature, Parameter, ParameterId,
    PoseTrait, PoseValues, ProxyTable, SelectionBehavior, SequenceState, SimulationState,
    SlotSelection, StateChange, StateChangeKind, StateTaskContext, StateTreeTask, StepRig,
    SyncInputs, TaskTrigger, TraitRegistry, TraitUpdate, TraitView, TransitionPayloadSpec,
    TransitionTrigger, UpdateStats, Value,
};
mod history;
pub use history::{HistoryScope, PoseHistory, PoseHistoryConfig, PoseStage};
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
    PcaKdTree, PoseQuery, PoseSearchIndexMode, PoseSearchInterruptMode, SearchHit,
    SkeletonBankBinding,
};
pub use traits::{
    CompactPose, FootIkTrait, InertializationTrait, InteractionAlignTarget, MotionDecision,
    MotionMatchingTrait, PhysicsAnimFeedback, PoseJob, SearchOutcome, SelectionReason, TraitStack,
    UafEvalContext, UafInstance, UpperBodyOverlayTrait, bake_skin_matrices_bound,
    evaluate_pose_jobs,
};
pub use warping::{MotionWarpingTrait, WarpMode, WarpTarget, WarpWindow};

#[cfg(test)]
#[path = "../tests/support/motion.rs"]
mod test_motion;
