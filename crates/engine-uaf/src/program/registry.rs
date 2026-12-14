//! Graph extensions are resolved and type-checked once, not looked up during playback.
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
}

/// One immutable object per authored decorator. Each actor gets a disjoint slice of
/// its contiguous scalar storage. Evaluation cannot advance the playback state.
pub trait PoseTrait: Send + Sync + 'static {
    fn state_size(&self) -> usize {
        0
    }
    fn on_enter(&self, _input: &TraitUpdate<'_, '_>, _state: &mut [f32]) {}
    fn pre_update(&self, _input: &TraitUpdate<'_, '_>, _state: &mut [f32]) {}
    fn post_update(&self, _input: &TraitUpdate<'_, '_>, _state: &mut [f32]) {}
    fn on_exit(&self, _state: &mut [f32]) {}
    fn evaluate(&self, ctx: &UafEvalContext<'_>, state: &[f32], pose: &mut CompactPose);
}

type Factory = dyn Fn(Value, &[String]) -> Result<Box<dyn PoseTrait>> + Send + Sync;

#[derive(Default)]
pub struct TraitRegistry {
    factories: HashMap<String, Box<Factory>>,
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
        ensure!(
            !name.trim().is_empty() && !self.factories.contains_key(name),
            "empty or duplicate pose trait '{name}'"
        );
        self.factories.insert(
            name.to_owned(),
            Box::new(move |params, bones| {
                Ok(Box::new(compile(serde_json::from_value(params)?, bones)?))
            }),
        );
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
    pub implementation: Box<dyn PoseTrait>,
    pub state: Range<usize>,
}
impl TraitRegistry {
    pub(super) fn bind(
        &self,
        node: usize,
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
            .checked_add(implementation.state_size())
            .context("trait state overflow")?;
        ensure!(*offset <= 65536, "too much state per pose graph");
        Ok(Binding {
            node,
            implementation,
            state: start..*offset,
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct TraitMemory {
    bindings: Arc<[Binding]>,
    pub values: Vec<f32>,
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
        self.values.clear();
        self.values.resize(size, 0.);
    }
    pub fn exit(&mut self, mask: u64) {
        for binding in self.bindings.iter().rev() {
            if mask & (1u64 << binding.node) != 0 {
                binding
                    .implementation
                    .on_exit(&mut self.values[binding.state.clone()]);
            }
        }
    }
}
