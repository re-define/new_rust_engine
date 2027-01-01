//! Rust animation runtime using a shared pose graph, per-actor playback state,
//! and worker-local evaluation programs. See `docs/modules/engine-uaf.md` for graph authoring,
//! update/evaluation boundaries and the supported subset of UAF concepts.

pub mod abstract_skeleton;
pub mod activation;
pub mod chooser;
pub use abstract_skeleton::{
    AbstractBlendMask, AbstractLabel, AbstractSet, AbstractSetSpec, AbstractSkeletonConfig,
    AbstractSkeletonLabelBinding, AbstractSkeletonLabelCollection, AbstractSkeletonSetBinding,
    AbstractSkeletonSetCollection, AttributeBindingIndex, AttributeSchema, AttributeSetIndex,
    AttributeType, BlendProfileType, BlendRotationSpace, BoneSetBinding, BoneSpace,
    ConcreteLabelBinding, DefaultAbstractSkeleton, LabelGuid, NamedSetSchema, NamedSetWeight,
    STANDARD_BONE_LABELS, SetGuid, TranslationRetargetMode, TypedSetSchema, WeightValueBundle,
    create_default_bindings,
};
pub use activation::UafActivationConfig;
pub use chooser::{ChooserColumn, ChooserEvalContext, ChooserRow, ChooserTable, wrap_angle_deg};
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
mod demand;
pub(crate) use demand::BoneDemand;
pub mod program;
mod rotations;
pub use program::{
    ActiveState, AnimOp, AnimationNotify, AnimationTrait, BlendCurve, BlendMethod, Channel,
    ChannelType, ChooserSelectionMode, EvaluationFrequency, EvaluationGraph, EvaluationStats,
    EventId, GraphDrive, GraphInputs, GraphResult, InjectionId, InjectionView, InterfaceQuery,
    LayerId, LayerPhase, LayerView, LoopMode, MAX_BLEND_STACK_LAYERS, NodeSet, NotifyKind,
    NotifyOutput, OpBindings, OpSignature, Parameter, ParameterId, PoseTrait, PoseValues,
    ProxyTable, SelectionBehavior, SequenceState, SimulationState, SlotSelection, StateChange,
    StateChangeKind, StateTaskContext, StateTreeTask, StepRig, SyncInputs, TaskTrigger,
    TraitRegistry, TraitUpdate, TraitView, TransitionPayloadSpec, TransitionTrigger, UpdateStats,
    Value,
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
    BoneMask, CharacterProfile, DatabaseId, DatabaseSet, KdQueryFilter, MirrorBoneTable,
    MotionBank, MotionPose, PcaKdTree, PoseQuery, PoseSearchIndexMode, PoseSearchInterruptMode,
    SearchHit, SkeletonBankBinding,
};
pub(crate) use traits::UpperBodyOverlayTrait;
pub use traits::{
    CompactPose, ContinuingPoseBiasCurve, FootIkTrait, InertializationTrait,
    InteractionAlignTarget, MotionDecision, MotionMatchingTrait, PhysicsAnimFeedback, PoseJob,
    PoseView, SearchOutcome, SelectionReason, TraitStack, UafEvalContext, UafInstance,
    bake_skin_matrices_bound, evaluate_pose_jobs,
};
pub use warping::{
    ActorAlignState, MotionWarpingTrait, OffsetRootBoneConfig, OffsetRootMode, OffsetRootState,
    SteeringConfig, SteeringTrait, StrafeWarpingConfig, TwoActorAlignResult, WarpMode, WarpTarget,
    WarpWindow, solve_two_actor_interaction_alignment,
};
pub(crate) use warping::{OffsetRootBoneTrait, StrafeWarpingTrait};

pub(crate) use engine_core::smoothstep;

// Shared serde default for rates, weights and normalized phase endpoints.
fn unit_f32() -> f32 {
    1.0
}

#[inline]
fn wrap_yaw(angle: f32) -> f32 {
    angle.sin().atan2(angle.cos())
}

#[inline]
pub(crate) fn shortest_yaw_delta(from: glam::Quat, to: glam::Quat) -> f32 {
    let from_fwd = from * glam::Vec3::Z;
    let to_fwd = to * glam::Vec3::Z;
    let mut dyaw = to_fwd.x.atan2(to_fwd.z) - from_fwd.x.atan2(from_fwd.z);
    while dyaw > std::f32::consts::PI {
        dyaw -= std::f32::consts::TAU;
    }
    while dyaw < -std::f32::consts::PI {
        dyaw += std::f32::consts::TAU;
    }
    dyaw
}

#[inline]
pub(crate) fn quat_delta_scaled_axis(from: glam::Quat, to: glam::Quat) -> glam::Vec3 {
    let dq = (from * to.conjugate()).normalize();
    if dq.w < 0.0 { -dq } else { dq }.to_scaled_axis()
}

/// Shortest-arc normalized linear interpolation between two unit quaternions (`nlerp`).
/// Aligns hemisphere (`dot < 0`) and normalizes to avoid shrinkage on large swings.
#[inline]
pub(crate) fn nlerp_shortest(a: glam::Quat, b: glam::Quat, alpha: f32) -> glam::Quat {
    let target = if a.dot(b) < 0.0 { -b } else { b };
    let q = a.lerp(target, alpha);
    if q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        a.normalize()
    }
}

#[cfg(test)]
#[path = "../tests/support/motion.rs"]
mod test_motion;
