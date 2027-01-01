//! Propagate display demand backwards through the live stack program. Clock
//! updates, motion proposals and notifications have already happened. Plans
//! contain indices only, never actor poses, frame cursors or graph references.
use super::Task;
use crate::program::{EvaluationGraph, Mask};
use crate::{
    BlendRotationSpace, BoneDemand, MotionBank, demand::close_parents, motion_bank::lod::JointPlan,
};
use std::sync::{Arc, Weak};

/// The parts of an instruction that change its data dependencies.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Source,
    Previous,
    Rotation,
    Hip,
    Tracks,
    History,
    Push,
    Cache(usize),
    Restore(usize),
    Blend {
        mask: Mask,
        mesh: bool,
        enabled: bool,
    },
    /// Opaque code may inspect any channel of the accumulator or its stack inputs.
    Full {
        inputs: usize,
        accumulator: bool,
    },
}

impl Task {
    pub(super) fn frozen_inputs(self, graph: &EvaluationGraph) -> Option<usize> {
        match self.access(graph) {
            Access::Full { inputs, .. } => Some(inputs),
            _ => None,
        }
    }

    fn access(self, graph: &EvaluationGraph) -> Access {
        match self {
            Self::Reference | Self::Sequence(_) | Self::Traversal(_) => Access::Source,
            Self::Legs(..) | Self::Overlay(_) | Self::Hit(_) | Self::DoubleJump(_) => {
                Access::Rotation
            }
            Self::Hip(_) => Access::Hip,
            Self::Tracks(_) => Access::Tracks,
            Self::CapturePoseHistory(_) => Access::History,
            Self::Push => Access::Push,
            Self::Cache(i) => Access::Cache(i),
            Self::Restore(i) => Access::Restore(i),
            Self::Blend(w, mask, add, space) => Access::Blend {
                mask,
                mesh: !add && space == BlendRotationSpace::MeshSpace,
                enabled: w > 0.,
            },
            Self::Operation(i) => Access::Full {
                inputs: graph.operations[i].inputs.len(),
                accumulator: false,
            },
            Self::Previous | Self::HoldPrevious => Access::Previous,
            Self::BranchRecord(_) => Access::Full {
                inputs: 1,
                accumulator: true,
            },
            Self::Inertialize
            | Self::BranchApplyCapture(_)
            | Self::OffsetRootBone(_)
            | Self::StrafeWarping(_)
            | Self::InjectionSite(_)
            | Self::Layers(_)
            | Self::Decorator(_) => Access::Full {
                inputs: 0,
                accumulator: true,
            },
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Span {
    start: usize,
    end: usize,
}

impl Span {
    fn empty(self) -> bool {
        self.start == self.end
    }
    fn indices(self) -> std::ops::Range<usize> {
        self.start..self.end
    }
}

#[derive(Default, Clone, Copy)]
struct Need {
    rotations: Span,
    hip: bool,
    values: bool,
}
impl Need {
    fn empty(self) -> bool {
        self.rotations.empty() && !self.hip && !self.values
    }
}

#[derive(Clone, Copy)]
struct Step {
    access: Access,
    run: Option<Span>,
    passthrough: Span,
    restore_left: bool,
}

struct Saved {
    left: Need,
    // When only the left result is needed, the entire stack pair can go
    // away unless a cache write or another side effect survives on the right.
    unused_right: Option<usize>,
}

pub(super) enum Work<'a> {
    Skip,
    RestoreLeft(BoneDemand<'a>),
    Run(BoneDemand<'a>, &'a [usize]),
}

/// Bound extra state to one frozen result per endpoint. Capture only when a
/// downstream blend still has independent work to prune. Multiple opaque
/// dependencies or a direct previous-pose read keep the published result dense.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Output {
    #[default]
    Sparse,
    Freeze(usize),
    Dense,
}

#[derive(Default)]
pub(super) struct Planner {
    output: Output,
    root: Weak<JointPlan>,
    steps: Vec<Step>,
    channels: Vec<usize>,
    saved: Vec<Saved>,
    readers: Vec<Need>,
    scratch: Vec<bool>,
    bones: usize,
}

impl Planner {
    /// Reuse one plan per worker, comparing the exact live dependency shape.
    /// Uniform blends, simple clips and dense reference solves require no plan.
    pub(super) fn prepare<'a>(
        cached: &'a mut Option<Box<Self>>,
        tasks: &[Task],
        graph: &EvaluationGraph,
        bank: &MotionBank,
        plan: &Arc<JointPlan>,
    ) -> (Output, Option<&'a Self>) {
        if cached.as_ref().is_some_and(|p| {
            std::ptr::eq(p.root.as_ptr(), Arc::as_ptr(plan))
                && p.steps.len() == tasks.len()
                && p.steps
                    .iter()
                    .zip(tasks)
                    .all(|(step, task)| step.access == task.access(graph))
        }) {
            let p = cached.as_deref().expect("matching plan");
            return (p.output, Some(p));
        }
        let mut masked = false;
        let mut output = Output::Sparse;
        let mut blend = false;
        for (i, task) in tasks.iter().enumerate().rev() {
            match task.access(graph) {
                Access::Previous => output = Output::Dense,
                Access::Full { .. } => {
                    output = if blend && output == Output::Sparse {
                        Output::Freeze(i)
                    } else {
                        Output::Dense
                    }
                }
                Access::Blend { mask, enabled, .. } => {
                    masked |= mask != Mask::FullBody || !enabled;
                    blend = true;
                }
                _ => {}
            }
        }
        if !masked && !matches!(output, Output::Freeze(_)) {
            return (output, None);
        }
        let p = cached.get_or_insert_with(Default::default);
        p.output = output;
        p.root = Arc::downgrade(plan);
        p.steps.clear();
        p.steps.extend(tasks.iter().map(|task| Step {
            access: task.access(graph),
            run: None,
            passthrough: Span::default(),
            restore_left: false,
        }));
        p.build(graph, bank, plan);
        (output, Some(p))
    }

    pub(super) fn work(&self, i: usize) -> Work<'_> {
        let step = &self.steps[i];
        let Some(span) = step.run else {
            return Work::Skip;
        };
        let demand = if span.indices().len() == self.bones {
            BoneDemand::default()
        } else {
            BoneDemand::sparse(&self.channels[span.indices()])
        };
        if step.restore_left {
            Work::RestoreLeft(demand)
        } else {
            Work::Run(demand, &self.channels[step.passthrough.indices()])
        }
    }

