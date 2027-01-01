//! One immutable steady-state program per graph. Only routing decisions
//! are guarded. Sample cursors and per-frame corrections stay live.

use super::{
    Task,
    lower::{Instruction, Lowering},
};
use crate::program::*;

struct Guard {
    layer: usize,
    default: f32,
    // Muted and fully covering inputs change the topology when edited.
    edge: Option<usize>,
}

pub(in crate::program) struct Template {
    pub(in crate::program) active: NodeSet,
    pub(in crate::program) walk: walk::Walk,
    pub(super) steps: Box<[Instruction]>,
    pub(super) blend_depth: usize,
    pub(super) cache_hits: usize,
    guards: Box<[Guard]>,
    traversal: bool,
    mover: bool,
}

impl Template {
    pub(in crate::program) fn compile(graph: &EvaluationGraph) -> Option<Self> {
        // Stateful callbacks can mutate inputs during Update, even when
        // today's default route doesn't visit the callback itself.
        if graph.order.iter().any(|&id| {
            let node = &graph.nodes[id];
            !node.decorators.is_empty()
                || matches!(
                    node.op,
                    Op::Branch(_) | Op::Operation(_) | Op::PoseHistory(..)
                )
        }) {
            return None;
        }
        let signals = Signals {
            transition: 1.,
            ..Default::default()
        };
        let mut inputs = GraphInputs::default();
        inputs.bind(graph);
        let mut walk = walk::Walk::default();
        walk.reset(graph.nodes.len(), graph.root);
        let mut guards = Vec::new();
        let mut traversal = false;
        let mut mover = false;
        for &id in &graph.order {
            if walk.weights[id] == 0. {
                continue;
            }
            let op = graph.nodes[id].op;
            walk.begin(id);
            walk.resolve(op, &graph.layers, &signals, &inputs);
            walk.finish(id, false);
            match op {
                Op::Mover(_) => mover = true,
                Op::Traversal(_) => traversal = true,
                Op::Blend { start, end, .. } => {
                    collect_guards(
                        &mut guards,
                        graph,
                        start..end,
                        walk.edges.len(),
                        &signals,
                        &inputs,
                    );
                }
                _ => {}
            }
        }
        if guards.iter().any(|guard| guard.edge.is_some()) {
            walk.path = walk::Path::Reweighted;
        }
        let mut stats = EvaluationStats::default();
        let mut steps = Vec::new();
        Lowering::default().schedule(graph, &walk, &[], &mut stats, |step| steps.push(step));
        reuse_cache_slots(&mut steps);
        // Fixed blends are already in the instructions. Only the patchable
        // plan needs edge addresses and parent spans after compilation.
        if walk.path != walk::Path::Reweighted {
            walk.edges = Vec::new();
            walk.spans = Vec::new();
        }
        walk.path = walk::Path::Shared;
        Some(Self {
            active: stats.active,
            walk,
            steps: steps.into_boxed_slice(),
            blend_depth: stats.blend_depth,
            cache_hits: stats.cache_hits,
            guards: guards.into_boxed_slice(),
            traversal,
            mover,
        })
    }

    /// The actor can share the default snapshot, patch just its weights, or
    /// fall back to a live traversal. Never read input pins during Evaluate.
    pub(in crate::program) fn prepare(
        &self,
        graph: &EvaluationGraph,
        signals: &Signals,
        inputs: &GraphInputs,
        walk: &mut walk::Walk,
    ) -> bool {
        use walk::Path;
        if (self.traversal && signals.traversal.is_some())
            || (self.mover && signals.motion.is_some())
        {
            return false;
        }
        let mut sharing = true;
        let mut changed = false;
        for guard in &self.guards {
            let layer = &graph.layers[guard.layer];
            let alpha = signals.weight(layer.weight, inputs);
            if alpha != guard.default {
                if guard.edge.is_none() || alpha <= 0. || layer.covers_base(alpha) {
                    return false;
                }
                sharing = false;
                if walk.path != Path::Reweighted {
                    walk.edges.clone_from(&self.walk.edges);
                    walk.spans.clone_from(&self.walk.spans);
                    walk.path = Path::Reweighted;
                }
            }
            if walk.path == Path::Reweighted
                && let Some(edge) = guard.edge
                && walk.edges[edge].alpha != alpha
            {
                walk.edges[edge].alpha = alpha;
                changed = true;
            }
        }
        if sharing {
            walk.path = Path::Shared;
        } else if changed {
            walk.weights.clear();
            walk.weights.resize(graph.nodes.len(), 0.);
            walk.weights[graph.root] = 1.;
            for &id in &graph.order {
                if walk.weights[id] > 0. {
                    walk.propagate(id, false);
                }
            }
        }
        true
    }
}

fn collect_guards(
    guards: &mut Vec<Guard>,
    graph: &EvaluationGraph,
    layers: Range<usize>,
    mut cursor: usize,
    signals: &Signals,
    inputs: &GraphInputs,
) {
    // Match surviving layers to the flattened edges. Layers
    // behind a covering input cannot invalidate this route.

    for i in layers.rev() {
        let layer = &graph.layers[i];
        let alpha = signals.weight(layer.weight, inputs);
        let covers = layer.covers_base(alpha);
        if alpha > 0. {
            cursor -= 1;
        }
        if !matches!(layer.weight, Weight::Fixed(_)) {
            guards.push(Guard {
                layer: i,
                default: alpha,
                edge: (alpha > 0. && !covers).then_some(cursor),
            });
        }
        if covers {
            break;
        }
    }
}

/// Scan backwards: the last reader claims a slot, and the producer frees
/// it. A store without a consumer on this route can be omitted entirely.
fn reuse_cache_slots(steps: &mut Vec<Instruction>) {
    let mut slots = Vec::<Option<usize>>::new();
    let mut free = Vec::new();
    let mut next = 0;
    steps.reverse();
    steps.retain_mut(|step| {
        match step {
            Instruction::Fixed(Task::Restore(logical)) => {
                if *logical >= slots.len() {
                    slots.resize(*logical + 1, None);
                }
                *logical = *slots[*logical].get_or_insert_with(|| {
                    free.pop().unwrap_or_else(|| {
                        let id = next;
                        next += 1;
                        id
                    })
                });
            }
            Instruction::Fixed(Task::Cache(logical)) => {
                if let Some(slot) = slots.get_mut(*logical).and_then(Option::take) {
                    free.push(slot);
                    *logical = slot;
                } else {
                    return false;
                }
            }
            _ => {}
        }
        true
    });
    steps.reverse();
}
