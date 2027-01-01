//! Component metadata: storage policy (`Table` vs `Sparse`), transitive `requires`
//! dependencies, and strictly-deferred lifecycle hooks (`OnAdd`, `OnInsert`, `OnReplace`, `OnRemove`).
//!
//! Hooks receive `(&World, HookContext, &mut HookQueue)` so they can inspect entity state
//! safely while physically unable to perform re-entrant structural mutations mid-swap.

use super::Component;
use crate::World;
use engine_core::EntityId;
use std::{
    any::TypeId,
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

/// Physical storage backing a component type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StoragePolicy {
    /// Cache-friendly 32 KiB archetype page columns (default).
    #[default]
    Table,
    /// Zero-migration generational `SparseSet<T>` for transient tags, relationships, or dynamic states.
    Sparse,
}

/// Lifecycle phase at which a component hook fires.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookKind {
    /// Fired once when the component is added to an entity that did not previously have it.
    OnAdd,
    /// Fired on every insertion (both initial add and overwrite/replace).
    OnInsert,
    /// Fired right before an existing component value is overwritten.
    OnReplace,
    /// Fired right before a component is removed via `remove_component`, `despawn`, or cell retirement.
    OnRemove,
}

/// Read-only context supplied to a component lifecycle hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookContext {
    pub entity: EntityId,
    pub component: TypeId,
    pub kind: HookKind,
    pub tick: u64,
}

// Keep the frequent relationship commands inline. A shared FIFO preserves
// ordering even when arbitrary user hooks interleave with built-in actions.
pub(crate) enum HookAction {
    Custom(Box<dyn FnOnce(&mut World) + Send + Sync>),
    Entity(EntityId, fn(&mut World, EntityId)),
    Edge(EntityId, EntityId, fn(&mut World, EntityId, EntityId)),
}

impl HookAction {
    pub(super) fn execute(self, world: &mut World) {
        match self {
            Self::Custom(action) => action(world),
            Self::Entity(id, action) => action(world, id),
            Self::Edge(source, target, action) => action(world, source, target),
        }
    }
}

pub type ComponentHookFn = Arc<dyn Fn(&World, HookContext, &mut HookQueue) + Send + Sync>;

/// Strictly-deferred queue handed to component lifecycle hooks.
/// Hooks may ONLY enqueue follow-up actions or messages here; `World` flushes
/// the queue atomically once the outer structural mutation finishes.
#[derive(Default)]
pub struct HookQueue {
    pub(crate) actions: VecDeque<HookAction>,
}

impl HookQueue {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.actions.len()
    }

    /// Enqueue an arbitrary deferred world edit executed after the active structural mutation completes.
    pub fn enqueue(&mut self, action: impl FnOnce(&mut World) + Send + Sync + 'static) {
        self.actions.push_back(HookAction::Custom(Box::new(action)));
    }

    pub(super) fn for_entity(&mut self, id: EntityId, action: fn(&mut World, EntityId)) {
        self.actions.push_back(HookAction::Entity(id, action));
    }

    pub(super) fn for_edge(
        &mut self,
        source: EntityId,
        target: EntityId,
        action: fn(&mut World, EntityId, EntityId),
    ) {
        self.actions
            .push_back(HookAction::Edge(source, target, action));
    }

    /// Enqueue inserting component `T` on `entity` (skipped if `entity` is no longer alive).
    pub fn insert<T: Component>(&mut self, entity: EntityId, value: T) {
        self.enqueue(move |world| {
            if world.is_alive(entity) {
                world.insert_component(entity, value);
            }
        });
    }

    /// Enqueue removing component `T` from `entity`.
    pub fn remove<T: Component>(&mut self, entity: EntityId) {
        self.for_entity(entity, |world, entity| {
            if world.is_alive(entity) {
                world.remove_component::<T>(entity);
            }
        });
    }

    /// Enqueue despawning `entity`.
    pub fn despawn(&mut self, entity: EntityId) {
        self.for_entity(entity, |world, entity| {
            if world.is_alive(entity) {
                world.despawn(entity);
            }
        });
    }

    /// Enqueue publishing a typed cross-module message into `World`'s `MessageBus`.
    pub fn send_message<M: Component>(&mut self, message: M) {
        self.enqueue(move |world| {
            world.send_message(message);
        });
    }

    /// Enqueue triggering an observer event on `World`.
    pub fn trigger<E: Component>(&mut self, event: E) {
        self.enqueue(move |world| {
            world.trigger(event);
        });
    }
}

