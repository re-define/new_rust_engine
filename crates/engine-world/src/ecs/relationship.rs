//! Generic ECS `Relationship` / `RelationshipTarget` machinery backed by component metadata
//! & deferred lifecycle hooks, with built-in `ChildOf`/`Children` hierarchy and
//! `BoneSocketAttachment`/`BoneSocketChildren` bindings.

use super::{
    Component,
    metadata::{HookContext, HookQueue, StoragePolicy},
};
use crate::{BoneSocketAttachment, LocalTransform, SkinComponent, SpatialIndexed, World};
use engine_core::EntityId;

/// Component attached to a source/child entity pointing to a single target/parent entity.
pub trait Relationship: Component + Copy {
    /// Inverse index component automatically maintained on the target entity.
    type Target: RelationshipTarget<Relationship = Self>;

    /// Target entity referenced by this relationship edge.
    fn target(&self) -> EntityId;

    /// If `true`, despawning the target cascades despawn to every linked source entity.
    /// If `false` (default), despawning the target cleanly removes `Self` from every source.
    const CASCADE_DESPAWN: bool = false;

    /// If `true`, links that would create a cycle in the `Self` graph are automatically rejected.
    const ACYCLIC: bool = false;
}

/// Automatically maintained inverse-edge list component for foreign [`Component`]
/// relationships that cannot implement [`Relationship`] locally due to Rust's orphan rule.
pub trait InverseLinkList: Component + Default {
    fn add_source(&mut self, source: EntityId);
    fn remove_source(&mut self, source: EntityId) -> bool;
    fn sources(&self) -> &[EntityId];

    #[inline]
    fn is_empty(&self) -> bool {
        self.sources().is_empty()
    }
}

/// Storage and lifecycle policy for [`World::register_foreign_relationship`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForeignRelationshipSpec {
    pub source_storage: StoragePolicy,
    pub target_storage: StoragePolicy,
    pub cascade_despawn: bool,
}

impl Default for ForeignRelationshipSpec {
    fn default() -> Self {
        Self {
            source_storage: StoragePolicy::Sparse,
            target_storage: StoragePolicy::Sparse,
            cascade_despawn: false,
        }
    }
}

/// Automatically maintained inverse-edge component placed on the target entity of a `Relationship`.
pub trait RelationshipTarget: Component + Default {
    type Relationship: Relationship<Target = Self>;

    fn add_source(&mut self, source: EntityId);
    fn remove_source(&mut self, source: EntityId) -> bool;
    fn sources(&self) -> &[EntityId];

    #[inline]
    fn is_empty(&self) -> bool {
        self.sources().is_empty()
    }
}

/// Canonical hierarchy parent-link relationship component (`child -> parent`).
/// Stored in `StoragePolicy::Sparse` so attaching/detaching children never relocates archetypes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChildOf(pub EntityId);

// Most parents have a handful of direct children. Keep those lists dense and
// allocate a reverse lookup only when fan-out exceeds four 64-byte cache lines.
// Never iterate the map: callers observe append order with swap removal.
const LINEAR_LIMIT: usize = 32;

#[derive(Clone, Debug)]
enum Sources {
    Small(Vec<EntityId>),
    Indexed(Box<IndexedSources>),
}

#[derive(Clone, Debug)]
struct IndexedSources {
    ids: Vec<EntityId>,
    slots: std::collections::HashMap<EntityId, usize>,
}

impl Default for Sources {
    fn default() -> Self {
        Self::Small(Vec::new())
    }
}

impl PartialEq for Sources {
    fn eq(&self, other: &Self) -> bool {
        self.ids() == other.ids()
    }
}

impl Eq for Sources {}

impl Sources {
    fn ids(&self) -> &[EntityId] {
        match self {
            Self::Small(ids) => ids,
            Self::Indexed(index) => &index.ids,
        }
    }

