//! Graph extensions are resolved and type-checked once, not looked up during playback.
use super::interfaces::{Dispatch, Slot, TraitView};
use crate::{CompactPose, PoseHistory, UafEvalContext};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::HashMap, ops::Range, sync::Arc};

pub struct TraitUpdate<'a, 'b> {
    pub ctx: &'a UafEvalContext<'b>,
    pub history: &'a PoseHistory,
    pub weight: f32,
    pub newly_relevant: bool,
    pub lower: TraitView<'a>,
    pub inputs: &'a super::GraphInputs,
    pub motion: crate::AnimState,
}

/// One immutable object per authored decorator. Each actor gets a disjoint slice of
/// its contiguous scalar storage. Evaluation cannot advance the playback state.
pub trait PoseTrait: Send + Sync + 'static {
    /// Extensions can opt out, or request only hip and ankle positions.
    /// Preserve the full history contract for undeclared readers.
    fn history_scope(&self) -> crate::HistoryScope {
        crate::HistoryScope::Full
    }
    fn state_size(&self) -> usize {
        0
    }
    fn on_enter(&self, _input: &TraitUpdate<'_, '_>, _state: &mut [f32]) {}
    fn pre_update(&self, _input: &TraitUpdate<'_, '_>, _state: &mut [f32]) {}
    fn post_update(&self, _input: &TraitUpdate<'_, '_>, _state: &mut [f32]) {}
    fn on_exit(&self, _state: &mut [f32]) {}
    fn evaluate(&self, ctx: &UafEvalContext<'_>, state: &[f32], pose: &mut CompactPose);
}

/// Context passed to custom UE6-style `StateTreeTask` implementations during
/// `on_enter`, `on_tick`, and `on_exit`.
pub struct StateTaskContext<'a, 'b> {
    pub update: &'a TraitUpdate<'a, 'b>,
    pub machine: &'a str,
    pub state: &'a str,
    pub elapsed_s: f32,
    pub time_ignoring_reentry_s: f32,
}

/// Extensible task attached to a UE6 UAF `StateTree` state (mirroring `FStateTreeTaskBase` /
/// `FUAFStateTreeTaskBase`). Registered via `TraitRegistry::register_state_task`.
pub trait StateTreeTask: Send + Sync + 'static {
    fn on_enter(&self, _ctx: &StateTaskContext<'_, '_>) {}
    fn on_tick(&self, _ctx: &StateTaskContext<'_, '_>) {}
    fn on_exit(&self, _ctx: &StateTaskContext<'_, '_>) {}
}

pub(super) enum Handler {
    Pose(Box<dyn PoseTrait>),
    General(Box<dyn Dispatch>),
}
type Factory = dyn Fn(Value, &[String]) -> Result<Handler> + Send + Sync;
type StateTaskFactory = dyn Fn(Value) -> Result<Arc<dyn StateTreeTask>> + Send + Sync;