/// Type-erased callback ensuring a required sibling component exists on an entity.
pub(crate) type EnsureRequiredFn = Arc<dyn Fn(&mut World, EntityId) + Send + Sync>;

/// Type-erased requirement entry that ensures a sibling component exists without overwriting it.
#[derive(Clone)]
pub(crate) struct ComponentRequirement {
    pub type_id: TypeId,
    pub ensure: EnsureRequiredFn,
}

/// Complete runtime metadata descriptor for a single component type `T`.
pub struct ComponentMeta {
    pub type_id: TypeId,
    pub name: &'static str,
    pub storage: StoragePolicy,
    pub(crate) requires: Vec<ComponentRequirement>,
    pub(crate) on_add: Vec<ComponentHookFn>,
    pub(crate) on_insert: Vec<ComponentHookFn>,
    pub(crate) on_replace: Vec<ComponentHookFn>,
    pub(crate) on_remove: Vec<ComponentHookFn>,
}

impl ComponentMeta {
    fn new<T: Component>() -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            name: std::any::type_name::<T>(),
            storage: StoragePolicy::Table,
            requires: Vec::new(),
            on_add: Vec::new(),
            on_insert: Vec::new(),
            on_replace: Vec::new(),
            on_remove: Vec::new(),
        }
    }

    #[inline]
    pub fn has_hooks(&self) -> bool {
        !self.on_add.is_empty()
            || !self.on_insert.is_empty()
            || !self.on_replace.is_empty()
            || !self.on_remove.is_empty()
    }
}

/// Per-`World` registry storing component storage policies, requirements, and lifecycle hooks.
/// Maintains compact fast-path sets so ordinary unregistered components incur near-zero overhead.
#[derive(Default)]
pub struct ComponentRegistry {
    pub(super) storage_epoch: u64,
    by_type: HashMap<TypeId, ComponentMeta>,
    sparse_types: HashSet<TypeId>,
    required_types: HashSet<TypeId>,
    hooked_types: HashSet<TypeId>,
    on_remove_types: HashSet<TypeId>,
}

impl ComponentRegistry {
    fn ensure_entry<T: Component>(&mut self) -> &mut ComponentMeta {
        let ty = TypeId::of::<T>();
        self.by_type
            .entry(ty)
            .or_insert_with(ComponentMeta::new::<T>)
    }

    #[inline]
    pub fn meta(&self, ty: TypeId) -> Option<&ComponentMeta> {
        self.by_type.get(&ty)
    }

    #[inline]
    pub fn storage_of(&self, ty: TypeId) -> StoragePolicy {
        if self.sparse_types.contains(&ty) {
            StoragePolicy::Sparse
        } else {
            StoragePolicy::Table
        }
    }

    #[inline]
    pub fn is_sparse(&self, ty: TypeId) -> bool {
        !self.sparse_types.is_empty() && self.sparse_types.contains(&ty)
    }

    #[inline]
    pub fn has_requires(&self, ty: TypeId) -> bool {
        !self.required_types.is_empty() && self.required_types.contains(&ty)
    }

    #[inline]
    pub fn has_hooks(&self, ty: TypeId) -> bool {
        !self.hooked_types.is_empty() && self.hooked_types.contains(&ty)
    }