    fn insert(&mut self, source: EntityId) {
        match self {
            Self::Small(ids) => {
                if ids.contains(&source) {
                    return;
                }
                ids.push(source);
                if ids.len() > LINEAR_LIMIT {
                    let slots = ids
                        .iter()
                        .copied()
                        .enumerate()
                        .map(|(i, id)| (id, i))
                        .collect();
                    *self = Self::Indexed(Box::new(IndexedSources {
                        ids: std::mem::take(ids),
                        slots,
                    }));
                }
            }
            Self::Indexed(index) => {
                if let std::collections::hash_map::Entry::Vacant(slot) = index.slots.entry(source) {
                    slot.insert(index.ids.len());
                    index.ids.push(source);
                }
            }
        }
    }

    fn remove(&mut self, source: EntityId) -> bool {
        match self {
            Self::Small(ids) => {
                let Some(i) = ids.iter().position(|&id| id == source) else {
                    return false;
                };
                ids.swap_remove(i);
            }
            Self::Indexed(index) => {
                let Some(i) = index.slots.remove(&source) else {
                    return false;
                };
                index.ids.swap_remove(i);
                if let Some(moved) = index.ids.get(i) {
                    *index.slots.get_mut(moved).unwrap() = i;
                }
                // Hysteresis avoids rebuilding the index on repeated boundary crossings.
                if index.ids.len() <= LINEAR_LIMIT / 2 {
                    let mut ids = std::mem::take(&mut index.ids);
                    ids.shrink_to(LINEAR_LIMIT);
                    *self = Self::Small(ids);
                }
            }
        }
        true
    }
}

// Keep distinct ECS type IDs for hierarchy, socket and pose-source edges.
macro_rules! inverse_component {
    ($target:ident, $edge:ty) => {
        #[doc = concat!("Automatically maintained inverse edges for ", stringify!($edge), ".")]
        #[derive(Clone, Debug, Default, PartialEq, Eq)]
        pub struct $target(Sources);

        impl RelationshipTarget for $target {
            type Relationship = $edge;

            fn add_source(&mut self, source: EntityId) {
                self.0.insert(source);
            }

            fn remove_source(&mut self, source: EntityId) -> bool {
                self.0.remove(source)
            }

            fn sources(&self) -> &[EntityId] {
                self.0.ids()
            }
        }
    };
}

inverse_component!(Children, ChildOf);
inverse_component!(BoneSocketChildren, BoneSocketAttachment);
inverse_component!(SkinChildren, SkinComponent);

impl Relationship for ChildOf {
    type Target = Children;
    #[inline]
    fn target(&self) -> EntityId {
        self.0
    }
    const CASCADE_DESPAWN: bool = false;
    const ACYCLIC: bool = true;
}

impl Relationship for BoneSocketAttachment {
    type Target = BoneSocketChildren;
    #[inline]
    fn target(&self) -> EntityId {
        self.parent
    }
    const CASCADE_DESPAWN: bool = false;
    const ACYCLIC: bool = true;
}

impl Relationship for SkinComponent {
    type Target = SkinChildren;
    #[inline]
    fn target(&self) -> EntityId {
        self.pose_source
    }
    const CASCADE_DESPAWN: bool = false;
    const ACYCLIC: bool = false;
}

/// Returns `true` if attaching `source -> target` via `R` would form a cycle (including self-loop).
pub(crate) fn would_create_cycle<R: Relationship>(
    world: &World,
    source: EntityId,
    target: EntityId,
) -> bool {
    let mut cur = Some(target);
    let mut hops = 0usize;
    while let Some(id) = cur {
        if id == source {
            return true;
        }
        hops += 1;
        if hops > 4096 {
            return true;
        }
        cur = world.component::<R>(id).map(|r| r.target());
    }
    false
}

fn unlink_from_target<R: Relationship>(world: &mut World, source: EntityId, target: EntityId) {
    if source == target || !world.is_alive(target) {
        return;
    }
    let became_empty = if let Some(list) = world.component_mut::<R::Target>(target) {
        list.remove_source(source);
        list.is_empty()
    } else {
        false
    };
    if became_empty {
        world.remove_component::<R::Target>(target);
    }
}

