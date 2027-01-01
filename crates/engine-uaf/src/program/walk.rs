//! Update resolves all active child edges once. Evaluate traverses exactly that
//! snapshot even if the game changes parameters before a worker picks it up.
use super::{Branch, EvaluationGraph, GraphInputs, Layer, Mask, Op, Signals, branch::Route};
use std::ops::Range;

/// The common small graph uses only the inline word. Large graphs allocate
/// overflow words once, then reuse them while the actor stays bound.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct NodeSet {
    first: u64,
    rest: Vec<u64>,
}
impl Clone for NodeSet {
    fn clone(&self) -> Self {
        Self {
            first: self.first,
            rest: self.rest.clone(),
        }
    }
    fn clone_from(&mut self, other: &Self) {
        self.first = other.first;
        self.rest.clone_from(&other.rest);
    }
}
impl NodeSet {
    pub fn contains(&self, id: usize) -> bool {
        self.word(id / 64) & (1 << (id % 64)) != 0
    }
    pub fn word(&self, index: usize) -> u64 {
        if index == 0 {
            self.first
        } else {
            self.rest.get(index - 1).copied().unwrap_or_default()
        }
    }
    pub fn len(&self) -> usize {
        self.first.count_ones() as usize
            + self
                .rest
                .iter()
                .map(|x| x.count_ones() as usize)
                .sum::<usize>()
    }
    pub fn is_empty(&self) -> bool {
        self.first == 0 && self.rest.iter().all(|w| *w == 0)
    }
    pub(super) fn clear(&mut self, count: usize) {
        self.first = 0;
        self.rest.clear();
        self.rest.resize(count.div_ceil(64).saturating_sub(1), 0);
    }
    pub(super) fn set(&mut self, id: usize, value: bool) {
        let word = if id < 64 {
            &mut self.first
        } else {
            &mut self.rest[id / 64 - 1]
        };
        let bit = 1 << (id % 64);
        if value {
            *word |= bit;
        } else {
            *word &= !bit;
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Edge {
    pub child: usize,
    pub alpha: f32,
    pub mask: Mask,
    pub additive: bool,
    pub rotation_space: crate::BlendRotationSpace,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Path {
    #[default]
    Live,
    Shared,
    Reweighted,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Walk {
    // Latched by Update: parameter writes before Evaluate affect the next walk.
    pub path: Path,
    pub weights: Vec<f32>,
    pub spans: Vec<Range<usize>>,
    pub edges: Vec<Edge>,
}
impl Walk {
    pub fn snapshot<'a>(&'a self, graph: &'a EvaluationGraph) -> &'a Self {
        if self.path == Path::Shared
            && let Some(template) = &graph.template
        {
            &template.walk
        } else {
            self
        }
    }

    pub fn reset(&mut self, count: usize, root: usize) {
        self.path = Path::Live;
        self.weights.clear();
        self.weights.resize(count, 0.);
        self.weights[root] = 1.;
        self.spans.resize(count, 0..0);
        self.edges.clear();
    }
    pub fn children(&self, id: usize) -> &[Edge] {
        &self.edges[self.spans[id].clone()]
    }
    pub fn begin(&mut self, id: usize) {
        self.spans[id].start = self.edges.len();
    }
    pub fn finish(&mut self, id: usize, independent: bool) {
        self.spans[id].end = self.edges.len();
        self.propagate(id, independent);
    }
    pub fn propagate(&mut self, id: usize, independent: bool) {
        let mut remaining = self.weights[id];
        for edge in self.edges[self.spans[id].clone()].iter().rev() {
            let previous = &mut self.weights[edge.child];
            *previous = (*previous + (remaining * edge.alpha).max(f32::MIN_POSITIVE)).min(1.);
            if !independent && !edge.additive && edge.mask == Mask::FullBody {
                remaining *= 1. - edge.alpha;
            }
        }
    }
    pub fn push(&mut self, child: usize) {
        self.edges.push(Edge {
            child,
            alpha: 1.,
            mask: Mask::FullBody,
            additive: false,
            rotation_space: crate::BlendRotationSpace::Local,
        });
    }
    pub fn mix(&mut self, branch: &Branch, route: &Route) {
        let mut sum = 0.;
        let space = route.blend.rotation_space;
        for (child, w) in branch.active(route) {
            sum += w;
            self.edges.push(Edge {
                child,
                alpha: w / sum,
                mask: Mask::FullBody,
                additive: false,
                rotation_space: space,
            });
        }
    }
    /// Both the compiler and the live walk use these edge semantics.
    pub fn resolve(&mut self, op: Op, layers: &[Layer], signals: &Signals, inputs: &GraphInputs) {
        match op {
            Op::MotionMatch | Op::Previous | Op::Reference | Op::Sequence(_) => {}
            Op::Mover(_) if signals.motion.is_some() => {}
            Op::Traversal(_) if signals.traversal.is_some() => {}
            Op::InteractionAlign(i, _)
            | Op::OffsetRootBone(i, _)
            | Op::Steering(i, _)
            | Op::StrafeWarping(i, _)
            | Op::InjectionSite(i, _)
            | Op::Modify(i, _)
            | Op::Mover(i)
            | Op::Traversal(i)
            | Op::Decorate(i) => self.push(i),
            Op::Blend {
                base, start, end, ..
            } => self.layers(base, &layers[start..end], signals, inputs),
            Op::Operation(_) | Op::PoseHistory(..) | Op::Branch(_) => {
                unreachable!("requires a live update")
            }
        }
    }

    fn layers(&mut self, base: usize, layers: &[Layer], signals: &Signals, inputs: &GraphInputs) {
        // A fully covering layer discards all earlier edges, even for clocks
        // and notifications. Partial bone masks retain the previous pose.
        let start = self.edges.len();
        self.push(base);
        for l in layers {
            let alpha = signals.weight(l.weight, inputs);
            if alpha > 0. {
                if l.covers_base(alpha) {
                    self.edges.truncate(start);
                }
                self.edges.push(Edge {
                    child: l.input,
                    alpha,
                    mask: l.mask,
                    additive: l.additive,
                    rotation_space: l.rotation_space,
                });
            }
        }
    }
}
