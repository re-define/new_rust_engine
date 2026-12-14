//! A shared, validated graph and a worker-local pose program. Names and clip
//! references are resolved only at load time. Each instance owns its clocks.
use crate::{
    AnimState, AnimTrait, CompactPose, FootIkTrait, TraitStack, UafEvalContext, UafInstance,
    UpperBodyOverlayTrait, graph::TraversalSample, traits::sample_pose,
};
use anyhow::{Context, Result, ensure};
use engine_mover::RootMotionDelta;
use serde::Deserialize;
use std::{
    collections::HashMap,
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

const MAX_NODES: usize = u64::BITS as usize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Description {
    root: String,
    nodes: Vec<NamedNode>,
}

#[derive(Deserialize)]
struct NamedNode {
    id: String,
    #[serde(flatten)]
    op: Definition,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Definition {
    MotionMatch,
    Previous,
    Sequence {
        clip: String,
        #[serde(default = "unit_rate")]
        rate: f32,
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
    Blend {
        a: String,
        b: String,
        weight: Weight,
        #[serde(default)]
        mask: Mask,
    },
}

#[derive(Clone, Copy, Default, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mask {
    #[default]
    FullBody,
    UpperBody,
}

fn unit_rate() -> f32 {
    1.
}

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

#[derive(Clone, Copy)]
enum Op {
    MotionMatch,
    Previous,
    Sequence {
        clock: usize,
        start: usize,
        len: usize,
        rate: f32,
    },
    Inertialize(usize),
    FootIk(usize),
    UpperBody(usize),
    Traversal(usize),
    DoubleJump(usize),
    Hit(usize),
    Blend(usize, usize, Weight, Mask),
}

struct Node {
    name: String,
    op: Op,
    cache: Option<usize>,
}

/// Shared by all instances of one motion bank. Handles index the declaration
/// order, so a debugger can decode the relevance bitset without hashing names.
pub struct EvaluationGraph {
    id: u64,
    nodes: Vec<Node>,
    root: usize,
    clocks: usize,
}

impl EvaluationGraph {
    pub(crate) fn changed_since(&self, stats: &EvaluationStats) -> bool {
        self.id != stats.graph_id
    }

    pub(crate) fn compile(json: &[u8], clips: &[(Range<usize>, String)]) -> Result<Self> {
        let description: Description = serde_json::from_slice(json)?;
        let n = description.nodes.len();
        ensure!(
            (1..=MAX_NODES).contains(&n),
            "pose graph needs 1..={MAX_NODES} nodes"
        );
        let mut handles = HashMap::with_capacity(n);
        for (index, node) in description.nodes.iter().enumerate() {
            ensure!(
                !node.id.trim().is_empty() && handles.insert(node.id.as_str(), index).is_none(),
                "empty or duplicate pose node '{}'",
                node.id
            );
        }
        let root = *handles
            .get(description.root.as_str())
            .context("unknown pose graph root")?;
        let mut nodes = Vec::with_capacity(n);
        let mut edges = vec![Vec::new(); n];
        let mut parents = vec![0usize; n];
        let mut clocks = 0;
        for (index, node) in description.nodes.iter().enumerate() {
            let mut child = |name: &str| -> Result<usize> {
                let id = *handles
                    .get(name)
                    .with_context(|| format!("{} references missing input {name}", node.id))?;
                edges[index].push(id);
                parents[id] += 1;
                Ok(id)
            };
            use Definition::*;
            let op = match &node.op {
                MotionMatch => Op::MotionMatch,
                Previous => Op::Previous,
                Sequence { clip, rate } => {
                    ensure!(
                        rate.is_finite() && *rate > 0.,
                        "invalid playback rate for {}",
                        node.id
                    );
                    let (range, _) = clips
                        .iter()
                        .find(|(r, name)| name == clip && !r.is_empty())
                        .with_context(|| format!("{} references unknown clip {clip}", node.id))?;
                    let clock = clocks;
                    clocks += 1;
                    Op::Sequence {
                        clock,
                        start: range.start,
                        len: range.len(),
                        rate: *rate,
                    }
                }
                Inertialize { input } => Op::Inertialize(child(input)?),
                FootIk { input } => Op::FootIk(child(input)?),
                UpperBody { input } => Op::UpperBody(child(input)?),
                Traversal { input } => Op::Traversal(child(input)?),
                DoubleJump { input } => Op::DoubleJump(child(input)?),
                Hit { input } => Op::Hit(child(input)?),
                Blend { a, b, weight, mask } => {
                    if let Weight::Fixed(w) = weight {
                        ensure!((0.0..=1.0).contains(w), "invalid weight for {}", node.id);
                    }
                    Op::Blend(child(a)?, child(b)?, *weight, *mask)
                }
            };
            nodes.push(Node {
                name: node.id.clone(),
                op,
                cache: None,
            });
        }
        fn visit(i: usize, nodes: &[Node], edges: &[Vec<usize>], state: &mut [u8]) -> Result<()> {
            ensure!(state[i] != 1, "pose cycle at {}", nodes[i].name);
            if state[i] == 0 {
                state[i] = 1;
                for &next in &edges[i] {
                    visit(next, nodes, edges, state)?;
                }
                state[i] = 2;
            }
            Ok(())
        }
        let mut state = vec![0; n];
        visit(root, &nodes, &edges, &mut state)?;
        let mut next_cache = 0;
        let mut feet = false;
        for (i, node) in nodes.iter_mut().enumerate() {
            ensure!(state[i] == 2, "unreachable pose node {}", node.name);
            // Locks are actor state, and must have a single writer even with fan-out.
            if matches!(node.op, Op::FootIk(_)) {
                ensure!(!feet, "use one shared foot_ik node per actor");
                feet = true;
            }
            if parents[i] > 1 {
                node.cache = Some(next_cache);
                next_cache += 1;
            }
        }
        static NEXT_GRAPH: AtomicU64 = AtomicU64::new(1);
        Ok(Self {
            id: NEXT_GRAPH.fetch_add(1, Ordering::Relaxed),
            nodes,
            root,
            clocks,
        })
    }

    pub fn active_nodes(&self, mask: u64) -> impl Iterator<Item = &str> {
        self.nodes
            .iter()
            .enumerate()
            .filter_map(move |(i, n)| (mask & (1 << i) != 0).then_some(n.name.as_str()))
    }
}

/// Counters for the most recent pose evaluation, including the active branch
/// and rising edges since the previous evaluation of this actor.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvaluationStats {
    graph_id: u64,
    pub revision: u64,
    pub active: u64,
    pub newly_relevant: u64,
    pub task_count: usize,
    pub samples: usize,
    pub cache_hits: usize,
    pub blend_depth: usize,
}

#[derive(Clone, Copy, Debug)]
enum Task {
    MotionMatch,
    Previous,
    Sequence(usize, usize, f32),
    Traversal(TraversalSample),
    Inertialize,
    FootIk,
    UpperBody,
    DoubleJump,
    Hit,
    Push,
    Blend(f32, Mask),
    Cache(usize),
    Restore(usize),
}

#[derive(Default)]
pub(crate) struct EvaluationVm {
    tasks: Vec<Task>,
    stack: Vec<CompactPose>,
    cache: Vec<CompactPose>,
}

struct Traversal<'a, 'b> {
    graph: &'a EvaluationGraph,
    ctx: &'a UafEvalContext<'b>,
    instance: &'a mut UafInstance,
    tasks: &'a mut Vec<Task>,
    stats: EvaluationStats,
    inertializing: bool,
    foot_ik: bool,
}

impl Traversal<'_, '_> {
    // Depth is bounded by the validated graph. A shared child is emitted once
    // even if several active branches consume the result.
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
        let entering = self.instance.last_evaluation.active & bit == 0;
        if entering {
            self.stats.newly_relevant |= bit;
        }
        match node.op {
            Op::MotionMatch => self.tasks.push(Task::MotionMatch),
            Op::Previous => self.tasks.push(Task::Previous),
            Op::Sequence {
                clock,
                start,
                len,
                rate,
            } => {
                let t = &mut self.instance.sequence_frames[clock];
                *t = if entering {
                    0.
                } else {
                    (*t + self.ctx.dt * self.ctx.bank.fps * rate).rem_euclid(len as f32)
                };
                let a = (t.floor() as usize).min(len - 1);
                self.tasks
                    .push(Task::Sequence(start + a, start + (a + 1) % len, t.fract()));
            }
            Op::Traversal(input) => {
                if let Some(sample) = self
                    .instance
                    .graph
                    .traversal_sample(self.ctx.bank, &self.ctx.physics)
                {
                    self.tasks.push(Task::Traversal(sample));
                } else {
                    self.emit(input, depth);
                }
            }
            Op::Blend(a, b, weight, mask) => {
                let w = match weight {
                    Weight::Fixed(v) => v,
                    Weight::Bound(Signal::Transition) => {
                        self.instance.graph.transition_weight(self.ctx.bank)
                    }
                    Weight::Bound(Signal::Hit) => self.instance.graph.hit_weight,
                    Weight::Bound(Signal::Overlay) => {
                        if self.instance.upper_body_overlay {
                            1.
                        } else {
                            0.
                        }
                    }
                };
                if a == b || w <= 0. {
                    self.emit(a, depth);
                } else if w >= 1. && mask == Mask::FullBody {
                    self.emit(b, depth);
                } else {
                    self.emit(a, depth);
                    self.tasks.push(Task::Push);
                    self.stats.blend_depth = self.stats.blend_depth.max(depth + 1);
                    self.emit(b, depth + 1);
                    self.tasks.push(Task::Blend(w, mask));
                }
            }
            op => {
                let (input, task, enabled) = match op {
                    Op::Inertialize(i) => (i, Task::Inertialize, self.inertializing),
                    Op::FootIk(i) => (i, Task::FootIk, self.ctx.physics.grounded),
                    Op::UpperBody(i) => (i, Task::UpperBody, self.instance.upper_body_overlay),
                    Op::DoubleJump(i) => (
                        i,
                        Task::DoubleJump,
                        self.instance.graph.state == AnimState::DoubleJump,
                    ),
                    Op::Hit(i) => (i, Task::Hit, self.instance.graph.hit_weight > 0.),
                    _ => unreachable!(),
                };
                self.emit(input, depth);
                if enabled {
                    self.foot_ik |= matches!(task, Task::FootIk);
                    self.tasks.push(task);
                }
            }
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
        let mut root = RootMotionDelta::default();
        // Keep the locomotion clock warm for the exit blend. Traversal root
        // motion was already extracted, warped and resolved by the fixed steps.
        stack.matching.advance(ctx, inst, &mut root);
        if ctx.physics.traversal.is_some()
            || ctx.physics.traversal_root.translation != glam::Vec3::ZERO
        {
            root = ctx.physics.traversal_root;
        } else {
            stack.warping.evaluate(ctx, inst, &mut root);
        }
        let inertializing = stack.inertialization.advance(ctx.dt, inst);
        let graph = &ctx.bank.graph.evaluation;
        if graph.changed_since(&inst.last_evaluation) {
            inst.last_evaluation.active = 0;
            inst.sequence_frames.clear();
        }
        inst.sequence_frames.resize(graph.clocks, 0.);
        self.tasks.clear();
        let mut traversal = Traversal {
            graph,
            ctx,
            instance: inst,
            tasks: &mut self.tasks,
            stats: EvaluationStats::default(),
            inertializing,
            foot_ik: false,
        };
        traversal.emit(graph.root, 0);
        if !traversal.foot_ik {
            traversal.instance.foot_lock_world = [None; 2];
            traversal.instance.foot_lock_blend = [0.; 2];
        }
        let mut stats = traversal.stats;
        stats.graph_id = graph.id;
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
                Task::Previous => {
                    inst.current_pose
                        .copy_from(inst.graph.frozen_pose().unwrap_or(&inst.prev_pose));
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
                Task::Push => {
                    let slot = pose_slot(&mut self.stack, depth, bones);
                    std::mem::swap(slot, &mut inst.current_pose);
                    depth += 1;
                }
                Task::Blend(w, mask) => {
                    depth -= 1;
                    let a = &self.stack[depth];
                    let b = &mut inst.current_pose;
                    let weights = match mask {
                        Mask::FullBody => {
                            b.hip = a.hip.lerp(b.hip, w);
                            None
                        }
                        Mask::UpperBody => {
                            // Even at full overlay strength the base owns the hips and legs.
                            b.hip = a.hip;
                            Some(&ctx.bank.upper_body_mask.weights)
                        }
                    };
                    for (i, (from, to)) in a.rotations.iter().zip(&mut b.rotations).enumerate() {
                        let alpha = weights
                            .map_or(w, |m| w * m.get(i).copied().unwrap_or(0.).clamp(0., 1.));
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
        inst.last_root_motion = root;
        root
    }
}

#[cfg(test)]
mod tests;
