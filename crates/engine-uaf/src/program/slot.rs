//! Actor-local Slot injection, UE6 UAF multi-column Chooser (`FUAFChooserPlayerNode`),
//! and hierarchical ProxyTable (`FUAFProxyPlayerNode`). All share transition, capture,
//! and pruning semantics via `Route`.

mod chooser;
pub use chooser::ChooserSelectionMode;
pub(super) use chooser::{Chooser, ChooserConfig, Row};

use super::{
    BlendCurve, BlendMethod, EvaluationGraph, TraitUpdate, UafInstance, branch::Route,
    machine::ConditionEval,
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc};

/// UE6 `EUAFChooserEvaluationFrequency` governing when Chooser / ProxyPlayer re-evaluates.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationFrequency {
    /// Evaluates every Update (and immediately on becoming relevant).
    #[default]
    Auto,
    /// Evaluates once when becoming relevant, locking selection until deactivated.
    OnCreate,
    /// Evaluates on every Update tick.
    OnUpdate,
    /// Evaluates on becoming relevant and whenever the selected sequence loops or finishes.
    OnLoop,
}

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
    curve: BlendCurve,
    method: BlendMethod,
    rotation_space: crate::BlendRotationSpace,
}

pub(super) struct Slot {
    pub request: usize,
    pub options: BTreeMap<String, usize>,
}

/// Hierarchical actor-bound Proxy Table (mirrors UE6 `UProxyTable`), mapping
/// abstract proxy keys (e.g. `"LightAttack"`) to concrete option names (`"sword"`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxyTable {
    entries: BTreeMap<String, String>,
    parent: Option<Arc<ProxyTable>>,
}

impl ProxyTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_parent(parent: Arc<ProxyTable>) -> Self {
        Self {
            entries: BTreeMap::new(),
            parent: Some(parent),
        }
    }

    pub fn insert(&mut self, key: impl Into<String>, option: impl Into<String>) -> &mut Self {
        self.entries.insert(key.into(), option.into());
        self
    }

    /// Resolve `key` through this table and its parent fallback chain.
    pub fn resolve(&self, key: &str) -> Option<&str> {
        let mut cur = Some(self);
        for _ in 0..16 {
            let table = cur?;
            if let Some(val) = table.entries.get(key) {
                return Some(val.as_str());
            }
            cur = table.parent.as_deref();
        }
        None
    }
}

/// UE6 `FUAFProxyPlayerNode`: resolves an abstract proxy key through the actor's
/// bound `ProxyTable`, supporting `EvaluationFrequency` and smooth swap blending.
pub(super) struct ProxyPlayer {
    pub key: String,
    pub options: BTreeMap<String, usize>,
    pub frequency: EvaluationFrequency,
    pub blend_s: f32,
    pub curve: BlendCurve,
    pub method: BlendMethod,
    pub rotation_space: crate::BlendRotationSpace,
}

impl ProxyPlayer {
    pub fn preview_valid(&self, eval: &ConditionEval<'_, '_>) -> bool {
        eval.info
            .inputs
            .proxy_table
            .as_deref()
            .and_then(|t| t.resolve(&self.key))
            .is_some_and(|opt| self.options.contains_key(opt))
    }

    pub fn update(&self, route: &mut Route, branch_inputs: &[usize], eval: &ConditionEval<'_, '_>) {
        let info = eval.info;
        if info.newly_relevant {
            route.locked = false;
        }
        if !should_evaluate(
            self.frequency,
            info.newly_relevant,
            route,
            branch_inputs,
            eval,
        ) {
            let dt = info.ctx.dt.max(0.);
            route.elapsed += dt;
            route.advance(dt);
            return;
        }
        let target = info
            .inputs
            .proxy_table
            .as_deref()
            .and_then(|table| table.resolve(&self.key))
            .and_then(|opt| self.options.get(opt).copied())
            .unwrap_or(0);
        route.locked = matches!(
            self.frequency,
            EvaluationFrequency::OnCreate | EvaluationFrequency::OnLoop
        );
        route.switch(
            info,
            Request {
                target,
                blend_s: self.blend_s,
                curve: self.curve,
                method: self.method,
                rotation_space: self.rotation_space,
            },
        );
    }
}

fn should_evaluate(
    frequency: EvaluationFrequency,
    newly_relevant: bool,
    route: &Route,
    branch_inputs: &[usize],
    eval: &ConditionEval<'_, '_>,
) -> bool {
    if newly_relevant {
        return true;
    }
    match frequency {
        EvaluationFrequency::Auto | EvaluationFrequency::OnUpdate => true,
        EvaluationFrequency::OnCreate => !route.locked,
        EvaluationFrequency::OnLoop => {
            if !route.locked {
                return true;
            }
            let Some(&node_id) = branch_inputs.get(route.selected) else {
                return false;
            };
            let super::Op::Sequence(seq_id) = eval.graph.nodes[node_id].op else {
                return false;
            };
            eval.clocks
                .states
                .get(seq_id)
                .is_some_and(|st| st.just_finished || st.loops_this_update > 0)
        }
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
            self.select_transition(
                request.target,
                if info.newly_relevant {
                    0.
                } else {
                    request.blend_s
                },
                request.curve,
                request.method,
                request.rotation_space,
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
        self.select_slot_with_curve(actor, selection, blend_s, BlendCurve::Smooth)
    }
    pub fn select_slot_with_curve(
        &self,
        actor: &mut UafInstance,
        selection: SlotSelection,
        blend_s: f32,
        curve: BlendCurve,
    ) -> Result<()> {
        self.select_slot_with_method(actor, selection, blend_s, curve, BlendMethod::Live)
    }
    pub fn select_slot_with_method(
        &self,
        actor: &mut UafInstance,
        selection: SlotSelection,
        blend_s: f32,
        curve: BlendCurve,
        method: BlendMethod,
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
            method,
            rotation_space: crate::BlendRotationSpace::Local,
        };
        Ok(())
    }

    /// Bind (or clear) an actor's active UE6 `ProxyTable` for `op: "proxy_player"` nodes.
    pub fn set_proxy_table(&self, actor: &mut UafInstance, table: Option<Arc<ProxyTable>>) {
        let inputs = &mut actor.program.inputs;
        inputs.bind(self);
        inputs.proxy_table = table;
    }

    pub fn contributions<'a>(
        &'a self,
        actor: &'a UafInstance,
    ) -> impl Iterator<Item = (&'a str, f32)> {
        self.nodes
            .iter()
            .zip(&actor.program.walk.snapshot(self).weights)
            .filter_map(move |(node, &w)| {
                (actor.program.graph_id == self.id && w > 0.).then_some((node.name.as_ref(), w))
            })
    }
}
