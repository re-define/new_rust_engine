//! Actor-local injection and ordered Chooser selection share transition and
//! pruning semantics. Slot handles are scoped to a compiled graph generation.
use super::{
    EvaluationGraph, TraitUpdate, UafInstance, branch::Route, machine::Condition,
    parameters::Layout,
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
pub struct SlotSelection {
    graph: u64,
    request: usize,
    target: usize,
}

#[derive(Default, Clone, Copy, Debug)]
pub(super) struct Request {
    target: usize,
    blend_s: f32,
    curve: super::BlendCurve,
}

pub(super) struct Slot {
    pub request: usize,
    pub options: BTreeMap<String, usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Row {
    pub input: String,
    pub when: Condition<String>,
}

pub(super) struct Chooser {
    rows: Vec<Condition<usize>>,
    blend_s: f32,
    curve: super::BlendCurve,
}
impl Chooser {
    pub fn compile(
        rows: Vec<Row>,
        blend_s: f32,
        curve: super::BlendCurve,
        layout: &mut Layout,
        mut child: impl FnMut(&str) -> Result<usize>,
        inputs: &mut Vec<usize>,
    ) -> Result<Self> {
        ensure!(
            !rows.is_empty() && blend_s.is_finite() && blend_s >= 0.,
            "invalid chooser rows or blend time"
        );
        let rows = rows
            .into_iter()
            .map(|row| {
                inputs.push(child(&row.input)?);
                row.when.bind(layout)
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            rows,
            blend_s,
            curve,
        })
    }
    pub fn update(&self, route: &mut Route, info: &TraitUpdate) {
        let elapsed = if info.newly_relevant {
            0.
        } else {
            route.elapsed + info.ctx.dt.max(0.)
        };
        let target = self
            .rows
            .iter()
            .position(|row| row.matches(info, elapsed))
            .map_or(0, |i| i + 1);
        route.switch(
            info,
            Request {
                target,
                blend_s: self.blend_s,
                curve: self.curve,
            },
        );
    }
}
impl Slot {
    pub fn update(&self, route: &mut Route, info: &TraitUpdate) {
        route.switch(info, info.inputs.slots[self.request]);
    }
}
impl Route {
    fn switch(&mut self, info: &TraitUpdate, request: Request) {
        let dt = info.ctx.dt.max(0.);
        if info.newly_relevant || self.selected != request.target {
            self.selected = request.target;
            self.elapsed = 0.;
            self.select(
                request.target,
                if info.newly_relevant {
                    0.
                } else {
                    request.blend_s
                },
                request.curve,
            );
        } else {
            self.elapsed += dt;
        }
        self.advance(dt);
    }
}

impl EvaluationGraph {
    /// Resolve a slot's named subgraph, or None for its fallback.
    pub fn slot(&self, name: &str, option: Option<&str>) -> Option<SlotSelection> {
        let node = self.nodes.iter().find(|node| node.name.as_ref() == name)?;
        let super::Op::Branch(index) = node.op else {
            return None;
        };
        let super::Driver::Slot(slot) = &self.branches[index].driver else {
            return None;
        };
        let target = match option {
            Some(key) => *slot.options.get(key)?,
            None => 0,
        };
        Some(SlotSelection {
            graph: self.id,
            request: slot.request,
            target,
        })
    }
    /// The latest selection wins at the next Update. Repeated identical
    /// requests keep running the current player's clock.
    pub fn select_slot(
        &self,
        actor: &mut UafInstance,
        selection: SlotSelection,
        blend_s: f32,
    ) -> Result<()> {
        self.select_slot_with_curve(actor, selection, blend_s, super::BlendCurve::Smooth)
    }
    pub fn select_slot_with_curve(
        &self,
        actor: &mut UafInstance,
        selection: SlotSelection,
        blend_s: f32,
        curve: super::BlendCurve,
    ) -> Result<()> {
        ensure!(
            selection.graph == self.id && blend_s.is_finite() && blend_s >= 0.,
            "foreign slot or invalid blend time"
        );
        let inputs = &mut actor.program.inputs;
        inputs.bind(self);
        inputs.slots[selection.request] = Request {
            target: selection.target,
            blend_s,
            curve,
        };
        Ok(())
    }

    pub fn contributions<'a>(
        &'a self,
        actor: &'a UafInstance,
    ) -> impl Iterator<Item = (&'a str, f32)> {
        self.nodes
            .iter()
            .zip(&actor.program.walk.weights)
            .filter_map(move |(node, &w)| {
                (actor.program.graph_id == self.id && w > 0.).then_some((node.name.as_ref(), w))
            })
    }
}
