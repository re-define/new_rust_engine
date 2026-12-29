//! Compilation pass validating and lowering `StateMachine` / `StateTree` specs into a `Branch`.

use super::{
    CompiledTask, Condition, Edge, Machine, SelectionBehavior, State, TaskTrigger,
    TransitionPayloadSpec, TransitionTrigger,
};
use crate::program::{
    BlendCurve, BlendMethod, Parameter,
    branch::{Branch, Driver},
    parameters::Layout,
    registry::TraitRegistry,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::HashMap;

/// Authored task attached to a StateTree state.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum StateTaskSpec {
    /// Mirrors UE6 `FUAFStateTreeSetVariableTask`.
    SetVariable {
        #[serde(default)]
        when: TaskTrigger,
        parameter: String,
        value: Parameter,
    },
    /// Triggers a graph event pulse during state lifecycle.
    EmitEvent {
        #[serde(default)]
        when: TaskTrigger,
        event: String,
    },
    /// Emits an `AnimationNotify::Instant` during state lifecycle.
    EmitNotify {
        #[serde(default)]
        when: TaskTrigger,
        name: String,
    },
    /// Custom Rust `StateTreeTask` registered on `TraitRegistry::register_state_task`.
    Custom {
        name: String,
        #[serde(default)]
        params: serde_json::Value,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::program) struct StateSpec {
    name: String,
    pub input: Option<String>,
    parent: Option<String>,
    initial: Option<String>,
    #[serde(default)]
    selection_behavior: SelectionBehavior,
    #[serde(default)]
    pub enter_conditions: Vec<Condition<String>>,
    #[serde(default)]
    tasks: Vec<StateTaskSpec>,
    #[serde(default)]
    default_transition: Option<TransitionPayloadSpec>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::program) struct EdgeSpec {
    from: String,
    to: String,
    #[serde(default)]
    pub when: Option<Condition<String>>,
    #[serde(default)]
    trigger: TransitionTrigger,
    #[serde(default)]
    reenter: bool,
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    blend_s: Option<f32>,
    #[serde(default)]
    curve: Option<BlendCurve>,
    #[serde(default)]
    method: Option<BlendMethod>,
    #[serde(default)]
    rotation_space: Option<crate::BlendRotationSpace>,
}

fn lookup_state(names: &HashMap<String, usize>, name: &str) -> Result<usize> {
    names
        .get(name)
        .copied()
        .with_context(|| format!("unknown state '{name}'"))
}

fn resolve_children(
    states: &[StateSpec],
    names: &HashMap<String, usize>,
) -> Result<Vec<Vec<usize>>> {
    let mut children_by_state = vec![Vec::new(); states.len()];
    for (i, s) in states.iter().enumerate() {
        if let Some(p) = &s.parent {
            let parent = lookup_state(names, p)?;
            children_by_state[parent].push(i);
        }
    }
    // If a parent declares `initial`, ensure it is a direct child and place it first
    // so `TrySelectChildrenInOrder` checks `initial` before remaining siblings.
    for (i, s) in states.iter().enumerate() {
        if let Some(initial) = &s.initial {
            let init_idx = lookup_state(names, initial)?;
            ensure!(
                states[init_idx].parent.as_ref() == Some(&s.name),
                "initial state must be a direct child of {}",
                s.name
            );
            if let Some(pos) = children_by_state[i].iter().position(|&c| c == init_idx) {
                children_by_state[i].remove(pos);
            }
            children_by_state[i].insert(0, init_idx);
        }
    }
    Ok(children_by_state)
}

fn compile_states(
    states: &[StateSpec],
    names: &HashMap<String, usize>,
    mut children_by_state: Vec<Vec<usize>>,
    child: &mut impl FnMut(&str) -> Result<usize>,
) -> Result<(Vec<State>, Vec<usize>)> {
    let has_children: Vec<bool> = children_by_state.iter().map(|c| !c.is_empty()).collect();
    let mut inputs = Vec::new();
    let mut compiled = Vec::with_capacity(states.len());
    for (i, s) in states.iter().enumerate() {
        let mut path = vec![i];
        let mut current = s;
        while let Some(p) = &current.parent {
            let parent = lookup_state(names, p)?;
            ensure!(
                states[parent].initial.is_some() || has_children[parent],
                "parent {p} must have an initial child"
            );
            ensure!(!path.contains(&parent), "state hierarchy cycle at {p}");
            path.push(parent);
            current = &states[parent];
        }
        path.reverse();
        let (input, node_id) = match (&s.input, &s.initial, !has_children[i]) {
            (Some(input), None, true) => {
                let nid = child(input)?;
                inputs.push(nid);
                (Some(inputs.len() - 1), Some(nid))
            }
            (Some(input), None, false) if s.selection_behavior == SelectionBehavior::TryEnter => {
                let nid = child(input)?;
                inputs.push(nid);
                (Some(inputs.len() - 1), Some(nid))
            }
            (None, Some(_), _) | (None, None, false) => (None, None),
            _ => anyhow::bail!("state {} needs exactly one of input or initial", s.name),
        };
        let default_transition = match s.default_transition {
            Some(spec) => {
                ensure!(
                    spec.blend_s.is_finite() && spec.blend_s >= 0.,
                    "invalid default transition blend_s on state {}",
                    s.name
                );
                spec
            }
            None => TransitionPayloadSpec::default(),
        };
        compiled.push(State {
            name: s.name.as_str().into(),
            path,
            input,
            node_id,
            children: std::mem::take(&mut children_by_state[i]),
            selection_behavior: s.selection_behavior,
            enter_conditions: Vec::new(),
            tasks: Vec::new(),
            default_transition,
            edges: Vec::new(),
        });
    }
    Ok((compiled, inputs))
}

fn bind_state_conditions_and_tasks(
    states: Vec<StateSpec>,
    compiled: &mut [State],
    layout: &mut Layout,
    registry: &TraitRegistry,
) -> Result<()> {
    for (i, s) in states.into_iter().enumerate() {
        for cond in s.enter_conditions {
            compiled[i].enter_conditions.push(cond.bind(layout)?);
        }
        for task in s.tasks {
            let ct = match task {
                StateTaskSpec::SetVariable {
                    when,
                    parameter,
                    value,
                } => CompiledTask::SetVariable {
                    when,
                    parameter: layout.parameter(&parameter, value)?,
                    value,
                },
                StateTaskSpec::EmitEvent { when, event } => CompiledTask::EmitEvent {
                    when,
                    event: layout.event(event)?,
                },
                StateTaskSpec::EmitNotify { when, name } => {
                    ensure!(!name.trim().is_empty(), "empty emit_notify name");
                    CompiledTask::EmitNotify {
                        when,
                        name: name.into(),
                    }
                }
                StateTaskSpec::Custom { name, params } => {
                    CompiledTask::Custom(registry.compile_state_task(&name, params)?)
                }
            };
            compiled[i].tasks.push(ct);
        }
    }
    Ok(())
}

fn compile_edges(
    edges: Vec<EdgeSpec>,
    names: &HashMap<String, usize>,
    compiled: &mut [State],
    layout: &mut Layout,
) -> Result<Vec<Edge>> {
    let mut global = Vec::new();
    for e in edges {
        if let Some(b) = e.blend_s {
            ensure!(b.is_finite() && b >= 0., "invalid state blend time");
        }
        ensure!(
            e.when.is_some() || e.trigger == TransitionTrigger::OnStateCompleted,
            "transition from '{}' to '{}' requires 'when' unless trigger is 'on_state_completed'",
            e.from,
            e.to
        );
        let target = lookup_state(names, &e.to)?;
        let edge = Edge {
            target,
            when: e.when.map(|c| c.bind(layout)).transpose()?,
            trigger: e.trigger,
            reenter: e.reenter,
            priority: e.priority,
            blend_s: e.blend_s,
            curve: e.curve,
            method: e.method,
            rotation_space: e.rotation_space,
        };
        if e.from == "*" {
            global.push(edge);
        } else {
            compiled[lookup_state(names, &e.from)?].edges.push(edge);
        }
    }
    for list in compiled
        .iter_mut()
        .map(|s| &mut s.edges)
        .chain([&mut global])
    {
        list.sort_by_key(|edge| std::cmp::Reverse(edge.priority));
    }
    Ok(global)
}

impl Machine {
    pub fn compile(
        name: &str,
        entry: &str,
        states: Vec<StateSpec>,
        edges: Vec<EdgeSpec>,
        layout: &mut Layout,
        registry: &TraitRegistry,
        mut child: impl FnMut(&str) -> Result<usize>,
    ) -> Result<Branch> {
        let mut names = HashMap::new();
        for (i, s) in states.iter().enumerate() {
            ensure!(
                !s.name.trim().is_empty()
                    && s.name != "*"
                    && names.insert(s.name.clone(), i).is_none(),
                "invalid or duplicate state '{}'",
                s.name
            );
        }
        let children_by_state = resolve_children(&states, &names)?;
        let (mut compiled, inputs) =
            compile_states(&states, &names, children_by_state, &mut child)?;
        bind_state_conditions_and_tasks(states, &mut compiled, layout, registry)?;
        let global = compile_edges(edges, &names, &mut compiled, layout)?;
        let entry_id = lookup_state(&names, entry)?;
        Ok(Branch {
            inputs,
            driver: Driver::Machine(Self {
                name: name.into(),
                entry: entry_id,
                states: compiled,
                global,
            }),
        })
    }
}