fn link_to_target<R: Relationship>(world: &mut World, source: EntityId, target: EntityId) {
    if !world.is_alive(source) {
        return;
    }
    // Verify `source` still points to `target` (a later queued action might have updated/removed it).
    if world.component::<R>(source).map(|r| r.target()) != Some(target) {
        return;
    }
    if source == target {
        if R::ACYCLIC {
            world.remove_component::<R>(source);
        }
        return;
    }
    if !world.is_alive(target) || (R::ACYCLIC && would_create_cycle::<R>(world, source, target)) {
        world.remove_component::<R>(source);
        return;
    }
    if let Some(list) = world.component_mut::<R::Target>(target) {
        list.add_source(source);
    } else {
        let mut list = R::Target::default();
        list.add_source(source);
        world.insert_component(target, list);
    }
}

fn unlink_foreign_target<T: InverseLinkList>(
    world: &mut World,
    source: EntityId,
    target: EntityId,
) {
    if source == target || !world.is_alive(target) {
        return;
    }
    let became_empty = if let Some(list) = world.component_mut::<T>(target) {
        list.remove_source(source);
        list.is_empty()
    } else {
        false
    };
    if became_empty {
        world.remove_component::<T>(target);
    }
}

fn link_foreign_target<R: Component, T: InverseLinkList>(
    world: &mut World,
    source: EntityId,
    target: EntityId,
    target_of: fn(&R) -> EntityId,
) {
    if source == target || !world.is_alive(source) {
        return;
    }
    if world.component::<R>(source).map(target_of) != Some(target) {
        return;
    }
    if !world.is_alive(target) {
        world.remove_component::<R>(source);
        return;
    }
    if let Some(list) = world.component_mut::<T>(target) {
        list.add_source(source);
    } else {
        let mut list = T::default();
        list.add_source(source);
        world.insert_component(target, list);
    }
}

impl World {
    /// Register a bidirectional relationship between a foreign source component `R` (defined in
    /// another crate that does not depend on `engine-world`) and a local [`InverseLinkList`]
    /// target component `T`, eliminating hand-written `on_replace`/`on_insert`/`on_remove` hooks.
    pub fn register_foreign_relationship<R: Component, T: InverseLinkList>(
        &mut self,
        target_of: fn(&R) -> EntityId,
        spec: ForeignRelationshipSpec,
    ) {
        self.register_component::<R>()
            .storage(spec.source_storage)
            .on_replace(move |world, ctx: HookContext, queue: &mut HookQueue| {
                if let Some(old) = world.component::<R>(ctx.entity) {
                    let old_target = target_of(old);
                    let source = ctx.entity;
                    queue.enqueue(move |w| {
                        if w.component::<R>(source).map(target_of) != Some(old_target) {
                            unlink_foreign_target::<T>(w, source, old_target);
                        }
                    });
                }
            })
            .on_insert(move |world, ctx: HookContext, queue: &mut HookQueue| {
                if let Some(rel) = world.component::<R>(ctx.entity) {
                    let target = target_of(rel);
                    let source = ctx.entity;
                    queue.enqueue(move |w| {
                        link_foreign_target::<R, T>(w, source, target, target_of);
                    });
                }
            })
            .on_remove(move |world, ctx: HookContext, queue: &mut HookQueue| {
                if let Some(old) = world.component::<R>(ctx.entity) {
                    let old_target = target_of(old);
                    let source = ctx.entity;
                    queue.enqueue(move |w| {
                        unlink_foreign_target::<T>(w, source, old_target);
                    });
                }
            });

        let cascade = spec.cascade_despawn;
        self.register_component::<T>()
            .storage(spec.target_storage)
            .on_remove(move |world, ctx: HookContext, queue: &mut HookQueue| {
                if let Some(target_comp) = world.component::<T>(ctx.entity) {
                    let target_id = ctx.entity;
                    for &source in target_comp.sources() {
                        queue.enqueue(move |w| {
                            if !w.is_alive(source) {
                                return;
                            }
                            if w.component::<R>(source).map(target_of) == Some(target_id) {
                                if cascade {
                                    w.despawn(source);
                                } else {
                                    w.remove_component::<R>(source);
                                }
                            }
                        });
                    }
                }
            });
    }

