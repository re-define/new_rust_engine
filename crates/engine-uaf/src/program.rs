//! Shared graph, actor-local update state and worker-local, read-only-in-time pose VM.
mod transition;
pub use transition::BlendMethod;
mod blend;
pub use blend::BlendCurve;
mod simulation;
pub use simulation::{GraphDrive, GraphResult, SimulationState, StepRig};
mod branch;
mod dynamic;
pub use dynamic::{LayerId, LayerPhase, LayerView, MAX_BLEND_STACK_LAYERS};
mod injection;
pub use injection::{InjectionId, InjectionView};
mod slot;
mod walk;
pub use slot::{ChooserSelectionMode, EvaluationFrequency, ProxyTable, SlotSelection};
pub use walk::NodeSet;
mod machine;
mod mover;
mod operation;
pub use operation::{AnimOp, NotifyOutput, OpBindings, OpSignature, SyncInputs};
mod parameters;
use branch::{Branch, Driver};
pub use machine::{
    ActiveState, SelectionBehavior, StateChange, StateChangeKind, TaskTrigger,
    TransitionPayloadSpec, TransitionTrigger,
};
pub use parameters::{EventId, GraphInputs, Parameter, ParameterId};
mod compiler;
pub(crate) use compiler::GraphCompileEnv;
mod interfaces;
pub use interfaces::{AnimationTrait, InterfaceQuery, TraitView};
mod registry;
mod timeline;
mod update;
mod values;
mod vm;
use crate::{
    AnimState, CompactPose, FootIkTrait, PoseStage, TraitStack, UafEvalContext, UafInstance,
    UpperBodyOverlayTrait, graph::TraversalSample, traits::sample_pose,
};
use engine_core::motion::RootMotionDelta;
pub use registry::{PoseTrait, StateTaskContext, StateTreeTask, TraitRegistry, TraitUpdate};
use serde::Deserialize;
use std::{ops::Range, sync::Arc};
pub use timeline::{AnimationNotify, LoopMode, NotifyKind, SequenceState};
pub use values::{Channel, ChannelType, PoseValues, Value};
pub(crate) use vm::EvaluationVm;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum WeightSpec {
    Fixed(f32),
    Bound(Signal),
    Pin { parameter: String },
}
#[derive(Clone, Copy)]
enum Weight {
    Pin(usize),
    Fixed(f32),
    Bound(Signal),
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Signal {
    Transition,
    Hit,
    Overlay,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mask {
    FullBody,
    UpperBody,
    Named(usize),
}
struct CompiledMask {
    hip: f32,
    weights: Vec<f32>,
}
struct Layer {
    input: usize,
    additive: bool,
    weight: Weight,
    mask: Mask,
    rotation_space: crate::BlendRotationSpace,
}
impl Layer {
    fn covers_base(&self, alpha: f32) -> bool {
        !self.additive && self.mask == Mask::FullBody && alpha >= 1.
    }
}

#[derive(Clone, Copy, Debug)]
enum Modifier {
    Inertialize,
    FootIk,
    UpperBody,
    DoubleJump,
    Hit,
}

pub(super) struct PoseHistoryNode {
    pub config: crate::PoseHistoryConfig,
    pub curve_channels: Vec<(String, Channel<f32>)>,
}

pub(super) struct InteractionAlignNode {
    pub blend_duration_s: f32,
    pub curve: BlendCurve,
    pub warp_translation: bool,
    pub warp_rotation: bool,
    pub max_translation_speed: f32,
    pub max_rotation_speed_rad: f32,
}

#[derive(Clone, Copy)]
enum Op {
    MotionMatch,
    Previous,
    Reference,
    Sequence(usize),
    Branch(usize),
    Modify(usize, Modifier),
    Traversal(usize),
    Mover(usize),
    Operation(usize),
    Decorate(usize),
    PoseHistory(usize, usize),
    InteractionAlign(usize, usize),
    OffsetRootBone(usize, usize),
    Steering(usize, usize),
    StrafeWarping(usize, usize),
    InjectionSite(usize, usize),
    Blend {
        dynamic: Option<usize>,
        base: usize,
        start: usize,
        end: usize,
    },
}
struct Node {
    name: Arc<str>,
    op: Op,
    cache: Option<usize>,
    decorators: Range<usize>,
}

/// Shared by every actor using this bank. The topological order is parent first.
pub struct EvaluationGraph {
    id: u64,
    template: Option<vm::Template>,
    nodes: Vec<Node>,
    root: usize,
    order: Vec<usize>,
    layers: Vec<Layer>,
    stacks: Vec<dynamic::Stack>,
    masks: Vec<CompiledMask>,
    sequences: Vec<timeline::Sequence>,
    groups: Vec<timeline::Group>,
    branches: Vec<Branch>,
    layout: parameters::Layout,
    actions: mover::Actions,
    schema: Arc<values::Schema>,
    operations: Vec<operation::Operation>,
    bindings: Arc<[registry::Binding]>,
    state_size: usize,
    matching: Vec<usize>,
    feet: Option<usize>,
    slots: usize,
    has_inertialization: bool,
    footsteps: Option<(usize, [Arc<str>; 2])>,
    history_nodes: Vec<PoseHistoryNode>,
    align_nodes: Vec<InteractionAlignNode>,
    offset_root_nodes: Vec<crate::OffsetRootBoneConfig>,
    steering_nodes: Vec<crate::SteeringConfig>,
    strafe_nodes: Vec<crate::StrafeWarpingConfig>,
    injection_sites: Vec<injection::SiteNode>,
    pub history: PoseStage,
    history_minimum: crate::HistoryScope,
}
impl EvaluationGraph {
    /// Priming query for UE6 `FUAFStateAnimTaskIsValidCondition`: returns true if the
    /// named node is a `Chooser` or `ProxyPlayer` with a valid non-fallback match.
    pub(in crate::program) fn branch_primed_valid(
        &self,
        target: &str,
        eval: &machine::ConditionEval<'_, '_>,
    ) -> bool {
        let Some(node) = self.nodes.iter().find(|n| n.name.as_ref() == target) else {
            return false;
        };
        let Op::Branch(idx) = node.op else {
            return true;
        };
        match &self.branches[idx].driver {
            Driver::Chooser(c) => c.preview_valid(eval),
            Driver::Proxy(p) => p.preview_valid(eval),
            _ => true,
        }
    }

    /// Static reader requirements plus the optional runtime motion index.
    pub fn history_scope(&self, has_index: bool) -> crate::HistoryScope {
        if has_index && !self.matching.is_empty() {
            self.history_minimum.max(crate::HistoryScope::Feet)
        } else {
            self.history_minimum
        }
    }

    /// Identity of this compiled graph layout. Recompilation issues a new generation.
    pub fn generation(&self) -> u64 {
        self.id
    }

    /// Active sequence node, first bank sample and live clock. A different
    /// graph generation cannot decode the actor's clocks.
    pub fn active_sequences<'a>(
        &'a self,
        actor: &'a UafInstance,
    ) -> impl Iterator<Item = (&'a str, usize, SequenceState)> {
        let sequences = if actor.program.graph_id == self.id {
            self.sequences.as_slice()
        } else {
            &[]
        };
        sequences
            .iter()
            .zip(&actor.program.clocks.states)
            .filter(|(_, clock)| clock.active)
            .map(move |(seq, &clock)| (self.nodes[seq.node].name.as_ref(), seq.start, clock))
    }

    pub fn active_nodes<'a>(&'a self, mask: &'a NodeSet) -> impl Iterator<Item = &'a str> {
        self.nodes
            .iter()
            .enumerate()
            .filter_map(move |(i, n)| mask.contains(i).then_some(n.name.as_ref()))
    }
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct UpdateStats {
    pub revision: u64,
    pub active: NodeSet,
    pub newly_relevant: NodeSet,
    pub deactivated: NodeSet,
    pub locomotion_background: bool,
    pub notifies: usize,
}
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct EvaluationStats {
    pub revision: u64,
    pub active: NodeSet,
    pub newly_relevant: NodeSet,
    pub task_count: usize,
    /// Instructions elided after merging demand from all live consumers.
    pub skipped_tasks: usize,
    pub samples: usize,
    /// Requested display rotations and published root width after any full fallback.
    pub requested_rotations: usize,
    pub evaluated_rotations: usize,
    /// Per-operator rotation work, including nested graphs. FK is counted separately.
    pub sampled_rotations: usize,
    pub blended_rotations: usize,
    pub cache_hits: usize,
    pub blend_depth: usize,
}

#[derive(Clone, Copy, Default, Debug)]
struct Signals {
    transition: f32,
    hit: f32,
    overlay: bool,
    grounded: bool,
    traversal: Option<TraversalSample>,
    motion: Option<mover::Sample>,
    playback: Option<engine_core::motion::Playback>,
    inertializing: bool,
}
impl Signals {
    fn weight(&self, w: Weight, inputs: &GraphInputs) -> f32 {
        match w {
            Weight::Pin(id) => match inputs.values[id] {
                Parameter::Float(v) => v.clamp(0., 1.),
                _ => unreachable!("validated weight"),
            },
            Weight::Fixed(w) => w,
            Weight::Bound(Signal::Transition) => self.transition,
            Weight::Bound(Signal::Hit) => self.hit,
            Weight::Bound(Signal::Overlay) => {
                if self.overlay {
                    1.
                } else {
                    0.
                }
            }
        }
    }
}

#[derive(Default, Clone, Debug)]
pub(crate) struct ProgramState {
    graph_id: u64,
    pose_published: bool,
    deferred: Option<Box<vm::DeferredEndpoints>>,
    walk: walk::Walk,
    evaluated: u64,
    signals: Signals,
    clocks: timeline::Clocks,
    memory: registry::TraitMemory,
    routes: Vec<branch::Route>,
    layers: Option<Box<dynamic::State>>,
    injections: Option<Box<injection::State>>,
    inputs: GraphInputs,
    changes: Vec<StateChange>,
    effects_scratch: machine::GraphEffects,
}

impl UafInstance {
    /// The graph that produced the instance's update mask, if it has been bound.
    pub fn graph_generation(&self) -> Option<u64> {
        (self.program.graph_id != 0).then_some(self.program.graph_id)
    }

    /// Checkpoint compatibility includes the entity generation and compiled
    /// graph generation. The next graph's inputs can already be staged
    /// before Update binds its nodes, so compare both generations.
    pub fn can_restore(&self, other: &Self) -> bool {
        self.entity == other.entity
            && self.program.graph_id == other.program.graph_id
            && self.program.inputs.graph == other.program.inputs.graph
            && self.current_pose.rotations.len() == other.current_pose.rotations.len()
            && match (self.simulation(), other.simulation()) {
                (None, None) => true,
                (Some(a), Some(b)) => a.can_restore(b),
                _ => false,
            }
    }

    pub fn notify_serial(&self) -> u64 {
        self.program.clocks.serial
    }
    /// Last Update in display mode, or all admitted steps in this simulation frame.
    pub fn notifies(&self) -> &[AnimationNotify] {
        self.simulation
            .as_ref()
            .map_or(&self.program.clocks.events, |s| &s.events)
    }
    pub fn dropped_notifies(&self) -> u64 {
        self.program.clocks.dropped
    }
    pub fn sequence_frame(&self, clock: usize) -> Option<f64> {
        self.sequence_state(clock).map(|s| s.frame)
    }
    pub fn sequence_state(&self, clock: usize) -> Option<SequenceState> {
        self.program.clocks.states.get(clock).copied()
    }
}

#[cfg(test)]
mod tests;

impl EvaluationGraph {
    pub fn sequence(&self, actor: &UafInstance, name: &str) -> Option<SequenceState> {
        if self.id != actor.program.graph_id {
            return None;
        }
        actor.sequence_state(self.layout.sequence(name).ok()?)
    }
}
