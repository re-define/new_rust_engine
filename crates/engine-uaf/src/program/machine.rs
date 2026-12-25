//! Hierarchical UE6 UAF StateTree & StateMachine selection.
//! Supports enter conditions, child selection behaviors (`TrySelectChildrenInOrder` /
//! `TryEnter`), state tasks (`SetVariable`, `EmitEvent`, `EmitNotify`, custom
//! `StateTreeTask`), re-entry tracking (`elapsed_s` vs `time_ignoring_reentry_s`),
//! transition triggers (`OnTick`, `OnEvent`, `OnStateCompleted`), and transition
//! blend payloads (`Live`, `Freeze`, `Inertial`, `DeadBlend`, `MeshSpace`).
mod condition;
use super::{
    BlendCurve, BlendMethod, EvaluationGraph, Parameter, TraitUpdate, UafInstance,
    branch::{Branch, Driver, Route},
    parameters::Layout,
    registry::{StateTaskContext, StateTreeTask, TraitRegistry},
};
use anyhow::{Context, Result, ensure};
pub(in crate::program) use condition::{Condition, ConditionEval};
use serde::Deserialize;
use std::{collections::HashMap, sync::Arc};

/// UE6 `EStateTreeSelectionBehavior` governing how parent states select descendants.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SelectionBehavior {
    #[default]
    TrySelectChildrenInOrder,
    TryEnter,
}

/// When a `StateTree` task fires during a state's lifecycle.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskTrigger {
    #[default]
    OnEnter,
    OnTick,
    OnExit,
}

/// Trigger mode for a StateTree transition (mirrors UE6 `EStateTreeTransitionTrigger`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransitionTrigger {
    #[default]
    OnTick,
    OnEvent,
    OnStateCompleted,
}

/// Transition blend payload (mirrors UE6 `FUAFStateTreeTransitionBlendPayload`).
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransitionPayloadSpec {
    pub blend_s: f32,
    pub curve: BlendCurve,
    pub method: BlendMethod,
    pub rotation_space: crate::BlendRotationSpace,
}

/// Authored task attached to a StateTree state.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum StateTaskSpec {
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

enum CompiledTask {
    SetVariable {
        when: TaskTrigger,
        parameter: usize,
        value: Parameter,
    },
    EmitEvent {
        when: TaskTrigger,
        event: usize,
    },
    EmitNotify {
        when: TaskTrigger,
        name: Arc<str>,
    },
    Custom(Arc<dyn StateTreeTask>),
}

/// Side effects emitted by StateTree tasks and Chooser output parameters during a walk,
/// applied immediately back onto `GraphInputs` / `Clocks` right after the node updates.
#[derive(Clone, Debug, Default)]
pub(in crate::program) struct GraphEffects {
    pub param_writes: Vec<(usize, Parameter)>,
    pub event_pulses: Vec<usize>,
    pub notifies: Vec<(Arc<str>, Arc<str>)>,
    pub sequence_rates: Vec<(usize, f32)>,
    pub mirrored: Option<bool>,
}