    /// Register a generic `Relationship` / `RelationshipTarget` pair with `Sparse` storage on both
    /// ends (zero archetype relocation on link/unlink) and automatic bidirectional lifecycle hooks.
    pub fn register_relationship<R: Relationship>(&mut self) {
        self.register_relationship_with_storage::<R>(StoragePolicy::Sparse, StoragePolicy::Sparse);
    }

    /// Register a generic `Relationship` / `RelationshipTarget` pair with explicit storage policies.
    pub fn register_relationship_with_storage<R: Relationship>(
        &mut self,
        source_storage: StoragePolicy,
        target_storage: StoragePolicy,
    ) {
        // 1. Source (`R`) hooks: maintain target's `R::Target` inverse list automatically.
        self.register_component::<R>()
            .storage(source_storage)
            .on_replace(|world, ctx: HookContext, queue: &mut HookQueue| {
                if let Some(old) = world.component::<R>(ctx.entity) {
                    let old_target = old.target();
                    let source = ctx.entity;
                    queue.enqueue(move |w| {
                        // Only unlink if the relationship actually moved away from `old_target`.
                        if w.component::<R>(source).map(|r| r.target()) != Some(old_target) {
                            unlink_from_target::<R>(w, source, old_target);
                        }
                    });
                }
            })
            .on_insert(|world, ctx: HookContext, queue: &mut HookQueue| {
                if let Some(rel) = world.component::<R>(ctx.entity) {
                    let target = rel.target();
                    let source = ctx.entity;
                    queue.enqueue(move |w| {
                        link_to_target::<R>(w, source, target);
                    });
                }
            })
            .on_remove(|world, ctx: HookContext, queue: &mut HookQueue| {
                if let Some(old) = world.component::<R>(ctx.entity) {
                    let old_target = old.target();
                    let source = ctx.entity;
                    queue.enqueue(move |w| {
                        unlink_from_target::<R>(w, source, old_target);
                    });
                }
            });

        // 2. Target (`R::Target`) hook: when target is despawned or its target list is removed,
        // automatically unlink (or cascade-despawn) every source still pointing to it!
        self.register_component::<R::Target>()
            .storage(target_storage)
            .on_remove(|world, ctx: HookContext, queue: &mut HookQueue| {
                if let Some(target_comp) = world.component::<R::Target>(ctx.entity) {
                    let target_id = ctx.entity;
                    for &source in target_comp.sources() {
                        queue.enqueue(move |w| {
                            if !w.is_alive(source) {
                                return;
                            }
                            if w.component::<R>(source).map(|r| r.target()) == Some(target_id) {
                                if R::CASCADE_DESPAWN {
                                    w.despawn(source);
                                } else {
                                    w.remove_component::<R>(source);
                                }
                            }
                        });
                    }
                }
            });
    }

