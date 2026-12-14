//! Shared graph, actor-local update state and worker-local, read-only-in-time pose VM.
mod compiler;
mod registry;
mod timeline;
mod update;
use crate::{
    AnimState, AnimTrait, CompactPose, FootIkTrait, PoseStage, TraitStack, UafEvalContext,
    UafInstance, UpperBodyOverlayTrait, graph::TraversalSample, traits::sample_pose,
};
use engine_mover::RootMotionDelta;
pub use registry::{PoseTrait, TraitRegistry, TraitUpdate};
use serde::Deserialize;
use std::{ops::Range, sync::Arc};
pub use timeline::{AnimationNotify, NotifyKind};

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
#[derive(Clone, Copy)]
enum Op {
    MotionMatch,
    Previous,
    Reference,
    Sequence(usize),
    Inertialize(usize),
    FootIk(usize),
    UpperBody(usize),
    Traversal(usize),
    DoubleJump(usize),
    Hit(usize),
    Decorate(usize),
    Blend {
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
    nodes: Vec<Node>,
    root: usize,
    order: Vec<usize>,
    layers: Vec<Layer>,
    masks: Vec<CompiledMask>,
    sequences: Vec<timeline::Sequence>,
    groups: Vec<timeline::Group>,
    bindings: Arc<[registry::Binding]>,
    state_size: usize,
    matching: u64,
    feet: u64,
    inertial: u64,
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

#[derive(Clone, Copy, Debug)]
enum Task {
    MotionMatch,
    Previous,
    Reference,
    Sequence(usize, usize, f32),
    Traversal(TraversalSample),
    Inertialize,
    FootIk,
    UpperBody,
    DoubleJump,
    Hit,
    Push,
    Blend(f32, Mask),
    Decorator(usize),
    Cache(usize),
    Restore(usize),
}
#[derive(Default)]
pub(crate) struct EvaluationVm {
    tasks: Vec<Task>,
    stack: Vec<CompactPose>,
    cache: Vec<CompactPose>,
}
struct Traversal<'a> {
    graph: &'a EvaluationGraph,
    instance: &'a UafInstance,
    tasks: &'a mut Vec<Task>,
    stats: EvaluationStats,
}
impl Traversal<'_> {
    fn emit(&mut self, id: usize, depth: usize) {
        let node = &self.graph.nodes[id];
        let bit = 1u64 << id;
        if self.stats.active & bit != 0 {
            self.tasks.push(Task::Restore(
                node.cache.expect("shared node has a cache slot"),
            ));
            self.stats.cache_hits += 1;
            return;
        }
        self.stats.active |= bit;
        let signals = self.instance.program.signals;
        match node.op {
            Op::MotionMatch => self.tasks.push(Task::MotionMatch),
            Op::Previous => self.tasks.push(Task::Previous),
            Op::Reference => self.tasks.push(Task::Reference),
            Op::Sequence(clock) => {
                let seq = &self.graph.sequences[clock];
                let t = self.instance.program.clocks.frames[clock];
                let a = (t.floor() as usize).min(seq.len - 1);
                self.tasks.push(Task::Sequence(
                    seq.start + a,
                    seq.start + (a + 1) % seq.len,
                    t.fract() as f32,
                ));
            }
            Op::Traversal(input) => {
                if let Some(sample) = signals.traversal {
                    self.tasks.push(Task::Traversal(sample));
                } else {
                    self.emit(input, depth);
                }
            }
            Op::Blend { base, start, end } => {
                let (input, layers) = signals.visible_layers(base, &self.graph.layers[start..end]);
                self.emit(input, depth);
                for layer in layers {
                    let weight = signals.weight(layer.weight);
                    if weight <= 0. {
                        continue;
                    }
                    self.tasks.push(Task::Push);
                    self.stats.blend_depth = self.stats.blend_depth.max(depth + 1);
                    self.emit(layer.input, depth + 1);
                    self.tasks.push(Task::Blend(weight, layer.mask));
                }
            }
            Op::Decorate(input) => self.emit(input, depth),
            op => {
                let (input, task, enabled) = match op {
                    Op::Inertialize(i) => (i, Task::Inertialize, signals.inertializing),
                    Op::FootIk(i) => (i, Task::FootIk, signals.grounded),
                    Op::UpperBody(i) => (i, Task::UpperBody, signals.overlay),
                    Op::DoubleJump(i) => (
                        i,
                        Task::DoubleJump,
                        self.instance.graph.state == AnimState::DoubleJump,
                    ),
                    Op::Hit(i) => (i, Task::Hit, signals.hit > 0.),
                    _ => unreachable!(),
                };
                self.emit(input, depth);
                if enabled {
                    self.tasks.push(task);
                }
            }
        }
        for i in node.decorators.clone() {
            self.tasks.push(Task::Decorator(i));
        }
        if let Some(slot) = node.cache {
            self.tasks.push(Task::Cache(slot));
        }
    }
}