impl GraphEffects {
    #[inline]
    pub fn clear(&mut self) {
        self.param_writes.clear();
        self.event_pulses.clear();
        self.notifies.clear();
        self.sequence_rates.clear();
        self.mirrored = None;
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StateSpec {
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
pub(super) struct EdgeSpec {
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

struct Edge {
    target: usize,
    when: Option<Condition<usize>>,
    trigger: TransitionTrigger,
    reenter: bool,
    priority: i32,
    blend_s: Option<f32>,
    curve: Option<BlendCurve>,
    method: Option<BlendMethod>,
    rotation_space: Option<crate::BlendRotationSpace>,
}

struct State {
    name: Arc<str>,
    path: Vec<usize>,
    /// Index into `Branch::inputs` if this is a leaf state with an animation subgraph.
    input: Option<usize>,
    /// Compiled graph node index of `input` (for automatic active-sequence queries).
    node_id: Option<usize>,
    /// Direct children in authored selection priority order (with `initial` placed first if set).
    children: Vec<usize>,
    selection_behavior: SelectionBehavior,
    enter_conditions: Vec<Condition<usize>>,
    tasks: Vec<CompiledTask>,
    default_transition: TransitionPayloadSpec,
    edges: Vec<Edge>,
}

struct Transition {
    target: usize,
    payload: TransitionPayloadSpec,
    reenter: bool,
}

pub(super) struct Machine {
    name: Arc<str>,
    entry: usize,
    states: Vec<State>,
    global: Vec<Edge>,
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
        let lookup = |name: &str| {
            names
                .get(name)
                .copied()
                .with_context(|| format!("unknown state '{name}'"))
        };

        // Precompute direct child lists in authored order.
        let mut children_by_state = vec![Vec::new(); states.len()];
        for (i, s) in states.iter().enumerate() {
            if let Some(p) = &s.parent {
                let parent = lookup(p)?;
                children_by_state[parent].push(i);
            }
        }
        // If a parent declares `initial`, ensure it is a direct child and place it first
        // so `TrySelectChildrenInOrder` checks `initial` before remaining siblings.
        for (i, s) in states.iter().enumerate() {
            if let Some(initial) = &s.initial {
                let init_idx = lookup(initial)?;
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

        let has_children: Vec<bool> = children_by_state.iter().map(|c| !c.is_empty()).collect();
        let mut inputs = Vec::new();
        let mut compiled = Vec::with_capacity(states.len());
        for (i, s) in states.iter().enumerate() {
            let mut path = vec![i];
            let mut current = s;
            while let Some(p) = &current.parent {
                let parent = lookup(p)?;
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
                (Some(input), None, false)
                    if s.selection_behavior == SelectionBehavior::TryEnter =>
                {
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

        // Bind enter_conditions and state tasks (consuming `states`).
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
            let target = lookup(&e.to)?;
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
                compiled[lookup(&e.from)?].edges.push(edge);
            }
        }
        for edges in compiled
            .iter_mut()
            .map(|s| &mut s.edges)
            .chain([&mut global])
        {
            edges.sort_by_key(|edge| std::cmp::Reverse(edge.priority));
        }

        let entry_id = lookup(entry)?;
        let machine = Self {
            name: name.into(),
            entry: entry_id,
            states: compiled,
            global,
        };
        Ok(Branch {
            inputs,
            driver: Driver::Machine(machine),
        })
    }

    fn active_sequence_of(&self, state_idx: usize, graph: &EvaluationGraph) -> Option<usize> {
        let node_id = self.states.get(state_idx)?.node_id?;
        match graph.nodes.get(node_id)?.op {
            super::Op::Sequence(seq) => Some(seq),
            _ => None,
        }
    }

    /// Resolve a target state into a concrete enterable leaf state, honoring UE6
    /// StateTree `enter_conditions` and `selection_behavior`.
    fn resolve_enterable(&self, target: usize, eval: &ConditionEval<'_, '_>) -> Option<usize> {
        let state = &self.states[target];
        if !state.enter_conditions.iter().all(|c| c.matches(eval)) {
            return None;
        }
        if state.selection_behavior == SelectionBehavior::TryEnter && state.input.is_some() {
            return Some(target);
        }
        if !state.children.is_empty() {
            for &child in &state.children {
                if let Some(leaf) = self.resolve_enterable(child, eval) {
                    return Some(leaf);
                }
            }
            // Fallback to own input if `TryEnter` or hybrid parent had an input.
            return state.input.map(|_| target);
        }
        state.input.map(|_| target)
    }

    fn pick_payload(&self, edge: &Edge, resolved_leaf: usize) -> TransitionPayloadSpec {
        let def = self.states[resolved_leaf].default_transition;
        TransitionPayloadSpec {
            blend_s: edge.blend_s.unwrap_or(def.blend_s),
            curve: edge.curve.unwrap_or(def.curve),
            method: edge.method.unwrap_or(def.method),
            rotation_space: edge.rotation_space.unwrap_or(def.rotation_space),
        }
    }

    fn transition(
        &self,
        path: &[ActiveState],
        base_eval: &ConditionEval<'_, '_>,
    ) -> Option<Transition> {
        let leaf = path.last()?;
        let active_seq = self.active_sequence_of(leaf.index, base_eval.graph);
        let completed = active_seq
            .and_then(|s| base_eval.info.inputs.finished.get(s).copied())
            .unwrap_or(false);
        let any_event = base_eval.info.inputs.events.iter().any(|&e| e);
        let mut winner: Option<(i32, Transition)> = None;

        // Stable ties: deepest state, ancestors, then global.
        for (edges, elapsed, ignoring) in path
            .iter()
            .rev()
            .map(|s| {
                (
                    &self.states[s.index].edges,
                    s.elapsed_s,
                    s.time_ignoring_reentry_s,
                )
            })
            .chain([(&self.global, leaf.elapsed_s, leaf.time_ignoring_reentry_s)])
        {
            let eval = ConditionEval {
                elapsed_s: elapsed,
                time_ignoring_reentry_s: ignoring,
                active_sequence: active_seq,
                ..*base_eval
            };
            for edge in edges {
                if winner.as_ref().is_some_and(|(p, _)| *p >= edge.priority) {
                    break;
                }
                if edge.trigger == TransitionTrigger::OnStateCompleted && !completed {
                    continue;
                }
                if edge.trigger == TransitionTrigger::OnEvent && !any_event {
                    continue;
                }
                if let Some(cond) = &edge.when
                    && !cond.matches(&eval)
                {
                    continue;
                }
                let Some(resolved) = self.resolve_enterable(edge.target, &eval) else {
                    continue;
                };
                if resolved == leaf.index && !edge.reenter {
                    continue;
                }
                let payload = self.pick_payload(edge, resolved);
                winner = Some((
                    edge.priority,
                    Transition {
                        target: resolved,
                        payload,
                        reenter: edge.reenter,
                    },
                ));
                break;
            }
        }
        winner.map(|(_, transition)| transition)
    }

    fn run_tasks(
        &self,
        state_idx: usize,
        trigger: TaskTrigger,
        info: &TraitUpdate<'_, '_>,
        elapsed_s: f32,
        time_ignoring_reentry_s: f32,
        effects: &mut GraphEffects,
    ) {
        let state = &self.states[state_idx];
        if state.tasks.is_empty() {
            return;
        }
        let ctx = StateTaskContext {
            update: info,
            machine: &self.name,
            state: &state.name,
            elapsed_s,
            time_ignoring_reentry_s,
        };
        for task in &state.tasks {
            match task {
                CompiledTask::SetVariable {
                    when,
                    parameter,
                    value,
                } if *when == trigger => {
                    effects.param_writes.push((*parameter, *value));
                }
                CompiledTask::EmitEvent { when, event } if *when == trigger => {
                    effects.event_pulses.push(*event);
                }
                CompiledTask::EmitNotify { when, name } if *when == trigger => {
                    effects.notifies.push((self.name.clone(), name.clone()));
                }
                CompiledTask::Custom(custom) => match trigger {
                    TaskTrigger::OnEnter => custom.on_enter(&ctx),
                    TaskTrigger::OnTick => custom.on_tick(&ctx),
                    TaskTrigger::OnExit => custom.on_exit(&ctx),
                },
                _ => {}
            }
        }
    }

    fn enter(
        &self,
        route: &mut Route,
        transition: Transition,
        info: &TraitUpdate<'_, '_>,
        changes: &mut Vec<StateChange>,
        effects: &mut GraphEffects,
    ) {
        let Transition {
            target,
            payload,
            reenter,
        } = transition;
        let dest = &self.states[target];
        let path = &mut route.path;
        let prev_ignoring = if reenter {
            path.0
                .last()
                .filter(|s| s.index == target)
                .map(|s| s.time_ignoring_reentry_s)
        } else {
            None
        };
        let mut shared = path
            .0
            .iter()
            .zip(&dest.path)
            .take_while(|(s, i)| s.index == **i)
            .count();
        if reenter && shared == dest.path.len() && shared > 0 {
            shared -= 1;
        }

        // Run OnExit tasks deepest-first before truncating.
        for s in path.0[shared..].iter().rev() {
            self.run_tasks(
                s.index,
                TaskTrigger::OnExit,
                info,
                s.elapsed_s,
                s.time_ignoring_reentry_s,
                effects,
            );
        }
        path.truncate(shared, changes);

        for &index in &dest.path[shared..] {
            let state = self.states[index].name.clone();
            let ignoring = if index == target {
                prev_ignoring.unwrap_or(0.)
            } else {
                0.
            };
            changes.push(StateChange {
                machine: self.name.clone(),
                state: state.clone(),
                kind: StateChangeKind::Enter,
            });
            path.0.push(ActiveState {
                machine: self.name.clone(),
                state,
                index,
                elapsed_s: 0.,
                time_ignoring_reentry_s: ignoring,
            });
            self.run_tasks(index, TaskTrigger::OnEnter, info, 0., ignoring, effects);
        }
        route.select_transition(
            dest.input.expect("resolved leaf"),
            payload.blend_s,
            payload.curve,
            payload.method,
            payload.rotation_space,
        );
    }

    pub fn update(
        &self,
        route: &mut Route,
        eval: &ConditionEval<'_, '_>,
        changes: &mut Vec<StateChange>,
        effects: &mut GraphEffects,
    ) {
        let dt = eval.info.ctx.dt.max(0.);
        for s in &mut route.path.0 {
            s.elapsed_s += dt;
            s.time_ignoring_reentry_s += dt;
        }
        if route.path.0.is_empty() {
            let target = self
                .resolve_enterable(self.entry, eval)
                .unwrap_or_else(|| self.fallback_leaf(self.entry));
            self.enter(
                route,
                Transition {
                    target,
                    payload: TransitionPayloadSpec::default(),
                    reenter: false,
                },
                eval.info,
                changes,
                effects,
            );
        }
        if let Some(transition) = self.transition(&route.path.0, eval) {
            self.enter(route, transition, eval.info, changes, effects);
        }
        // Tick all active states from root to leaf.
        for s in &route.path.0 {
            self.run_tasks(
                s.index,
                TaskTrigger::OnTick,
                eval.info,
                s.elapsed_s,
                s.time_ignoring_reentry_s,
                effects,
            );
        }
        route.advance(dt);
    }

    /// Fallback descending to the first concrete leaf when all entry conditions fail at startup.
    fn fallback_leaf(&self, start: usize) -> usize {
        let mut id = start;
        while self.states[id].input.is_none() {
            if let Some(&first) = self.states[id].children.first() {
                id = first;
            } else {
                break;
            }
        }
        id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateChangeKind {
    Enter,
    Exit,
}
#[derive(Clone, Debug)]
pub struct StateChange {
    pub machine: Arc<str>,
    pub state: Arc<str>,
    pub kind: StateChangeKind,
}
#[derive(Clone, Debug)]
pub struct ActiveState {
    pub machine: Arc<str>,
    pub state: Arc<str>,
    pub elapsed_s: f32,
    /// Accumulated time in this state preserved across `reenter: true` self-transitions
    /// (mirrors UE6 `FUAFAnimationTaskRuntimeData::TimeIgnoringReentry`).
    pub time_ignoring_reentry_s: f32,
    index: usize,
}
#[derive(Clone, Debug, Default)]
pub(super) struct ActivePath(Vec<ActiveState>);
impl ActivePath {
    pub fn truncate(&mut self, keep: usize, changes: &mut Vec<StateChange>) {
        for s in self.0.drain(keep..).rev() {
            changes.push(StateChange {
                machine: s.machine,
                state: s.state,
                kind: StateChangeKind::Exit,
            });
        }
    }
}

impl UafInstance {
    /// Last update's enter/exit events, including deactivation and graph replacement.
    pub fn state_changes(&self) -> &[StateChange] {
        self.simulation
            .as_ref()
            .map_or(&self.program.changes, |s| &s.changes)
    }
    /// Active hierarchy, from root to leaf. Empty if the machine is irrelevant.
    pub fn active_states(&self, machine: &str) -> &[ActiveState] {
        self.program
            .routes
            .iter()
            .find_map(|route| {
                let path = &route.path.0;
                (path.first()?.machine.as_ref() == machine).then_some(path.as_slice())
            })
            .unwrap_or_default()
    }
}
