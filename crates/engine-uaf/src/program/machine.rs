//! Hierarchical, data-driven state selection. Logical state lifetime and
//! pose relevance are separate: outgoing poses can finish their blend.
mod condition;
use super::{
    TraitUpdate, UafInstance,
    branch::{Branch, Driver, Route},
    parameters::Layout,
};
use anyhow::{Context, Result, ensure};
pub(super) use condition::Condition;
use serde::Deserialize;
use std::{collections::HashMap, sync::Arc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StateSpec {
    name: String,
    pub input: Option<String>,
    parent: Option<String>,
    initial: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EdgeSpec {
    from: String,
    to: String,
    pub when: Condition<String>,
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    blend_s: f32,
    #[serde(default)]
    curve: super::BlendCurve,
}
struct Edge {
    target: usize,
    when: Condition<usize>,
    priority: i32,
    blend_s: f32,
    curve: super::BlendCurve,
}
struct State {
    name: Arc<str>,
    path: Vec<usize>,
    input: Option<usize>,
    edges: Vec<Edge>,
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
        mut child: impl FnMut(&str) -> Result<usize>,
    ) -> Result<Branch> {
        let mut names = HashMap::new();
        for (i, s) in states.iter().enumerate() {
            ensure!(
                !s.name.trim().is_empty()
                    && s.name != "*"
                    && names.insert(s.name.as_str(), i).is_none(),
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
        let mut inputs = Vec::new();
        let mut compiled = Vec::with_capacity(states.len());
        for (i, s) in states.iter().enumerate() {
            let mut path = vec![i];
            let mut current = s;
            while let Some(p) = &current.parent {
                let parent = lookup(p)?;
                ensure!(
                    states[parent].initial.is_some(),
                    "parent {p} must have an initial child"
                );
                ensure!(!path.contains(&parent), "state hierarchy cycle at {p}");
                path.push(parent);
                current = &states[parent];
            }
            path.reverse();
            let input = match (&s.input, &s.initial) {
                (Some(input), None) => {
                    inputs.push(child(input)?);
                    Some(inputs.len() - 1)
                }
                (None, Some(initial)) => {
                    ensure!(
                        states[lookup(initial)?].parent.as_ref() == Some(&s.name),
                        "initial state must be a direct child of {}",
                        s.name
                    );
                    None
                }
                _ => anyhow::bail!("state {} needs exactly one of input or initial", s.name),
            };
            compiled.push(State {
                name: s.name.as_str().into(),
                path,
                input,
                edges: Vec::new(),
            });
        }
        let resolve = |name: &str| -> Result<usize> {
            let mut id = lookup(name)?;
            while let Some(initial) = &states[id].initial {
                id = lookup(initial)?;
            }
            Ok(id)
        };
        let mut global = Vec::new();
        for e in edges {
            ensure!(
                e.blend_s.is_finite() && e.blend_s >= 0.,
                "invalid state blend time"
            );
            let edge = Edge {
                target: resolve(&e.to)?,
                when: e.when.bind(layout)?,
                priority: e.priority,
                blend_s: e.blend_s,
                curve: e.curve,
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
        let machine = Self {
            name: name.into(),
            entry: resolve(entry)?,
            states: compiled,
            global,
        };
        Ok(Branch {
            inputs,
            driver: Driver::Machine(machine),
        })
    }

    fn transition(&self, path: &[ActiveState], info: &TraitUpdate) -> Option<&Edge> {
        let leaf = path.last()?;
        let mut winner: Option<&Edge> = None;
        // Stable ties: deepest state, ancestors, then global. Never consume the
        // same event recursively by entering and immediately leaving a target.
        for (edges, elapsed) in path
            .iter()
            .rev()
            .map(|s| (&self.states[s.index].edges, s.elapsed_s))
            .chain([(&self.global, leaf.elapsed_s)])
        {
            for edge in edges {
                if winner.is_some_and(|w| w.priority >= edge.priority) {
                    break;
                }
                if edge.target != leaf.index && edge.when.matches(info, elapsed) {
                    winner = Some(edge);
                    break;
                }
            }
        }
        winner
    }

    fn enter(
        &self,
        route: &mut Route,
        target: usize,
        blend: f32,
        curve: super::BlendCurve,
        changes: &mut Vec<StateChange>,
    ) {
        let dest = &self.states[target];
        let path = &mut route.path;
        let shared = path
            .0
            .iter()
            .zip(&dest.path)
            .take_while(|(s, i)| s.index == **i)
            .count();
        path.truncate(shared, changes);
        for &index in &dest.path[shared..] {
            let state = self.states[index].name.clone();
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
            });
        }
        route.select(dest.input.expect("resolved leaf"), blend, curve);
    }

    pub fn update(&self, route: &mut Route, info: &TraitUpdate, changes: &mut Vec<StateChange>) {
        let dt = info.ctx.dt.max(0.);
        for s in &mut route.path.0 {
            s.elapsed_s += dt;
        }
        if route.path.0.is_empty() {
            self.enter(route, self.entry, 0., Default::default(), changes);
        }
        if let Some(edge) = self.transition(&route.path.0, info) {
            self.enter(route, edge.target, edge.blend_s, edge.curve, changes);
        }
        route.advance(dt);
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