    #[inline]
    pub fn has_on_remove(&self, ty: TypeId) -> bool {
        !self.on_remove_types.is_empty() && self.on_remove_types.contains(&ty)
    }

    pub(crate) fn hooks_for(&self, ty: TypeId, kind: HookKind) -> &[ComponentHookFn] {
        let Some(meta) = self.by_type.get(&ty) else {
            return &[];
        };
        match kind {
            HookKind::OnAdd => &meta.on_add,
            HookKind::OnInsert => &meta.on_insert,
            HookKind::OnReplace => &meta.on_replace,
            HookKind::OnRemove => &meta.on_remove,
        }
    }

    pub(crate) fn requirements_of(&self, ty: TypeId) -> Option<Vec<ComponentRequirement>> {
        if !self.has_requires(ty) {
            return None;
        }
        self.by_type.get(&ty).map(|m| m.requires.clone())
    }

    pub(crate) fn set_storage<T: Component>(&mut self, policy: StoragePolicy) {
        let ty = TypeId::of::<T>();
        let meta = self.ensure_entry::<T>();
        if meta.storage == policy {
            return;
        }
        meta.storage = policy;
        self.storage_epoch += 1;
        match policy {
            StoragePolicy::Sparse => {
                self.sparse_types.insert(ty);
            }
            StoragePolicy::Table => {
                self.sparse_types.remove(&ty);
            }
        }
    }

    pub(crate) fn add_requirement<T: Component, R: Component>(
        &mut self,
        factory: Arc<dyn Fn() -> R + Send + Sync>,
    ) {
        let ty = TypeId::of::<T>();
        let req_ty = TypeId::of::<R>();
        // A -> B is legal only when B cannot already reach A. Reject at registration
        // before inserting a factory or allocating any entity components.
        let mut stack = vec![req_ty];
        let mut seen = HashSet::new();
        while let Some(next) = stack.pop() {
            assert_ne!(
                next,
                ty,
                "cyclic component requirement: {} requires {}",
                std::any::type_name::<T>(),
                std::any::type_name::<R>()
            );
            if seen.insert(next)
                && let Some(meta) = self.meta(next)
            {
                stack.extend(meta.requires.iter().map(|r| r.type_id));
            }
        }
        let meta = self.ensure_entry::<T>();
        if meta.requires.iter().any(|r| r.type_id == req_ty) {
            return;
        }
        let ensure: EnsureRequiredFn = Arc::new(move |world: &mut World, entity: EntityId| {
            if world.is_alive(entity) && !world.has_component::<R>(entity) {
                world.insert_component(entity, (factory)());
            }
        });
        meta.requires.push(ComponentRequirement {
            type_id: req_ty,
            ensure,
        });
        self.required_types.insert(ty);
    }

    pub(crate) fn add_hook<T: Component>(&mut self, kind: HookKind, hook: ComponentHookFn) {
        let ty = TypeId::of::<T>();
        let meta = self.ensure_entry::<T>();
        match kind {
            HookKind::OnAdd => meta.on_add.push(hook),
            HookKind::OnInsert => meta.on_insert.push(hook),
            HookKind::OnReplace => meta.on_replace.push(hook),
            HookKind::OnRemove => {
                meta.on_remove.push(hook);
                self.on_remove_types.insert(ty);
            }
        }
        self.hooked_types.insert(ty);
    }
}

/// Fluent builder returned by `World::register_component::<T>()` to declare storage policy,
/// required sibling components, and deferred lifecycle hooks.
pub struct ComponentRegistration<'a, T: Component> {
    world: &'a mut World,
    _marker: std::marker::PhantomData<T>,
}

impl<'a, T: Component> ComponentRegistration<'a, T> {
    pub(crate) fn new(world: &'a mut World) -> Self {
        world.meta.ensure_entry::<T>();
        Self {
            world,
            _marker: std::marker::PhantomData,
        }
    }