#[derive(Default)]
pub struct TraitRegistry {
    pub(super) operations: super::operation::Registry,
    factories: HashMap<String, Box<Factory>>,
    state_tasks: HashMap<String, Box<StateTaskFactory>>,
}
impl TraitRegistry {
    pub fn register<P, T>(
        &mut self,
        name: &str,
        compile: impl Fn(P, &[String]) -> Result<T> + Send + Sync + 'static,
    ) -> Result<()>
    where
        P: DeserializeOwned,
        T: PoseTrait,
    {
        self.insert(name, move |params, bones| {
            Ok(Handler::Pose(Box::new(compile(
                serde_json::from_value(params)?,
                bones,
            )?)))
        })
    }
    pub fn register_node<P: DeserializeOwned, T: super::AnimationTrait>(
        &mut self,
        name: &str,
        compile: impl Fn(P, &[String]) -> Result<T> + Send + Sync + 'static,
    ) -> Result<()> {
        self.insert(name, move |params, bones| {
            Ok(Handler::General(Box::new(compile(
                serde_json::from_value(params)?,
                bones,
            )?)))
        })
    }
    /// Register a custom UE6-style `StateTreeTask` referenced by `{"kind": "custom", "name": "..."}`.
    pub fn register_state_task<P: DeserializeOwned, T: StateTreeTask>(
        &mut self,
        name: &str,
        compile: impl Fn(P) -> Result<T> + Send + Sync + 'static,
    ) -> Result<()> {
        ensure!(
            !name.trim().is_empty() && !self.state_tasks.contains_key(name),
            "empty or duplicate state tree task '{name}'"
        );
        self.state_tasks.insert(
            name.to_owned(),
            Box::new(move |params| Ok(Arc::new(compile(serde_json::from_value(params)?)?))),
        );
        Ok(())
    }
    pub(super) fn compile_state_task(
        &self,
        name: &str,
        params: Value,
    ) -> Result<Arc<dyn StateTreeTask>> {
        let factory = self
            .state_tasks
            .get(name)
            .with_context(|| format!("unknown state tree task '{name}'"))?;
        factory(params).with_context(|| format!("compile state tree task '{name}'"))
    }
    fn insert(
        &mut self,
        name: &str,
        factory: impl Fn(Value, &[String]) -> Result<Handler> + Send + Sync + 'static,
    ) -> Result<()> {
        ensure!(
            !name.trim().is_empty() && !self.factories.contains_key(name),
            "empty or duplicate pose trait '{name}'"
        );
        self.factories.insert(name.to_owned(), Box::new(factory));
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    name: String,
    #[serde(default)]
    params: Value,
}

pub(super) struct Binding {
    pub node: usize,
    pub implementation: Handler,
    pub base: usize,
    pub state: Range<usize>,
}
impl TraitRegistry {
    pub(super) fn bind(
        &self,
        node: usize,
        base: usize,
        spec: &Spec,
        bones: &[String],
        offset: &mut usize,
    ) -> Result<Binding> {
        let factory = self
            .factories
            .get(&spec.name)
            .with_context(|| format!("unknown pose trait '{}'", spec.name))?;
        let implementation = factory(spec.params.clone(), bones)
            .with_context(|| format!("compile pose trait '{}'", spec.name))?;
        let start = *offset;
        *offset = start
            .checked_add(match &implementation {
                Handler::Pose(p) => p.state_size(),
                Handler::General(_) => 0,
            })
            .context("trait state overflow")?;
        ensure!(*offset <= 65536, "too much state per pose graph");
        Ok(Binding {
            node,
            base,
            implementation,
            state: start..*offset,
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct TraitMemory {
    bindings: Arc<[Binding]>,
    values: Vec<f32>,
    states: Vec<Slot>,
}
impl std::fmt::Debug for TraitMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TraitMemory")
            .field("values", &self.values)
            .finish()
    }
}
impl TraitMemory {
    pub fn bind(&mut self, bindings: &Arc<[Binding]>, size: usize) {
        self.bindings = bindings.clone();
        self.states.clear();
        self.states.resize_with(bindings.len(), Slot::default);
        self.values.clear();
        self.values.resize(size, 0.);
    }
    pub fn exit(&mut self, mask: &super::NodeSet) {
        for (i, binding) in self.bindings.iter().enumerate().rev() {
            if mask.contains(binding.node) {
                match &binding.implementation {
                    Handler::Pose(p) => p.on_exit(&mut self.values[binding.state.clone()]),
                    Handler::General(p) => p.exit(&mut self.states[i]),
                }
            }
        }
    }

    pub fn update(&mut self, indices: Range<usize>, input: &TraitUpdate<'_, '_>, stage: Stage) {
        let mut invoke = |i: usize| {
            let b = &self.bindings[i];
            let (below, current) = self.states.split_at_mut(i);
            let lower = TraitView {
                bindings: &self.bindings[b.base..i],
                states: &below[b.base..],
            };
            let info = TraitUpdate { lower, ..*input };
            match &b.implementation {
                Handler::Pose(p) => {
                    let data = &mut self.values[b.state.clone()];
                    match stage {
                        Stage::Enter => {
                            data.fill(0.);
                            p.on_enter(&info, data);
                        }
                        Stage::Pre => p.pre_update(&info, data),
                        Stage::Post => p.post_update(&info, data),
                    }
                }
                Handler::General(p) => match stage {
                    Stage::Enter => p.enter(&info, &mut current[0]),
                    Stage::Pre => p.pre(&info, &mut current[0]),
                    Stage::Post => p.post(&info, &mut current[0]),
                },
            }
        };
        match stage {
            Stage::Pre => indices.rev().for_each(&mut invoke),
            _ => indices.for_each(&mut invoke),
        }
    }
    fn lower(&self, i: usize) -> TraitView<'_> {
        let range = self.bindings[i].base..i;
        TraitView {
            bindings: &self.bindings[range.clone()],
            states: &self.states[range],
        }
    }
    pub fn queue(&self, indices: Range<usize>, input: &TraitUpdate<'_, '_>, weights: &mut [f32]) {
        for i in indices {
            if let Handler::General(p) = &self.bindings[i].implementation {
                p.queue(
                    &TraitUpdate {
                        lower: self.lower(i),
                        ..*input
                    },
                    &self.states[i],
                    weights,
                );
            }
        }
    }
    pub fn evaluate(&self, i: usize, ctx: &UafEvalContext<'_>, pose: &mut CompactPose) {
        let b = &self.bindings[i];
        match &b.implementation {
            Handler::Pose(p) => p.evaluate(ctx, &self.values[b.state.clone()], pose),
            Handler::General(p) => p.evaluate(ctx, &self.states[i], self.lower(i), pose),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Stage {
    Enter,
    Pre,
    Post,
}
