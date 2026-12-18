//! Shared graph, actor-local update state and worker-local, read-only-in-time pose VM.
mod compiler;
mod interfaces;
pub use interfaces::{AnimationTrait, InterfaceQuery, TraitView};
mod registry;
mod timeline;
mod update;
mod vm;
use crate::{
    AnimState, CompactPose, FootIkTrait, PoseStage, TraitStack, UafEvalContext, UafInstance,
    UpperBodyOverlayTrait, graph::TraversalSample, traits::sample_pose,
};
use engine_core::motion::RootMotionDelta;
pub use registry::{PoseTrait, TraitRegistry, TraitUpdate};
use serde::Deserialize;
use std::{ops::Range, sync::Arc};
pub use timeline::{AnimationNotify, NotifyKind};
pub(crate) use vm::EvaluationVm;

const MAX_NODES: usize = u64::BITS as usize;
#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
enum Weight {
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
    weight: Weight,
    mask: Mask,
}
#[derive(Clone, Copy, Debug)]
enum Modifier {
    Inertialize,
    FootIk,
    UpperBody,
    DoubleJump,
    Hit,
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
    Decorate(usize),
    Blend {
        base: usize,
        start: usize,
        end: usize,
    },
}
struct Branch {
    inputs: Vec<usize>,
}
impl Branch {
    fn active<'a>(&'a self, weights: &'a [f32]) -> impl Iterator<Item = (usize, f32)> + 'a {
        self.inputs
            .iter()
            .copied()
            .zip(weights.iter().copied())
            .filter(|(_, w)| *w > 0.)
    }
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
    nodes: Vec<Node>,
    root: usize,
    order: Vec<usize>,
    layers: Vec<Layer>,
    masks: Vec<CompiledMask>,
    sequences: Vec<timeline::Sequence>,
    groups: Vec<timeline::Group>,
    branches: Vec<Branch>,
    bindings: Arc<[registry::Binding]>,
    state_size: usize,
    matching: u64,
    feet: u64,
    has_inertialization: bool,
    footsteps: Option<(usize, [Arc<str>; 2])>,
    pub history: PoseStage,
}
impl EvaluationGraph {
    pub fn active_nodes(&self, mask: u64) -> impl Iterator<Item = &str> {
        self.nodes
            .iter()
            .enumerate()
            .filter_map(move |(i, n)| (mask & (1 << i) != 0).then_some(n.name.as_ref()))
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateStats {
    pub revision: u64,
    pub active: u64,
    pub newly_relevant: u64,
    pub deactivated: u64,
    pub locomotion_background: bool,
    pub notifies: usize,
}
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvaluationStats {
    pub revision: u64,
    pub active: u64,
    pub newly_relevant: u64,
    pub task_count: usize,
    pub samples: usize,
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
    inertializing: bool,
}
impl Signals {
    fn weight(&self, w: Weight) -> f32 {
        match w {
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
    /// Every full-strength full-body layer hides everything below it.
    fn visible_layers<'a>(&self, base: usize, layers: &'a [Layer]) -> (usize, &'a [Layer]) {
        if let Some(i) = layers
            .iter()
            .rposition(|l| l.mask == Mask::FullBody && self.weight(l.weight) >= 1.)
        {
            (layers[i].input, &layers[i + 1..])
        } else {
            (base, layers)
        }
    }
}

#[derive(Default, Clone, Debug)]
pub(crate) struct ProgramState {
    graph_id: u64,
    evaluated: u64,
    signals: Signals,
    clocks: timeline::Clocks,
    memory: registry::TraitMemory,
    routes: Vec<Vec<f32>>,
}

impl UafInstance {
    /// Events belong to the last Update, including updates without pose evaluation.
    pub fn notifies(&self) -> &[AnimationNotify] {
        &self.program.clocks.events
    }
    pub fn dropped_notifies(&self) -> u64 {
        self.program.clocks.dropped
    }
    pub fn sequence_frame(&self, clock: usize) -> Option<f64> {
        self.program.clocks.frames.get(clock).copied()
    }
}

#[cfg(test)]
mod tests;