    /// Select backing storage before the first write. Spawn descriptor columns
    /// always use table storage. Reinterpreting an existing pool is a programmer error.
    pub fn storage(self, policy: StoragePolicy) -> Self {
        let ty = TypeId::of::<T>();
        if self.world.meta.storage_of(ty) == policy {
            return self;
        }
        assert!(
            self.world.components.matching(ty).is_empty()
                && self.world.sparse.set::<T>().is_none()
                && !super::presentation::spawn_columns_for(usize::MAX).any(|c| c.0 == ty),
            "storage for {} is already fixed",
            std::any::type_name::<T>()
        );
        self.world.meta.set_storage::<T>(policy);
        self
    }

    /// Require `R: Default` whenever `T` is inserted (never overwrites an existing `R`).
    pub fn require<R: Component + Default>(self) -> Self {
        self.require_with(R::default)
    }

    /// Require `R` constructed via `factory` whenever `T` is inserted (never overwrites an existing `R`).
    /// Rejects direct and transitive cycles at registration.
    pub fn require_with<R: Component>(
        self,
        factory: impl Fn() -> R + Send + Sync + 'static,
    ) -> Self {
        self.world.meta.add_requirement::<T, R>(Arc::new(factory));
        self
    }

    /// Register a deferred `OnAdd` hook (runs when `T` is newly added to an entity).
    pub fn on_add(
        self,
        hook: impl Fn(&World, HookContext, &mut HookQueue) + Send + Sync + 'static,
    ) -> Self {
        self.world
            .meta
            .add_hook::<T>(HookKind::OnAdd, Arc::new(hook));
        self
    }

    /// Register a deferred `OnInsert` hook (runs on both add and replace).
    pub fn on_insert(
        self,
        hook: impl Fn(&World, HookContext, &mut HookQueue) + Send + Sync + 'static,
    ) -> Self {
        self.world
            .meta
            .add_hook::<T>(HookKind::OnInsert, Arc::new(hook));
        self
    }

    /// Register a deferred `OnReplace` hook (runs right before an existing `T` is overwritten).
    pub fn on_replace(
        self,
        hook: impl Fn(&World, HookContext, &mut HookQueue) + Send + Sync + 'static,
    ) -> Self {
        self.world
            .meta
            .add_hook::<T>(HookKind::OnReplace, Arc::new(hook));
        self
    }

    /// Register a deferred `OnRemove` hook (runs right before `T` is removed or entity is despawned).
    pub fn on_remove(
        self,
        hook: impl Fn(&World, HookContext, &mut HookQueue) + Send + Sync + 'static,
    ) -> Self {
        self.world
            .meta
            .add_hook::<T>(HookKind::OnRemove, Arc::new(hook));
        self
    }
}