    /// Install built-in relationships (`ChildOf` <-> `Children` hierarchy,
    /// `BoneSocketAttachment` <-> `BoneSocketChildren`, and `LocalTransform` dirty hook).
    pub(crate) fn register_builtin_relationships(&mut self) {
        // A. Hierarchy relationship (`ChildOf` <-> `Children`, both Sparse -> zero archetype migration).
        self.register_relationship_with_storage::<ChildOf>(
            StoragePolicy::Sparse,
            StoragePolicy::Sparse,
        );
        self.register_component::<ChildOf>()
            .on_insert(|world, ctx, queue| {
                let Some(&ChildOf(parent)) = world.component::<ChildOf>(ctx.entity) else {
                    return;
                };
                let child = ctx.entity;
                queue.enqueue(move |w| {
                    if !w.is_alive(child) || w.component::<ChildOf>(child) != Some(&ChildOf(parent))
                    {
                        return;
                    }
                    if !w.is_alive(parent) || parent == child {
                        w.remove_component::<ChildOf>(child);
                        return;
                    }
                    // Reject cycles in SceneGraph (preserves acyclic invariant even on direct insert_component!).
                    w.hierarchy.attach(child, parent);
                    if w.hierarchy.parent(child) != Some(parent) {
                        w.remove_component::<ChildOf>(child);
                        return;
                    }
                    if w.component::<BoneSocketAttachment>(child)
                        .is_some_and(|a| a.parent != parent)
                    {
                        w.remove_component::<BoneSocketAttachment>(child);
                    }
                });
            })
            .on_remove(|_world, ctx, queue| {
                let child = ctx.entity;
                queue.enqueue(move |w| {
                    if w.component::<ChildOf>(child).is_none() {
                        w.hierarchy.detach(child);
                        if w.is_alive(child) && w.component::<BoneSocketAttachment>(child).is_some()
                        {
                            w.remove_component::<BoneSocketAttachment>(child);
                        }
                    }
                });
            });

        // B. Bone-socket relationship (`BoneSocketAttachment` Table <-> `BoneSocketChildren` Sparse).
        // Inserting a `BoneSocketAttachment` automatically synchronizes `ChildOf(parent)`!
        self.register_relationship_with_storage::<BoneSocketAttachment>(
            StoragePolicy::Table,
            StoragePolicy::Sparse,
        );
        self.register_component::<BoneSocketAttachment>()
            .on_insert(|world, ctx, queue| {
                let Some(&att) = world.component::<BoneSocketAttachment>(ctx.entity) else {
                    return;
                };
                let child = ctx.entity;
                queue.enqueue(move |w| {
                    if !w.is_alive(child) {
                        return;
                    }
                    if w.component::<BoneSocketAttachment>(child)
                        .is_none_or(|cur| cur.parent != att.parent)
                    {
                        return;
                    }
                    if !w.is_alive(att.parent)
                        || att.parent == child
                        || would_create_cycle::<ChildOf>(w, child, att.parent)
                    {
                        w.remove_component::<BoneSocketAttachment>(child);
                        return;
                    }
                    if w.component::<ChildOf>(child) != Some(&ChildOf(att.parent)) {
                        w.insert_component(child, ChildOf(att.parent));
                    }
                });
            });

        // C. `SkinComponent` relationship (`Table` <-> `SkinChildren` `Sparse`).
        // Self-skinned roots (`pose_source == entity`) skip target indexing automatically;
        // multi-part attachments (`child != parent`) populate `SkinChildren` on the pose source.
        self.register_relationship_with_storage::<SkinComponent>(
            StoragePolicy::Table,
            StoragePolicy::Sparse,
        );

        // D. `LocalTransform` dirty propagation hook: inserting/updating a `LocalTransform`
        // automatically marks the node dirty in `SceneGraph` for top-down propagation.
        self.register_component::<LocalTransform>()
            .on_insert(|_world, ctx, queue| {
                let child = ctx.entity;
                queue.enqueue(move |w| {
                    w.hierarchy.mark_dirty(child);
                });
            });

        // E. `SpatialIndexed` automatic `SpatialHashGrid` synchronization (`Sparse` storage ->
        // zero archetype relocation). Combined with `TransformChanged`, entities with
        // `SpatialIndexed` stay automatically indexed across spawn, move, remove, and despawn.
        self.register_component::<SpatialIndexed>()
            .storage(StoragePolicy::Sparse)
            .on_insert(|world, ctx, queue| {
                let Some(&idx) = world.component::<SpatialIndexed>(ctx.entity) else {
                    return;
                };
                let entity = ctx.entity;
                queue.enqueue(move |w| {
                    if let Some(pos) = w.world_position(entity) {
                        w.spatial_grid.upsert(entity, pos, idx.radius, idx.mask);
                    }
                });
            })
            .on_remove(|_world, ctx, queue| {
                let entity = ctx.entity;
                queue.enqueue(move |w| {
                    w.spatial_grid.remove(entity);
                });
            });
    }
}