    fn build(&mut self, graph: &EvaluationGraph, bank: &MotionBank, plan: &JointPlan) {
        self.bones = bank.bone_names.len();
        self.channels.clear();
        self.saved.clear();
        self.readers.clear();
        self.scratch.resize(self.bones, false);
        let full = Need {
            rotations: Span {
                start: 0,
                end: self.bones,
            },
            hip: true,
            values: !graph.schema.is_empty(),
        };
        let mut need = full;
        if self.output != Output::Sparse {
            self.channels.extend(0..self.bones);
        }
        if self.output != Output::Dense {
            need.rotations.start = self.channels.len();
            self.channels.extend_from_slice(&plan.channels);
            need.rotations.end = self.channels.len();
        }
        let mut next_live = self.steps.len();
        for i in (0..self.steps.len()).rev() {
            let out = need;
            let mut run = !out.empty();
            let mut rotations = out.rotations;
            match self.steps[i].access {
                Access::Source => need = Need::default(),
                Access::Previous => {
                    need = Need::default();
                    rotations = full.rotations;
                    run = true;
                }
                Access::Rotation => run = !rotations.empty(),
                Access::Hip => run = out.hip,
                Access::Tracks => run = out.values,
                Access::History => {
                    run = true;
                    need.values = true;
                }
                Access::Restore(slot) => {
                    if slot >= self.readers.len() {
                        self.readers.resize(slot + 1, Need::default());
                    }
                    self.readers[slot] = self.union(self.readers[slot], out);
                    need = Need::default();
                }
                Access::Cache(slot) => {
                    // Reaching the producer closes this slot's live interval.
                    // Earlier stores can share the slot but not its consumers.
                    let readers = self
                        .readers
                        .get_mut(slot)
                        .map(std::mem::take)
                        .unwrap_or_default();
                    need = self.union(out, readers);
                    run = !readers.empty();
                    rotations = readers.rotations;
                }
                Access::Blend {
                    mask,
                    mesh,
                    enabled,
                } => {
                    let mut left = out;
                    let (hip, weights) = mask.weights(graph, bank);
                    need.hip &= enabled && hip > 0.;
                    need.values &= enabled && graph.schema.contributes(weights);
                    if mesh && let Some(parents) = bank.bone_parents() {
                        // A child's local result depends on its blended mesh
                        // parent, including parents with zero local weight.
                        rotations = self.ancestors(rotations, parents);
                        left.rotations = rotations;
                    } else if weights.is_some() || !enabled {
                        let (active, copy) = self.split(rotations, weights, enabled);
                        rotations = active;
                        self.steps[i].passthrough = copy;
                    }
                    need.rotations = rotations;
                    run = !need.empty();
                    self.saved.push(Saved {
                        left,
                        unused_right: (!run).then_some(i),
                    });
                }
                Access::Push => {
                    let saved = self.saved.pop().expect("balanced lowered pose stack");
                    need = saved.left;
                    rotations = need.rotations;
                    run = !need.empty();
                    if let Some(end) = saved.unused_right {
                        run &= next_live < end;
                        if run {
                            self.steps[end].restore_left = true;
                            self.steps[end].run = Some(rotations);
                        }
                    }
                }
                Access::Full {
                    inputs,
                    accumulator,
                } => {
                    debug_assert!(self.output != Output::Sparse);
                    self.saved.extend((0..inputs).map(|_| Saved {
                        left: full,
                        unused_right: None,
                    }));
                    need = if accumulator { full } else { Need::default() };
                    rotations = full.rotations;
                    run = true;
                }
            }
            if run {
                self.steps[i].run = Some(rotations);
                next_live = i;
            }
        }
        debug_assert!(self.saved.is_empty());
    }