impl World {
    /// Register or extend component metadata (`storage`, `requires`, `hooks`) for `T`.
    pub fn register_component<T: Component>(&mut self) -> ComponentRegistration<'_, T> {
        ComponentRegistration::new(self)
    }

    /// Inspect the registered metadata of component `T`, if any.
    pub fn component_meta<T: Component>(&self) -> Option<&ComponentMeta> {
        self.meta.meta(TypeId::of::<T>())
    }

    /// Query the effective storage policy of component `T` (`Table` unless explicitly set `Sparse`).
    #[inline]
    pub fn component_storage<T: Component>(&self) -> StoragePolicy {
        self.meta.storage_of(TypeId::of::<T>())
    }

    /// True if `entity` currently carries component `T` (regardless of `Table` or `Sparse` storage).
    #[inline]
    pub fn has_component<T: Component>(&self, entity: EntityId) -> bool {
        self.component::<T>(entity).is_some()
    }

    /// Ensure all transitive required sibling components of `ty` exist on `entity`.
    pub(crate) fn ensure_component_requirements(&mut self, entity: EntityId, ty: TypeId) {
        if !self.meta.has_requires(ty) {
            return;
        }
        let mut visited = Vec::with_capacity(8);
        self.ensure_requirements_inner(entity, ty, &mut visited);
    }

    fn ensure_requirements_inner(
        &mut self,
        entity: EntityId,
        ty: TypeId,
        visited: &mut Vec<TypeId>,
    ) {
        if visited.contains(&ty) {
            return;
        }
        visited.push(ty);
        let Some(reqs) = self.meta.requirements_of(ty) else {
            return;
        };
        for req in reqs {
            if !self.is_alive(entity) {
                return;
            }
            (req.ensure)(self, entity);
            self.ensure_requirements_inner(entity, req.type_id, visited);
        }
    }

    /// True if component type `T` has explicit metadata (storage policy, requires, or hooks).
    #[inline]
    pub fn is_component_registered<T: Component>(&self) -> bool {
        self.meta.meta(TypeId::of::<T>()).is_some()
    }

    /// Invoke registered hooks of `kind` for `(entity, ty)`, collecting deferred actions into
    /// `self.events.hook_queue` without permitting re-entrant mutations.
    pub(crate) fn run_component_hooks(
        &mut self,
        entity: EntityId,
        ty: TypeId,
        kind: HookKind,
        tick: u64,
    ) {
        if !self.meta.has_hooks(ty) {
            return;
        }
        let mut queue = self.events.take_hook_buffer();
        self.collect_hooks(entity, ty, kind, tick, &mut queue);
        self.events.enqueue_hooks(queue);
    }

    pub(crate) fn collect_hooks(
        &self,
        entity: EntityId,
        ty: TypeId,
        kind: HookKind,
        tick: u64,
        queue: &mut HookQueue,
    ) {
        let ctx = HookContext {
            entity,
            component: ty,
            kind,
            tick,
        };
        for hook in self.meta.hooks_for(ty, kind) {
            hook(self, ctx, queue);
        }
    }

    /// Resolve removal hooks once per live signature and sparse set. Walk spatial
    /// rows only when needed, in the same order as individual despawns. Runtime
    /// pages are shared across cells, so only spatial blocks select their rows.
    pub(crate) fn collect_cell_remove_hooks<'a>(
        &self,
        cell: glam::IVec3,
        blocks: impl Iterator<Item = (bool, &'a [EntityId])>,
        tick: u64,
        queue: &mut HookQueue,
    ) {
        let mut tables = Vec::new();
        let (mut authored, mut runtime) = (false, false);
        for (i, table) in self.components.tables.iter().enumerate() {
            let own = table.has_cell_pages(cell);
            let shared = table.has_runtime_pages();
            if !own && !shared {
                continue;
            }
            let types: Vec<_> = table
                .layout
                .iter()
                .map(|s| s.0)
                .filter(|&ty| self.meta.has_on_remove(ty))
                .collect();
            if !types.is_empty() {
                authored |= own;
                runtime |= shared;
                tables.resize_with(i + 1, Vec::new);
                tables[i] = types;
            }
        }
        let sparse: Vec<_> = self
            .sparse
            .sets
            .iter()
            .filter(|&(ty, set)| set.len_erased() != 0 && self.meta.has_on_remove(*ty))
            .collect();
        for (is_authored, ids) in blocks {
            let check_table = if is_authored { authored } else { runtime };
            if !check_table && sparse.is_empty() {
                continue;
            }
            for &id in ids {
                if check_table {
                    let index = self.registry.locations[id.index as usize].table as usize;
                    if let Some(types) = tables.get(index) {
                        for &ty in types {
                            self.collect_hooks(id, ty, HookKind::OnRemove, tick, queue);
                        }
                    }
                }
                if !sparse.is_empty() && self.sparse.has_attachments(id) {
                    for &(&ty, set) in &sparse {
                        if set.contains_erased(id) {
                            self.collect_hooks(id, ty, HookKind::OnRemove, tick, queue);
                        }
                    }
                }
            }
        }
    }
}
