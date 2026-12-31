//! Graph-scoped typed pins. Resolve names once, deliver pulses to all relevant
//! consumers in a single Update, retain ordinary values across updates.
use super::{EvaluationGraph, UafInstance};
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Parameter {
    Bool(bool),
    Float(f32),
}
impl Parameter {
    fn valid(self) -> bool {
        !matches!(self, Self::Float(x) if !x.is_finite())
    }
    fn accepts(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other) && other.valid()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ParameterId {
    graph: u64,
    index: usize,
}
#[derive(Clone, Copy, Debug)]
pub struct EventId {
    graph: u64,
    index: usize,
}

#[derive(Default)]
pub(super) struct Layout {
    parameters: BTreeMap<String, usize>,
    defaults: Vec<Parameter>,
    events: BTreeMap<String, usize>,
    sequences: BTreeMap<String, usize>,
}

impl Layout {
    pub fn compile(defaults: BTreeMap<String, Parameter>) -> Result<Self> {
        let mut layout = Self::default();
        for (name, value) in defaults {
            ensure!(
                !name.trim().is_empty() && value.valid(),
                "invalid graph parameter '{name}'"
            );
            layout.parameters.insert(name, layout.defaults.len());
            layout.defaults.push(value);
        }
        Ok(layout)
    }
    pub fn parameter(&self, name: &str, value: Parameter) -> Result<usize> {
        let Some(&index) = self.parameters.get(name) else {
            anyhow::bail!("unknown graph parameter '{name}'")
        };
        ensure!(
            self.defaults[index].accepts(value),
            "wrong parameter type for '{name}'"
        );
        Ok(index)
    }
    pub fn add_sequence(&mut self, name: &str) {
        self.sequences.insert(name.to_owned(), self.sequences.len());
    }
    pub fn sequence(&self, name: &str) -> Result<usize> {
        self.sequences
            .get(name)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("unknown sequence '{name}'"))
    }
    pub fn event(&mut self, name: String) -> Result<usize> {
        ensure!(!name.trim().is_empty(), "empty event name");
        let index = self.events.len();
        Ok(*self.events.entry(name).or_insert(index))
    }
}

#[derive(Clone, Debug, Default)]
pub struct GraphInputs {
    pub(super) graph: u64,
    pub(super) values: Vec<Parameter>,
    pub(super) events: Vec<bool>,
    pub(super) slots: Vec<super::slot::Request>,
    pub(super) finished: Vec<bool>,
    pub(super) proxy_table: Option<std::sync::Arc<super::slot::ProxyTable>>,
    pub(super) parameters_changed: bool,
}
impl GraphInputs {
    pub fn get(&self, id: ParameterId) -> Option<Parameter> {
        (id.graph == self.graph).then(|| self.values[id.index])
    }
    pub(super) fn bind(&mut self, graph: &EvaluationGraph) {
        if self.graph != graph.id {
            self.graph = graph.id;
            self.values.clone_from(&graph.layout.defaults);
            self.finished.clear();
            self.finished.resize(graph.sequences.len(), false);
            self.slots.clear();
            self.slots.resize(graph.slots, Default::default());
            self.events.clear();
            self.events.resize(graph.layout.events.len(), false);
            self.proxy_table = None;
            self.parameters_changed = false;
        }
    }
}

impl EvaluationGraph {
    pub fn parameter(&self, name: &str) -> Option<ParameterId> {
        Some(ParameterId {
            graph: self.id,
            index: *self.layout.parameters.get(name)?,
        })
    }
    pub fn event(&self, name: &str) -> Option<EventId> {
        Some(EventId {
            graph: self.id,
            index: *self.layout.events.get(name)?,
        })
    }
    pub fn set_parameter(
        &self,
        actor: &mut UafInstance,
        id: ParameterId,
        value: Parameter,
    ) -> Result<()> {
        ensure!(
            id.graph == self.id && self.layout.defaults[id.index].accepts(value),
            "foreign parameter handle or invalid value"
        );
        let inputs = &mut actor.program.inputs;
        inputs.bind(self);
        inputs.parameters_changed |= inputs.values[id.index] != value;
        inputs.values[id.index] = value;
        Ok(())
    }
    pub fn trigger(&self, actor: &mut UafInstance, id: EventId) -> Result<()> {
        ensure!(id.graph == self.id, "foreign graph event");
        let inputs = &mut actor.program.inputs;
        inputs.bind(self);
        inputs.events[id.index] = true;
        Ok(())
    }
}
