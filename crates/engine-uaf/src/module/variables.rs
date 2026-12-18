//! Scoped UAF module variables, proxy snapshotting (`ExecuteBindings_GT` -> `ExecuteBindings_WT`),
//! live overrides, and double-buffered `OutputVariableContext::publish()`.
//! Mirrors `UAF/Public/Variables/UAFVariableScope.h`, `UAFInstanceVariableContainer.h`,
//! `UAFOutputVariableContext.h`, and `UAFVariableOverrides.h`.

use anyhow::{Result, ensure};
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

/// Visibility & ownership scope of a UAF module variable (`EUAFVariableScope`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VariableScope {
    /// Bound from external gameplay / host data during `ExecuteBindings_GT`.
    #[default]
    Input,
    /// Shared across module events within the instance (`Internal` / `Local`).
    Internal,
    /// Written by module events and atomically published on `EndTick`.
    Output,
}

/// Typed runtime value stored in a UAF module variable container.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum VariableValue {
    Bool(bool),
    Float(f32),
    Int(i32),
    Vec3(Vec3),
    Quat(Quat),
    Name(Arc<str>),
}

impl VariableValue {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Float(v) => v.is_finite(),
            Self::Vec3(v) => v.is_finite(),
            Self::Quat(q) => q.is_finite(),
            Self::Bool(_) | Self::Int(_) | Self::Name(_) => true,
        }
    }

    pub fn same_type(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

/// Authoring declaration of a single module variable.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VariableSpec {
    #[serde(default)]
    pub scope: VariableScope,
    pub default: VariableValue,
}

/// Compiled handle to a variable inside a specific `UafModule`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VariableHandle {
    pub(crate) module_id: u64,
    pub(crate) index: usize,
    pub(crate) scope: VariableScope,
}

impl VariableHandle {
    pub fn scope(self) -> VariableScope {
        self.scope
    }
}

#[derive(Clone, Debug)]
pub(crate) struct VariableSlot {
    pub name: Arc<str>,
    pub scope: VariableScope,
    pub default: VariableValue,
}

/// Immutable compiled variable layout shared by every instance of a `UafModule`.
#[derive(Clone, Debug, Default)]
pub struct ModuleVariableLayout {
    pub(crate) module_id: u64,
    pub(crate) slots: Vec<VariableSlot>,
    pub(crate) by_name: BTreeMap<Arc<str>, usize>,
}

impl ModuleVariableLayout {
    pub fn compile(module_id: u64, specs: BTreeMap<String, VariableSpec>) -> Result<Self> {
        let mut slots = Vec::with_capacity(specs.len());
        let mut by_name = BTreeMap::new();
        for (name, spec) in specs {
            ensure!(!name.trim().is_empty(), "empty module variable name");
            ensure!(
                spec.default.is_valid(),
                "non-finite default value for module variable '{name}'"
            );
            let name: Arc<str> = name.into();
            let index = slots.len();
            by_name.insert(name.clone(), index);
            slots.push(VariableSlot {
                name,
                scope: spec.scope,
                default: spec.default,
            });
        }
        Ok(Self {
            module_id,
            slots,
            by_name,
        })
    }

    pub fn handle(&self, name: &str) -> Option<VariableHandle> {
        let &index = self.by_name.get(name)?;
        Some(VariableHandle {
            module_id: self.module_id,
            index,
            scope: self.slots[index].scope,
        })
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn has_input_bindings(&self) -> bool {
        self.slots.iter().any(|s| s.scope == VariableScope::Input)
    }

    pub fn names(&self) -> impl Iterator<Item = (&str, VariableScope)> {
        self.slots.iter().map(|s| (s.name.as_ref(), s.scope))
    }
}

/// Per-instance variable storage with proxy staging (`ExecuteBindings_GT` -> `ExecuteBindings_WT`),
/// live debug overrides, and published outputs (`EndTick`).
#[derive(Clone, Debug, Default)]
pub struct ModuleVariableContainer {
    module_id: u64,
    /// Live working values during module execution.
    working: Vec<VariableValue>,
    /// Staged game-thread proxy snapshot copied in `ExecuteBindings_GT` and applied in `ExecuteBindings_WT`.
    proxy_snapshot: Vec<Option<VariableValue>>,
    /// Published output values visible to external readers after `EndTick`.
    published: Vec<VariableValue>,
    /// Optional debug/live overrides applied right before execution.
    overrides: BTreeMap<usize, VariableValue>,
    /// Revision incremented each time `publish_outputs()` completes.
    output_revision: u64,
}

impl ModuleVariableContainer {
    pub fn new(layout: &ModuleVariableLayout) -> Self {
        let defaults: Vec<VariableValue> = layout.slots.iter().map(|s| s.default.clone()).collect();
        Self {
            module_id: layout.module_id,
            proxy_snapshot: vec![None; defaults.len()],
            published: defaults.clone(),
            working: defaults,
            overrides: BTreeMap::new(),
            output_revision: 0,
        }
    }