fn pose_slot(poses: &mut Vec<CompactPose>, slot: usize, bones: usize) -> &mut CompactPose {
    if slot >= poses.len() {
        poses.resize_with(slot + 1, || CompactPose::identity(0));
    }
    let pose = &mut poses[slot];
    pose.rotations.resize(bones, glam::Quat::IDENTITY);
    pose
}

impl EvaluationVm {
    pub(crate) fn evaluate(
        &mut self,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> RootMotionDelta {
        let graph = &ctx.bank.graph.evaluation;
        if inst.program.graph_id != graph.id || inst.program.evaluated == inst.last_update.revision
        {
            return inst.last_root_motion;
        }
        let mut root = inst.last_root_motion;
        self.tasks.clear();
        let mut traversal = Traversal {
            graph,
            instance: inst,
            tasks: &mut self.tasks,
            stats: EvaluationStats::default(),
        };
        traversal.emit(graph.root, 0);
        let mut stats = traversal.stats;
        debug_assert_eq!(stats.active, inst.last_update.active);
        stats.newly_relevant = inst.last_update.newly_relevant;
        stats.revision = inst.last_evaluation.revision.wrapping_add(1);
        stats.task_count = self.tasks.len();
        inst.begin_pose(ctx.dt);
        let bones = ctx.bank.bone_names.len();
        let mut depth = 0;
        for &task in &self.tasks {
            match task {
                Task::MotionMatch => {
                    inst.sample_current(ctx.bank);
                    stats.samples += 1;
                }
                Task::Previous => inst
                    .current_pose
                    .copy_from(inst.graph.frozen_pose().unwrap_or(&inst.prev_pose)),
                Task::Reference => {
                    inst.current_pose.hip = glam::Vec3::ZERO;
                    inst.current_pose.rotations.fill(glam::Quat::IDENTITY);
                }
                Task::Traversal(sample) => {
                    ctx.bank.graph.sample_action(sample, &mut inst.current_pose);
                    stats.samples += 1;
                }
                Task::Sequence(a, b, t) => {
                    sample_pose(ctx.bank, a, b, t, inst.mirrored, &mut inst.current_pose);
                    stats.samples += 1;
                }
                Task::Inertialize => stack.inertialization.apply(inst),
                Task::FootIk => FootIkTrait.evaluate(ctx, inst, &mut root),
                Task::UpperBody => UpperBodyOverlayTrait.evaluate(ctx, inst, &mut root),
                Task::DoubleJump => inst.graph.double_jump(ctx.bank, &mut inst.current_pose),
                Task::Hit => inst.graph.apply_hit(ctx.bank, &mut inst.current_pose),
                Task::Decorator(i) => {
                    let binding = &graph.bindings[i];
                    binding.implementation.evaluate(
                        ctx,
                        &inst.program.memory.values[binding.state.clone()],
                        &mut inst.current_pose,
                    );
                }
                Task::Push => {
                    let slot = pose_slot(&mut self.stack, depth, bones);
                    std::mem::swap(slot, &mut inst.current_pose);
                    depth += 1;
                }
                Task::Blend(w, mask) => {
                    depth -= 1;
                    let a = &self.stack[depth];
                    let b = &mut inst.current_pose;
                    let (hip, weights) = match mask {
                        Mask::FullBody => (1., None),
                        Mask::UpperBody => (0., Some(&ctx.bank.upper_body_mask.weights)),
                        Mask::Named(i) => (graph.masks[i].hip, Some(&graph.masks[i].weights)),
                    };
                    b.hip = a.hip.lerp(b.hip, w * hip);
                    for (i, (from, to)) in a.rotations.iter().zip(&mut b.rotations).enumerate() {
                        let alpha = weights.map_or(w, |m| w * m[i]);
                        *to = if alpha <= 0. {
                            *from
                        } else {
                            from.slerp(*to, alpha)
                        };
                    }
                }
                Task::Cache(slot) => {
                    pose_slot(&mut self.cache, slot, bones).copy_from(&inst.current_pose)
                }
                Task::Restore(slot) => inst.current_pose.copy_from(&self.cache[slot]),
            }
        }
        debug_assert_eq!(depth, 0);
        inst.last_evaluation = stats;
        inst.program.evaluated = inst.last_update.revision;
        root
    }
}

#[cfg(test)]
mod tests;