    /// Partition the output once. The right input only computes positive
    /// weights. Other channels copy from the left without reading stale data.
    fn split(&mut self, out: Span, weights: Option<&[f32]>, enabled: bool) -> (Span, Span) {
        let selected = |j| enabled && weights.is_none_or(|w| w[j] > 0.);
        let start = self.channels.len();
        for i in out.indices() {
            let j = self.channels[i];
            if selected(j) {
                self.channels.push(j);
            }
        }
        let mid = self.channels.len();
        if mid == start {
            return (Span::default(), out);
        }
        if mid - start == out.indices().len() {
            self.channels.truncate(start);
            return (out, Span::default());
        }
        for i in out.indices() {
            let j = self.channels[i];
            if !selected(j) {
                self.channels.push(j);
            }
        }
        (
            Span { start, end: mid },
            Span {
                start: mid,
                end: self.channels.len(),
            },
        )
    }

    fn union(&mut self, a: Need, b: Need) -> Need {
        let rotations = if a.rotations.empty() {
            b.rotations
        } else if b.rotations.empty() || a.rotations == b.rotations {
            a.rotations
        } else {
            self.scratch.fill(false);
            for i in a.rotations.indices().chain(b.rotations.indices()) {
                self.scratch[self.channels[i]] = true;
            }
            self.collect()
        };
        Need {
            rotations,
            hip: a.hip || b.hip,
            values: a.values || b.values,
        }
    }

    fn ancestors(&mut self, channels: Span, parents: &[Option<u16>]) -> Span {
        if channels.empty() || channels.start == 0 {
            return channels;
        }
        self.scratch.fill(false);
        for i in channels.indices() {
            self.scratch[self.channels[i]] = true;
        }
        close_parents(&mut self.scratch, parents);
        self.collect()
    }

    fn collect(&mut self) -> Span {
        let start = self.channels.len();
        self.channels.extend(
            self.scratch
                .iter()
                .enumerate()
                .filter_map(|(j, &keep)| keep.then_some(j)),
        );
        Span {
            start,
            end: self.channels.len(),
        }
    }
}
