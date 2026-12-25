//! JSON authoring schema and compilation environment for `EvaluationGraph`.

use super::{
    BlendCurve, BlendMethod, Parameter, PoseStage, TraitRegistry, WeightSpec, dynamic, link,
    machine, mover, registry, slot, timeline, values,
};
use serde::Deserialize;
use std::{collections::BTreeMap, ops::Range};

/// Immutable bank and skeleton environment required to compile an `EvaluationGraph`.
#[derive(Clone, Copy)]
pub(crate) struct GraphCompileEnv<'a> {
    pub clips: &'a [(Range<usize>, String)],
    pub cycles: &'a [Option<glam::Vec2>],
    pub bones: &'a [String],
    pub registry: &'a TraitRegistry,
    pub abstract_skeleton: Option<&'a crate::DefaultAbstractSkeleton>,
    pub attribute_schema: Option<&'a crate::AttributeSchema>,
}

impl<'a> GraphCompileEnv<'a> {
    pub(super) fn label_binding(self) -> Option<&'a crate::AbstractSkeletonLabelBinding> {
        self.abstract_skeleton.map(|a| a.label_binding.as_ref())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Description {
    pub root: String,
    #[serde(default)]
    pub subgraphs: BTreeMap<String, link::Template>,
    pub nodes: Vec<NamedNode>,
    #[serde(default)]
    pub channels: BTreeMap<String, values::Spec>,
    #[serde(default)]
    pub mover_actions: BTreeMap<String, mover::Spec>,
    #[serde(default)]
    pub masks: BTreeMap<String, MaskSpec>,
    #[serde(default)]
    pub parameters: BTreeMap<String, Parameter>,
    #[serde(default)]
    pub history: Option<PoseStage>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct MaskSpec {
    pub default: f32,
    pub hip: f32,
    pub bones: BTreeMap<String, f32>,
    /// UE6 `UUAFAbstractBlendMask` set overrides (`"UpperBody": 1.0`, `"LeftArm": 0.5`).
    pub sets: BTreeMap<String, f32>,
    /// Explicit UE6 `AbstractSkeleton` semantic label overrides (`"RightHand": 1.0`).
    pub labels: BTreeMap<String, f32>,
}

#[derive(Deserialize)]
pub(super) struct NamedNode {
    pub id: String,
    #[serde(default)]
    pub traits: Vec<registry::Spec>,
    #[serde(flatten)]
    pub op: Definition,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LayerSpec {
    pub input: String,
    pub weight: WeightSpec,
    pub mask: Option<String>,
    #[serde(default)]
    pub additive: bool,
    #[serde(default)]
    pub rotation_space: crate::BlendRotationSpace,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Definition {
    #[serde(skip)]
    Alias {
        input: String,
    },
    Operation {
        name: String,
        inputs: Vec<String>,
        #[serde(default)]
        params: serde_json::Value,
    },
    GraphInput {
        name: String,
    },
    Subgraph {
        graph: String,
        #[serde(default)]
        inputs: BTreeMap<String, String>,
    },
    Slot {
        fallback: String,
        options: BTreeMap<String, String>,
    },
    Chooser {
        fallback: String,
        rows: Vec<slot::Row>,
        #[serde(default)]
        frequency: slot::EvaluationFrequency,
        #[serde(default)]
        selection_mode: slot::ChooserSelectionMode,
        #[serde(default)]
        blend_s: f32,
        #[serde(default)]
        curve: BlendCurve,
        #[serde(default)]
        method: BlendMethod,
        #[serde(default)]
        rotation_space: crate::BlendRotationSpace,
    },
    /// UE6 `FUAFProxyPlayerNode`: resolves an abstract key through the actor's `ProxyTable`.
    ProxyPlayer {
        key: String,
        fallback: String,
        options: BTreeMap<String, String>,
        #[serde(default)]
        frequency: slot::EvaluationFrequency,
        #[serde(default)]
        blend_s: f32,
        #[serde(default)]
        curve: BlendCurve,
        #[serde(default)]
        method: BlendMethod,
        #[serde(default)]
        rotation_space: crate::BlendRotationSpace,
    },
    /// UE6 `FUAFPoseHistoryNode`: configures ring capacity, sampling interval, and curve capture.
    PoseHistory {
        input: String,
        #[serde(default = "default_history_poses")]
        pose_count: usize,
        #[serde(default)]
        sampling_interval_s: f32,
        #[serde(default)]
        collected_bones: Vec<String>,
        #[serde(default)]
        collected_curves: Vec<String>,
        #[serde(default)]
        root_bone_recovery_time_s: f32,
    },
    /// UE6 `FUAFPoseSearchInteractionAlignNode`: aligns root motion toward an interaction target.
    InteractionAlign {
        input: String,
        #[serde(default = "default_align_duration")]
        blend_duration_s: f32,
        #[serde(default)]
        curve: BlendCurve,
        #[serde(default = "default_true")]
        warp_translation: bool,
        #[serde(default = "default_true")]
        warp_rotation: bool,
        #[serde(default = "default_max_trans_speed")]
        max_translation_speed: f32,
        #[serde(default = "default_max_rot_speed")]
        max_rotation_speed_rad: f32,
    },
    Mover {
        input: String,
    },
    MotionMatch {
        footsteps: Option<[std::sync::Arc<str>; 2]>,
    },
    Previous,
    Reference,
    Sequence {
        clip: String,
        #[serde(default)]
        loop_mode: timeline::LoopMode,
        #[serde(default = "unit_rate")]
        rate: f32,
        #[serde(default)]
        timeline: timeline::Timeline,
        #[serde(default)]
        tracks: values::Tracks,
    },
    Inertialize {
        input: String,
    },
    FootIk {
        input: String,
    },
    UpperBody {
        input: String,
    },
    Traversal {
        input: String,
    },
    DoubleJump {
        input: String,
    },
    Hit {
        input: String,
    },
    /// UE6 `UAFWarping` `OffsetRootBoneTrait`: decouples root bone smoothing from capsule jitter.
    OffsetRootBone {
        input: String,
        #[serde(flatten)]
        config: crate::OffsetRootBoneConfig,
    },
    /// UE6 `UAFWarping` `SteeringTrait`: trajectory look-ahead angular root-motion steering.
    Steering {
        input: String,
        #[serde(flatten)]
        config: crate::SteeringConfig,
    },
    /// UE6 `UAFWarping` `StrafeWarpingTrait`: pelvis twist toward travel with counter-rotating spine.
    StrafeWarping {
        input: String,
        #[serde(flatten)]
        config: crate::StrafeWarpingConfig,
    },
    /// UE6 `FUAFInjectionSite`: named dynamic runtime subgraph/clip injection point.
    InjectionSite {
        input: String,
        site: String,
        mask: Option<String>,
        #[serde(default)]
        additive: bool,
        #[serde(default = "default_inject_blend")]
        blend_in_s: f32,
        #[serde(default = "default_inject_blend")]
        blend_out_s: f32,
    },
    StateMachine {
        entry: String,
        states: Vec<machine::StateSpec>,
        #[serde(default)]
        transitions: Vec<machine::EdgeSpec>,
    },
    /// UE6 `FUAFStateTreeNode`: hierarchical StateTree with enter conditions, tasks,
    /// re-entry tracking, and transition blend payloads.
    StateTree {
        entry: String,
        states: Vec<machine::StateSpec>,
        #[serde(default)]
        transitions: Vec<machine::EdgeSpec>,
    },
    TraitNode {
        inputs: Vec<String>,
    },
    TraitStack {
        input: String,
    },
    Blend {
        a: String,
        b: String,
        weight: WeightSpec,
        mask: Option<String>,
        #[serde(default)]
        additive: bool,
        #[serde(default)]
        rotation_space: crate::BlendRotationSpace,
    },
    BlendStack {
        base: String,
        #[serde(default)]
        layers: Vec<LayerSpec>,
        #[serde(default)]
        actions: BTreeMap<String, dynamic::Spec>,
        #[serde(default = "default_max_active_layers")]
        max_active_layers: usize,
    },
}

fn unit_rate() -> f32 {
    1.
}
fn default_history_poses() -> usize {
    crate::PoseHistory::CAPACITY
}
fn default_align_duration() -> f32 {
    0.25
}
fn default_true() -> bool {
    true
}
fn default_max_trans_speed() -> f32 {
    6.0
}
fn default_max_rot_speed() -> f32 {
    12.0
}
fn default_max_active_layers() -> usize {
    super::dynamic::MAX_BLEND_STACK_LAYERS
}
fn default_inject_blend() -> f32 {
    0.15
}
