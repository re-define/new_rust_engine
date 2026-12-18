//! Fixed-arity operations with one pose bundle output. The graph validates
//! input counts and typed bindings before any actor runs the program.
use super::{
    Channel, ChannelType, EvaluationGraph, NotifyKind, Op, TraitRegistry, TraitUpdate, timeline,
    values,
};
use crate::{CompactPose, UafEvalContext};
use anyhow::{Context, Result, ensure};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, Default, Debug)]
pub struct OpSignature {
    pub inputs: usize,
    pub synchronization: bool,
    pub notifies: bool,
}

pub struct OpBindings<'a> {
    pub bones: &'a [String],
    schema: &'a values::Schema,
}
impl OpBindings<'_> {
    pub fn channel<T: ChannelType>(&self, name: &str) -> Result<Channel<T>> {
        self.schema
            .channel(name)
            .with_context(|| format!("missing channel or wrong type for '{name}'"))
    }
}

/// Implementations are shared. Use an AnimationTrait on the same node when
/// mutable actor state is needed. Incoming bundles are immutable.
pub trait AnimOp: Send + Sync + 'static {
    /// Extensions can opt out, or request only hip and ankle positions.
    /// Preserve the full history contract for undeclared readers.
    fn history_scope(&self) -> crate::HistoryScope {
        crate::HistoryScope::Full
    }
    fn signature(&self) -> OpSignature;
    fn evaluate_sync(&self, _ctx: &TraitUpdate, _sync: &mut SyncInputs) {}
    fn evaluate_notifies(&self, _ctx: &TraitUpdate, _output: &mut NotifyOutput) {}
    fn evaluate_values(
        &self,
        ctx: &UafEvalContext,
        inputs: &[CompactPose],
        output: &mut CompactPose,
    );
}

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Control {
    pub priority: Option<i16>,
    pub rate: Option<f32>,
}
pub struct SyncInputs<'a> {
    graph: &'a EvaluationGraph,
    inputs: &'a [usize],
    controls: &'a mut [Control],
}
impl SyncInputs<'_> {
    /// Set this update's direct sequence input controls. Shared players use
    /// stable parent-first order. A later write replaces an earlier one.
    pub fn set(&mut self, input: usize, priority: i16, rate: f32) -> bool {
        let Some(&node) = self.inputs.get(input) else {
            return false;
        };
        let Op::Sequence(clock) = self.graph.nodes[node].op else {
            return false;
        };
        if !(0.0..=1024.).contains(&rate) {
            return false;
        }
        self.controls[clock] = Control {
            priority: Some(priority),
            rate: Some(rate),
        };
        true
    }
}
pub struct NotifyOutput<'a> {
    node: &'a Arc<str>,
    clocks: &'a mut timeline::Clocks,
}
impl NotifyOutput<'_> {
    pub fn instant(&mut self, name: &Arc<str>, fraction: f32) -> bool {
        if name.trim().is_empty() || !(0.0..=1.0).contains(&fraction) {
            return false;
        }
        self.clocks
            .emit(self.node, name, NotifyKind::Instant, fraction);
        true
    }
    pub fn events(&self) -> &[super::AnimationNotify] {
        &self.clocks.events
    }
}

type Factory = dyn Fn(Value, &OpBindings) -> Result<Box<dyn AnimOp>> + Send + Sync;
#[derive(Default)]
pub(super) struct Registry(HashMap<String, Box<Factory>>);
impl TraitRegistry {
    pub fn register_operation<P: DeserializeOwned, T: AnimOp>(
        &mut self,
        name: &str,
        compile: impl Fn(P, &OpBindings) -> Result<T> + Send + Sync + 'static,
    ) -> Result<()> {
        ensure!(
            !name.trim().is_empty() && !self.operations.0.contains_key(name),
            "empty or duplicate operation '{name}'"
        );
        self.operations.0.insert(
            name.into(),
            Box::new(move |params, bindings| {
                Ok(Box::new(compile(
                    serde_json::from_value(params)?,
                    bindings,
                )?))
            }),
        );
        Ok(())
    }
}
pub(super) struct Operation {
    signature: OpSignature,
    pub inputs: Vec<usize>,
    pub implementation: Box<dyn AnimOp>,
}
impl Registry {
    pub fn compile(
        &self,
        name: &str,
        params: Value,
        inputs: Vec<usize>,
        bones: &[String],
        schema: &values::Schema,
    ) -> Result<Operation> {
        let factory = self
            .0
            .get(name)
            .with_context(|| format!("unknown animation operation '{name}'"))?;
        let implementation = factory(params, &OpBindings { bones, schema })?;
        let signature = implementation.signature();
        ensure!(
            signature.inputs == inputs.len(),
            "'{name}' expects {} pose inputs, got {}",
            signature.inputs,
            inputs.len()
        );
        Ok(Operation {
            signature,
            inputs,
            implementation,
        })
    }
}
impl Operation {
    pub fn sync(&self, graph: &EvaluationGraph, info: &TraitUpdate, clocks: &mut timeline::Clocks) {
        if self.signature.synchronization {
            self.implementation.evaluate_sync(
                info,
                &mut SyncInputs {
                    graph,
                    inputs: &self.inputs,
                    controls: &mut clocks.controls,
                },
            );
        }
    }
    pub fn notify(&self, name: &Arc<str>, info: &TraitUpdate, clocks: &mut timeline::Clocks) {
        if self.signature.notifies {
            self.implementation
                .evaluate_notifies(info, &mut NotifyOutput { node: name, clocks });
        }
    }
}
