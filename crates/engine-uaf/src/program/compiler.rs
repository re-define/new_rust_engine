mod branch_nodes;
mod link;
mod node;
mod pose_nodes;
mod spec;

use super::*;
use anyhow::{Context, Result, ensure};
use node::GraphBuilder;
pub(crate) use spec::GraphCompileEnv;
use spec::{Definition, Description, MaskSpec, NamedNode};
use std::{
    collections::{BTreeMap, HashMap},
    sync::atomic::{AtomicU64, Ordering},
};

#[inline]
fn is_unit_weight(v: &f32) -> bool {
    (0.0..=1.0).contains(v)
}

impl EvaluationGraph {
    #[cfg(test)]
    pub(crate) fn compile(
        json: &[u8],
        clips: &[(Range<usize>, String)],
        cycles: &[Option<glam::Vec2>],
        bones: &[String],
        registry: &TraitRegistry,
    ) -> Result<Self> {
        let abs = crate::create_default_bindings(bones, None)?;
        let schema = crate::AttributeSchema::bake(&abs.set_binding, bones, None, &[]);
        Self::compile_with_env(
            json,
            GraphCompileEnv {
                clips,
                cycles,
                bones,
                registry,
                abstract_skeleton: Some(&abs),
                attribute_schema: Some(&schema),
            },
        )
    }

    pub(crate) fn compile_with_env(json: &[u8], env: GraphCompileEnv<'_>) -> Result<Self> {
        Self::compile_graph(serde_json::from_slice(json)?, env, None)
    }

    fn compile_graph(
        mut description: Description,
        env: GraphCompileEnv<'_>,
        inherited: Option<&Arc<values::Schema>>,
    ) -> Result<Self> {
        link::expand(&mut description.nodes, &description.subgraphs)?;
        static NEXT_GRAPH: AtomicU64 = AtomicU64::new(1);
        let graph_id = NEXT_GRAPH.fetch_add(1, Ordering::Relaxed);
        let schema = if let Some(parent) = inherited {
            ensure!(
                description.channels.is_empty(),
                "owned graphs inherit channels from their parent"
            );
            parent.clone()
        } else {
            values::Schema::compile(
                graph_id,
                description.channels,
                env.bones,
                env.label_binding(),
            )?
        };

        let n = description.nodes.len();
        ensure!(n > 0, "empty pose graph");
        let mut handles = HashMap::with_capacity(n);
        for (i, node) in description.nodes.iter().enumerate() {
            ensure!(
                !node.id.trim().is_empty() && handles.insert(node.id.clone(), i).is_none(),
                "empty or duplicate pose node '{}'",
                node.id
            );
        }
        let root = *handles
            .get(&description.root)
            .context("unknown pose graph root")?;

        let compiled_masks = compile_masks(description.masks, env)?;
        let mut layout = parameters::Layout::compile(description.parameters)?;
        for node in &description.nodes {
            if matches!(node.op, Definition::Sequence { .. }) {
                layout.add_sequence(&node.id);
            }
        }

        let mut builder = GraphBuilder::new(n, env, schema, &handles, &compiled_masks.ids, layout);
        for (index, node) in description.nodes.into_iter().enumerate() {
            builder.compile_node(index, node)?;
        }

        let order = topological_order_and_caches(
            root,
            &mut builder.edges,
            &mut builder.layers,
            &mut builder.nodes,
        )?;
        let has_inertialization = order
            .iter()
            .any(|&id| matches!(builder.nodes[id].op, Op::Modify(_, Modifier::Inertialize)));
        let groups = timeline::compile(&mut builder.sequences)?;
        let history_minimum = compute_history_minimum(
            description.history,
            &builder.history_nodes,
            &builder.bindings,
            &builder.operations,
        );
        let mut graph = Self {
            id: graph_id,
            template: None,
            schema: builder.schema,
            operations: builder.operations,
            nodes: builder.nodes,
            root,
            order,
            layers: builder.layers,
            stacks: builder.stacks,
            masks: compiled_masks.masks,
            sequences: builder.sequences,
            groups,
            layout: builder.layout,
            actions: mover::Actions::compile(description.mover_actions, env.clips)?,
            branches: builder.branches,
            bindings: builder.bindings.into(),
            state_size: builder.state_size,
            matching: builder.matching,
            slots: builder.slots,
            feet: builder.feet,
            has_inertialization,
            footsteps: builder.footsteps,
            history_nodes: builder.history_nodes,
            align_nodes: builder.align_nodes,
            offset_root_nodes: builder.offset_root_nodes,
            steering_nodes: builder.steering_nodes,
            strafe_nodes: builder.strafe_nodes,
            injection_sites: builder.injection_sites,
            history: description.history.unwrap_or_default(),
            history_minimum,
        };
        graph.template = vm::Template::compile(&graph);
        Ok(graph)
    }
}

struct CompiledMasks {
    masks: Vec<CompiledMask>,
    ids: HashMap<String, Option<Mask>>,
}