    pub fn set_input(
        &mut self,
        layout: &ModuleVariableLayout,
        handle: VariableHandle,
        value: VariableValue,
    ) -> Result<()> {
        ensure!(
            handle.module_id == self.module_id && handle.module_id == layout.module_id,
            "foreign variable handle"
        );
        ensure!(
            handle.scope == VariableScope::Input,
            "variable '{}' is not Input-scoped",
            layout.slots[handle.index].name
        );
        ensure!(
            value.is_valid() && layout.slots[handle.index].default.same_type(&value),
            "invalid type or non-finite value for '{}'",
            layout.slots[handle.index].name
        );
        self.proxy_snapshot[handle.index] = Some(value);
        Ok(())
    }

    pub fn set_working(
        &mut self,
        layout: &ModuleVariableLayout,
        handle: VariableHandle,
        value: VariableValue,
    ) -> Result<()> {
        ensure!(
            handle.module_id == self.module_id && handle.module_id == layout.module_id,
            "foreign variable handle"
        );
        ensure!(
            value.is_valid() && layout.slots[handle.index].default.same_type(&value),
            "invalid type or non-finite value for '{}'",
            layout.slots[handle.index].name
        );
        self.working[handle.index] = value;
        Ok(())
    }

    pub fn set_override(
        &mut self,
        layout: &ModuleVariableLayout,
        handle: VariableHandle,
        value: VariableValue,
    ) -> Result<()> {
        ensure!(
            handle.module_id == self.module_id && handle.module_id == layout.module_id,
            "foreign variable handle"
        );
        ensure!(
            value.is_valid() && layout.slots[handle.index].default.same_type(&value),
            "invalid override for '{}'",
            layout.slots[handle.index].name
        );
        self.overrides.insert(handle.index, value);
        Ok(())
    }

    pub fn clear_override(&mut self, handle: VariableHandle) {
        if handle.module_id == self.module_id {
            self.overrides.remove(&handle.index);
        }
    }

    /// Commits game-thread staged input bindings into the worker-visible working buffer
    /// (mirrors `ExecuteBindings_GT` -> `ExecuteBindings_WT` + `ApplyVariableOverrides`).
    pub fn apply_staged_bindings(&mut self) {
        for (slot, staged) in self.working.iter_mut().zip(&mut self.proxy_snapshot) {
            if let Some(value) = staged.take() {
                *slot = value;
            }
        }
        for (&index, value) in &self.overrides {
            if let Some(slot) = self.working.get_mut(index) {
                *slot = value.clone();
            }
        }
    }

    pub fn get(&self, handle: VariableHandle) -> Option<&VariableValue> {
        (handle.module_id == self.module_id)
            .then(|| self.working.get(handle.index))
            .flatten()
    }

    /// Reads the last `EndTick`-published value (`FUAFOutputVariableContext`).
    pub fn get_published(&self, handle: VariableHandle) -> Option<&VariableValue> {
        (handle.module_id == self.module_id)
            .then(|| self.published.get(handle.index))
            .flatten()
    }

    /// Atomically publishes all `Output`-scoped working values on `EndTick`.
    pub fn publish_outputs(&mut self, layout: &ModuleVariableLayout) {
        for (i, slot) in layout.slots.iter().enumerate() {
            if slot.scope == VariableScope::Output {
                self.published[i] = self.working[i].clone();
            }
        }
        self.output_revision = self.output_revision.wrapping_add(1);
    }

    pub fn output_revision(&self) -> u64 {
        self.output_revision
    }
}
