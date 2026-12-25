//! Resolve reusable subgraph templates before building topology. Every call
//! owns its own player/trait state. Explicit graph inputs remain shared edges.
use super::{Definition, NamedNode};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Template {
    root: String,
    nodes: Vec<serde_json::Value>,
}

pub(super) fn expand(
    nodes: &mut Vec<NamedNode>,
    templates: &BTreeMap<String, Template>,
) -> Result<()> {
    let mut pending = Vec::new();
    for (index, n) in nodes.iter().enumerate() {
        ensure!(!n.id.contains("::"), "reserved namespace in {}", n.id);
        if matches!(n.op, Definition::Subgraph { .. }) {
            pending.push((index, Vec::<String>::new()));
        }
    }
    while let Some((index, mut callers)) = pending.pop() {
        let caller = &nodes[index];
        let Definition::Subgraph { graph, inputs } = &caller.op else {
            unreachable!()
        };
        ensure!(!callers.contains(graph), "recursive subgraph '{graph}'");
        let source = templates
            .get(graph)
            .with_context(|| format!("unknown subgraph '{graph}'"))?;
        callers.push(graph.clone());
        let prefix = caller.id.clone();
        let mut used = BTreeSet::new();
        let start = nodes.len();
        let mut expanded = Vec::with_capacity(source.nodes.len());
        for value in &source.nodes {
            let mut local: NamedNode = serde_json::from_value(value.clone())?;
            ensure!(
                !local.id.trim().is_empty() && !local.id.contains("::"),
                "bad local node id in {prefix}"
            );
            local.id = format!("{prefix}::{}", local.id);
            if let Definition::GraphInput { name } = &local.op {
                ensure!(
                    !name.trim().is_empty() && used.insert(name.clone()),
                    "invalid or duplicate graph input '{name}'"
                );
                let input = inputs
                    .get(name)
                    .with_context(|| format!("missing graph input {prefix}.{name}"))?;
                local.op = Definition::Alias {
                    input: input.clone(),
                };
            } else {
                local.op.scope(&prefix);
                if matches!(local.op, Definition::Subgraph { .. }) {
                    pending.push((start + expanded.len(), callers.clone()));
                }
            }
            expanded.push(local);
        }
        ensure!(
            used.len() == inputs.len(),
            "unknown graph input for {prefix}"
        );
        nodes[index].op = Definition::Alias {
            input: format!("{prefix}::{}", source.root),
        };
        nodes.extend(expanded);
    }
    Ok(())
}

impl Definition {
    fn scope(&mut self, prefix: &str) {
        let local = |name: &mut String| {
            *name = format!("{prefix}::{name}");
        };
        match self {
            Self::GraphInput { .. } => unreachable!(),
            Self::MotionMatch { .. } | Self::Previous | Self::Reference => {}
            Self::Sequence { timeline, .. } => {
                if let Some(group) = &mut timeline.group
                    && !group.trim().is_empty()
                {
                    local(group);
                }
            }
            Self::Mover { input }
            | Self::Alias { input }
            | Self::Inertialize { input }
            | Self::FootIk { input }
            | Self::UpperBody { input }
            | Self::Traversal { input }
            | Self::DoubleJump { input }
            | Self::Hit { input }
            | Self::OffsetRootBone { input, .. }
            | Self::Steering { input, .. }
            | Self::StrafeWarping { input, .. }
            | Self::InjectionSite { input, .. }
            | Self::TraitStack { input }
            | Self::PoseHistory { input, .. }
            | Self::InteractionAlign { input, .. } => local(input),
            Self::Blend { a, b, .. } => {
                local(a);
                local(b);
            }
            Self::BlendStack { base, layers, .. } => {
                local(base);
                for layer in layers {
                    local(&mut layer.input);
                }
            }
            Self::Operation { inputs, .. } | Self::TraitNode { inputs } => {
                inputs.iter_mut().for_each(local)
            }
            Self::StateMachine {
                states,
                transitions,
                ..
            }
            | Self::StateTree {
                states,
                transitions,
                ..
            } => {
                for edge in transitions {
                    if let Some(when) = &mut edge.when {
                        when.scope(prefix);
                    }
                }
                for state in states {
                    for cond in &mut state.enter_conditions {
                        cond.scope(prefix);
                    }
                    if let Some(input) = &mut state.input {
                        local(input);
                    }
                }
            }
            Self::Subgraph { inputs, .. } => inputs.values_mut().for_each(local),
            Self::Slot { fallback, options }
            | Self::ProxyPlayer {
                fallback, options, ..
            } => {
                local(fallback);
                options.values_mut().for_each(local);
            }
            Self::Chooser { fallback, rows, .. } => {
                local(fallback);
                for row in rows {
                    row.scope(prefix);
                    local(&mut row.input);
                }
            }
        }
    }
}