fn compile_masks(
    specs: BTreeMap<String, MaskSpec>,
    env: GraphCompileEnv<'_>,
) -> Result<CompiledMasks> {
    let label_binding = env.label_binding();
    let mut masks = Vec::new();
    let mut mask_ids = HashMap::new();
    for (name, spec) in specs {
        ensure!(
            !name.trim().is_empty() && name != "full_body" && name != "upper_body",
            "invalid or reserved mask '{name}'"
        );
        ensure!(
            is_unit_weight(&spec.default)
                && is_unit_weight(&spec.hip)
                && spec.bones.values().all(is_unit_weight)
                && spec.sets.values().all(is_unit_weight)
                && spec.labels.values().all(is_unit_weight),
            "invalid mask weight in {name}"
        );
        let mut weights = vec![spec.default; env.bones.len()];
        if !spec.sets.is_empty() {
            let abs = env
                .abstract_skeleton
                .context("abstract skeleton required for set-based blend mask")?;
            let attr_schema = env
                .attribute_schema
                .context("attribute schema required for set-based blend mask")?;
            let overrides: HashMap<String, f32> = spec.sets.into_iter().collect();
            let abstract_mask = crate::AbstractBlendMask::from_set_weights(
                abs.set_collection.clone(),
                spec.default,
                &overrides,
            )?;
            let mut bundle = crate::WeightValueBundle::new(env.bones.len(), spec.default);
            abstract_mask.populate_weights_bundle(attr_schema, 0, &mut bundle);
            weights = bundle.bone_weights;
        }
        for (label, w) in spec.labels {
            let i = label_binding
                .and_then(|lb| lb.resolve_bone_index(&label, env.bones))
                .with_context(|| format!("unknown abstract label {label} in {name}"))?;
            weights[i] = w;
        }
        for (bone, w) in spec.bones {
            let i =
                crate::abstract_skeleton::resolve_bone_or_label(label_binding, &bone, env.bones)
                    .with_context(|| format!("unknown bone {bone} in {name}"))?;
            weights[i] = w;
        }
        // Fold the two endpoints only. An all-zero mask must not
        // start a clock, take leadership, or generate hidden events.
        let mask = if spec.hip == 0. && weights.iter().all(|&w| w == 0.) {
            None
        } else if spec.hip == 1. && weights.iter().all(|&w| w == 1.) {
            Some(Mask::FullBody)
        } else {
            let id = masks.len();
            masks.push(CompiledMask {
                hip: spec.hip,
                weights,
            });
            Some(Mask::Named(id))
        };
        mask_ids.insert(name, mask);
    }
    Ok(CompiledMasks {
        masks,
        ids: mask_ids,
    })
}

fn topological_order_and_caches(
    root: usize,
    edges: &mut [Vec<usize>],
    layers: &mut Vec<Layer>,
    nodes: &mut [Node],
) -> Result<Vec<usize>> {
    let n = nodes.len();
    // Explicit DFS frames avoid stack overflow on deep valid pipelines.
    let mut order = Vec::with_capacity(n);
    let mut state = vec![0u8; n];
    let mut pending = vec![(root, 0usize)];
    state[root] = 1;
    while let Some((i, next)) = pending.last_mut() {
        if let Some(&child) = edges[*i].get(*next) {
            *next += 1;
            ensure!(state[child] != 1, "pose cycle at {}", nodes[child].name);
            if state[child] == 0 {
                state[child] = 1;
                pending.push((child, 0));
            }
        } else {
            state[*i] = 2;
            order.push(*i);
            pending.pop();
        }
    }
    order.reverse();
    for (i, node) in nodes.iter().enumerate() {
        ensure!(state[i] == 2, "unreachable pose node {}", node.name);
    }
    // Validate the authored graph first: even a muted input must resolve
    // and cannot hide a cycle. Preserve node IDs for diagnostics and ports.
    fold_layers(nodes, edges, layers);
    let mut parents = vec![0usize; n];
    let mut next_cache = 0;
    order.retain(|&id| {
        if id != root && parents[id] == 0 {
            return false;
        }
        if parents[id] > 1 {
            nodes[id].cache = Some(next_cache);
            next_cache += 1;
        }
        for &child in &edges[id] {
            parents[child] += 1;
        }
        true
    });
    Ok(order)
}

/// Exactly the same occlusion rule as the live layer walk. Masks, additive
/// layers and the dynamic part of a stack cannot replace their base.
fn fold_layers(nodes: &mut [Node], edges: &mut [Vec<usize>], layers: &mut Vec<Layer>) {
    let mut source = std::mem::take(layers).into_iter();
    for (node, children) in nodes.iter_mut().zip(edges) {
        let Op::Blend {
            mut base,
            start,
            end,
            dynamic,
        } = node.op
        else {
            continue;
        };
        let first = layers.len();
        for layer in source.by_ref().take(end - start) {
            if let Weight::Fixed(alpha) = layer.weight {
                if alpha == 0. {
                    continue;
                }
                if layer.covers_base(alpha) {
                    layers.truncate(first);
                    base = layer.input;
                    continue;
                }
            }
            layers.push(layer);
        }
        children.clear();
        children.push(base);
        children.extend(layers[first..].iter().map(|layer| layer.input));
        node.op = if first == layers.len() && dynamic.is_none() {
            Op::Decorate(base)
        } else {
            Op::Blend {
                base,
                start: first,
                end: layers.len(),
                dynamic,
            }
        };
    }
    debug_assert!(source.next().is_none());
}

fn compute_history_minimum(
    history: Option<PoseStage>,
    history_nodes: &[PoseHistoryNode],
    bindings: &[registry::Binding],
    operations: &[operation::Operation],
) -> crate::HistoryScope {
    // A stage explicitly authored by the graph is itself a request to
    // expose every joint. Otherwise combine the declared readers once.
    if history.is_some() || !history_nodes.is_empty() {
        crate::HistoryScope::Full
    } else {
        bindings
            .iter()
            .map(|b| match &b.implementation {
                registry::Handler::General(t) => t.history_scope(),
                registry::Handler::Pose(t) => t.history_scope(),
            })
            .chain(
                operations
                    .iter()
                    .map(|op| op.implementation.history_scope()),
            )
            .max()
            .unwrap_or_default()
    }
}
