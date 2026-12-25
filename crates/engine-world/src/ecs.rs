//! Packed, typed components and sparse work selection. Spatial columns stay
//! in arena blocks. No raw pointers cross a move.
use crate::{EntitySpawnDesc, World};
use engine_core::{EntityId, EntityTags};
use glam::{DVec3, Quat, Vec3};
use std::{
    any::{Any, TypeId},
    collections::HashMap,
};

pub trait Component: Send + Sync + 'static {}
impl<T: Send + Sync + 'static> Component for T {}

mod archetype;
mod bundle;
mod changes;
mod events;
mod messages;
mod metadata;
mod pages;
mod presentation;
mod query_typed;
mod relationship;
mod resources;
mod sparse;
pub(crate) use archetype::Components;
pub use bundle::Bundle;
pub use changes::ComponentTicks;
pub(crate) use events::StructuralEventBus;
pub use events::{
    EntityLifecycleEvent, KinematicPoseEvent, PhysicsActivityEvent, ResidencyEvent, StructuralEvent,
};
pub(crate) use messages::{MessageBus, ObserverRegistry};
pub use messages::{
    MessageChannel, MessageCursor, ObserverId, OnAdd, OnInsert, OnRemove, OnReplace,
};
pub use metadata::{
    ComponentHookFn, ComponentMeta, ComponentRegistration, ComponentRegistry, HookContext,
    HookKind, HookQueue, StoragePolicy,
};
pub use pages::PageStats;
pub use presentation::*;
pub use query_typed::{
    Added, Changed, ComponentDelta, QueryPage, Removed, RemovedEvents, With, Without, WorldFetch,
    WorldFilter,
};
pub use relationship::{
    BoneSocketChildren, ChildOf, Children, ForeignRelationshipSpec, InverseLinkList, Relationship,
    RelationshipTarget, SkinChildren,
};
pub use resources::ResMut;
pub(crate) use resources::Resources;
pub use sparse::SparseSet;
pub(crate) use sparse::SparseStorage;
mod schedule;
mod select;
#[cfg(test)]
mod tests_architecture;
pub use schedule::{
    Access, PageView, Phase, QueryBuilder, Schedule, SystemId, SystemSet, WaveCost,
};

impl World {
    /// Filter the built-in SoA columns without copying a full EntityRowData.
    pub fn for_each_tagged(&self, all: EntityTags, none: EntityTags, mut f: impl FnMut(EntityId)) {
        self.for_each_block(|bid, _, _, _| {
            let bytes = self.arena().block_bytes(bid);
            for (&id, &tags) in crate::block_soa::ids(bytes)
                .iter()
                .zip(crate::block_soa::tags(bytes))
            {
                if tags.contains(all) && !tags.intersects(none) {
                    f(id);
                }
            }
        });
    }
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct TapeChunk([std::mem::MaybeUninit<u8>; 16]);

impl TapeChunk {
    const UNINIT: Self = Self([std::mem::MaybeUninit::uninit(); 16]);
}

#[derive(Clone, Copy)]
struct CommandOp {
    offset: usize,
    apply: unsafe fn(*mut u8, &mut World) -> anyhow::Result<()>,
    drop_fn: unsafe fn(*mut u8),
}

struct DrainGuard<'a> {
    tape: *mut u8,
    ops: &'a mut Vec<CommandOp>,
    byte_len: &'a mut usize,
    next_idx: usize,
}

impl Drop for DrainGuard<'_> {
    fn drop(&mut self) {
        for op in &self.ops[self.next_idx..] {
            unsafe { (op.drop_fn)(self.tape.add(op.offset)) };
        }
        self.ops.clear();
        *self.byte_len = 0;
    }
}

/// Linear 16-byte-aligned byte-tape command buffer (`Zero-Box` for standard alignments `<= 16 B`).
/// Record edits while iterating and reuse tape capacity across frames via `apply` / `clear`.
/// Applying in insertion order preserves generation checks even when an earlier despawn freed
/// the same index.
#[derive(Default)]
pub struct Commands {
    tape: Vec<TapeChunk>,
    byte_len: usize,
    ops: Vec<CommandOp>,
}

impl Drop for Commands {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Commands {
    #[inline]
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Current retained heap capacity of the backing linear byte tape (for diagnostics/tests).
    #[inline]
    pub fn tape_capacity_bytes(&self) -> usize {
        self.tape.capacity() * std::mem::size_of::<TapeChunk>()
    }

    fn push_raw<P: Send + Sync + 'static>(
        &mut self,
        payload: P,
        apply_fn: fn(P, &mut World) -> anyhow::Result<()>,
    ) {
        if std::mem::align_of::<P>() <= 16 {
            self.push_inline(payload, apply_fn);
        } else {
            self.push_boxed(Box::new(payload), apply_fn);
        }
    }

    fn push_boxed<P: Send + Sync + 'static>(
        &mut self,
        payload: Box<P>,
        apply_fn: fn(P, &mut World) -> anyhow::Result<()>,
    ) {
        unsafe fn run_boxed<P: Send + Sync + 'static>(
            ptr: *mut u8,
            world: &mut World,
        ) -> anyhow::Result<()> {
            let (boxed, f) = unsafe { ptr.cast::<(Box<P>, fn(P, &mut World) -> anyhow::Result<()>)>().read() };
            f(*boxed, world)
        }
        unsafe fn drop_boxed<P: Send + Sync + 'static>(ptr: *mut u8) {
            unsafe {
                ptr.cast::<(Box<P>, fn(P, &mut World) -> anyhow::Result<()>)>()
                    .drop_in_place();
            }
        }
        self.write_to_tape((payload, apply_fn), run_boxed::<P>, drop_boxed::<P>);
    }

    fn push_inline<P: Send + Sync + 'static>(
        &mut self,
        payload: P,
        apply_fn: fn(P, &mut World) -> anyhow::Result<()>,
    ) {
        unsafe fn run_inline<P: Send + Sync + 'static>(
            ptr: *mut u8,
            world: &mut World,
        ) -> anyhow::Result<()> {
            let (value, f) =
                unsafe { ptr.cast::<(P, fn(P, &mut World) -> anyhow::Result<()>)>().read() };
            f(value, world)
        }
        unsafe fn drop_inline<P: Send + Sync + 'static>(ptr: *mut u8) {
            unsafe {
                ptr.cast::<(P, fn(P, &mut World) -> anyhow::Result<()>)>()
                    .drop_in_place();
            }
        }
        self.write_to_tape((payload, apply_fn), run_inline::<P>, drop_inline::<P>);
    }

    fn write_to_tape<T>(
        &mut self,
        value: T,
        apply: unsafe fn(*mut u8, &mut World) -> anyhow::Result<()>,
        drop_fn: unsafe fn(*mut u8),
    ) {
        let align = std::mem::align_of::<T>().max(1);
        debug_assert!(align <= 16);
        let offset = (self.byte_len + (align - 1)) & !(align - 1);
        let end = offset + std::mem::size_of::<T>();
        let needed_chunks = end.div_ceil(16);
        if self.tape.len() < needed_chunks {
            self.tape.resize(needed_chunks, TapeChunk::UNINIT);
        }
        if std::mem::size_of::<T>() > 0 {
            let base = self.tape.as_mut_ptr().cast::<u8>();
            unsafe {
                base.add(offset).cast::<T>().write(value);
            }
        } else {
            std::mem::forget(value);
        }
        self.byte_len = end;
        self.ops.push(CommandOp {
            offset,
            apply,
            drop_fn,
        });
    }

    /// Move all recorded commands from `other` onto the end of `self` in O(bytes) without
    /// running individual payload constructors/destructors, retaining `other`'s tape capacity.
    pub fn append(&mut self, other: &mut Commands) {
        if other.ops.is_empty() {
            return;
        }
        let dst_chunks = self.byte_len.div_ceil(16);
        let base = dst_chunks * 16;
        let src_chunks = other.byte_len.div_ceil(16);
        if src_chunks > 0 {
            self.tape.resize(dst_chunks + src_chunks, TapeChunk::UNINIT);
            self.tape[dst_chunks..dst_chunks + src_chunks]
                .copy_from_slice(&other.tape[..src_chunks]);
        }
        self.ops.reserve(other.ops.len());
        for mut op in other.ops.drain(..) {
            op.offset += base;
            self.ops.push(op);
        }
        self.byte_len = base + other.byte_len;
        other.byte_len = 0;
    }

    /// Initialize components after a successful allocation at the commit barrier.
    pub fn spawn<F>(&mut self, desc: EntitySpawnDesc, init: F)
    where
        F: FnOnce(&mut World, EntityId) + Send + Sync + 'static,
    {
        self.push_raw((desc, init), |(desc, init), world| {
            let id = world.spawn(desc)?;
            init(world, id);
            Ok(())
        });
    }

    pub fn transform(&mut self, id: EntityId, pos: DVec3, rot: Quat, scale: Option<Vec3>) {
        self.push_raw((id, pos, rot, scale), |(id, p, q, s), world| {
            world.set_world_transform(id, p, q, s);
            Ok(())
        });
    }

    pub fn despawn(&mut self, id: EntityId) {
        self.push_raw(id, |id, world| {
            world.despawn(id);
            Ok(())
        });
    }

    /// Commit a multi-component edit on an existing generation. Useful for
    /// binding a controller to a newly published cell entity at a barrier.
    pub fn edit_entity<F>(&mut self, id: EntityId, edit: F)
    where
        F: FnOnce(&mut World, EntityId) + Send + Sync + 'static,
    {
        self.push_raw((id, edit), |(id, edit), world| {
            if world.is_alive(id) {
                edit(world, id);
            }
            Ok(())
        });
    }

    pub fn insert<T: Component>(&mut self, id: EntityId, value: T) {
        self.push_raw((id, value), |(id, value), world| {
            world.insert_component(id, value);
            Ok(())
        });
    }

    pub fn remove<T: Component>(&mut self, id: EntityId) {
        self.push_raw(id, |id, world| {
            world.remove_component::<T>(id);
            Ok(())
        });
    }

    /// Discard uncommitted work after another job in the batch failed, retaining tape capacity.
    pub fn clear(&mut self) {
        if self.ops.is_empty() {
            self.byte_len = 0;
            return;
        }
        let base = self.tape.as_mut_ptr().cast::<u8>();
        for op in self.ops.drain(..) {
            unsafe { (op.drop_fn)(base.add(op.offset)) };
        }
        self.byte_len = 0;
    }

    /// On allocation failure earlier edits stand, remaining commands are cleanly dropped and discarded.
    pub fn apply(&mut self, world: &mut World) -> anyhow::Result<()> {
        if self.ops.is_empty() {
            self.byte_len = 0;
            return Ok(());
        }
        let base = self.tape.as_mut_ptr().cast::<u8>();
        let len = self.ops.len();
        let mut guard = DrainGuard {
            tape: base,
            ops: &mut self.ops,
            byte_len: &mut self.byte_len,
            next_idx: 0,
        };
        while guard.next_idx < len {
            let op = guard.ops[guard.next_idx];
            guard.next_idx += 1;
            unsafe { (op.apply)(base.add(op.offset), world)? };
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
pub struct SystemContext {
    pub time: engine_core::time::FrameTime,
    /// Only the fixed phase is invoked once per scheduled tick.
    pub step_id: Option<u64>,
    pub simulation_origin: DVec3,
}
impl SystemContext {
    pub fn dt(self) -> f32 {
        if self.step_id.is_some() {
            engine_core::time::FIXED_DT
        } else {
            self.time.input.dt()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChunkBlueprint, ChunkResidency, StreamSources};
    use glam::IVec3;

    #[test]
    fn bundle_locations_and_change_cursors_survive_moves() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        assert_eq!(w.query2::<i32, String>().count(), 0);
        let ids =
            w.spawn_batch((0..8).map(|i| (EntitySpawnDesc::default(), (i, i.to_string()))))?;
        assert_eq!(w.query2::<i32, String>().count(), 8);
        let tick = w.change_tick();
        let a = ids[0];
        let b = ids[7];
        w.insert_component(a, true);
        assert_eq!(w.location(b).unwrap().archetype_row().unwrap().2, 0);
        assert_eq!(w.query_changed::<i32>(tick).count(), 0);
        w.insert_bundle_batch([(b, (7i32, 4u16)), (b, (12i32, 8u16))]);
        assert_eq!(w.query_added::<i32>(tick).count(), 0);
        assert_eq!(w.query_added::<u16>(tick).count(), 1);
        assert_eq!(
            w.query_changed::<i32>(tick).collect::<Vec<_>>(),
            vec![(b, &12)]
        );
        assert_eq!(w.query_changed::<i32>(0).count(), 8);
        w.despawn(a);
        let new = w.spawn(Default::default())?;
        assert_eq!(new.index, a.index);
        assert!(w.location(new).unwrap().archetype_row().is_none());
        assert!(!w.insert_bundle(a, (1, 2u16)));
        assert_eq!(w.remove_component::<i32>(b), Some(12));
        assert_eq!(
            w.removed_since::<i32>(tick).unwrap().collect::<Vec<_>>(),
            vec![a, b]
        );
        let before = w.change_tick();
        for i in 0..4097 {
            w.insert_component(new, i);
            w.remove_component::<i32>(new);
        }
        assert!(w.removed_since::<i32>(before).is_none());
        assert_eq!(w.removed_since::<i32>(w.change_tick()).unwrap().count(), 0);
        Ok(())
    }
    #[test]
    fn graph_resources_chunks_and_phase_commits() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 4)?;
        let pool = engine_jobs::WorkerPool::new("dag-test", 4);
        let ids = w.spawn_batch((0..2049).map(|n| (EntitySpawnDesc::default(), (n,))))?;
        let tick = w.change_tick();
        let mut s = Schedule::default();
        let first = s.add_resource_mut::<i64>(|r, _, _| *r += 3);
        let target = ids[0];
        let second = s.add_with_resource::<i32, i64>(move |_, v, r, _, cmd| {
            *v += *r as i32;
            cmd.insert(target, *v as u32);
        });
        let third = s.add_read::<u32>(|_, v, _, _| assert_eq!(*v, 2052));
        s.set_phase(third, Phase::LateTransform);
        let ctx = SystemContext::default();
        assert!(s.run_parallel(&mut w, ctx, &pool).is_err());
        w.insert_resource(1i64);
        assert_eq!(s.stage_count(), 3);
        s.run_parallel(&mut w, ctx, &pool)?;
        assert_eq!(w.query_changed::<i32>(tick).count(), ids.len());
        assert_eq!(w.component::<u32>(target), Some(&2052));
        assert_eq!(w.resource::<i64>(), Some(&4));
        // Explicit ordering overrides registration-order hazard tie-breaking;
        // a reciprocal edge forms a true cycle and is rejected.
        s.after(first, second);
        assert!(s.validate().is_ok());
        s.after(second, first);
        assert!(s.validate().is_err());
        let mut invalid = Schedule::default();
        let a = invalid.add_read::<i32>(|_, _, _, _| {});
        let b = invalid.add_read::<u32>(|_, _, _, _| {});
        invalid.after(a, b);
        assert_eq!(invalid.stage_count(), 2);
        invalid.set_phase(b, Phase::EndFrame);
        assert!(invalid.validate().is_err());
        Ok(())
    }

    #[test]
    fn foreign_relationship_maintains_inverse_links_retarget_and_cascade() -> anyhow::Result<()> {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        struct ExternalLink {
            target: EntityId,
        }
        #[derive(Clone, Debug, Default, PartialEq, Eq)]
        struct ExternalTargetList(Vec<EntityId>);
        impl InverseLinkList for ExternalTargetList {
            fn add_source(&mut self, source: EntityId) {
                if !self.0.contains(&source) {
                    self.0.push(source);
                }
            }
            fn remove_source(&mut self, source: EntityId) -> bool {
                if let Some(pos) = self.0.iter().position(|&id| id == source) {
                    self.0.swap_remove(pos);
                    true
                } else {
                    false
                }
            }
            fn sources(&self) -> &[EntityId] {
                &self.0
            }
        }

        let mut w = World::new(Default::default(), 2)?;
        w.register_foreign_relationship::<ExternalLink, ExternalTargetList>(
            |l| l.target,
            ForeignRelationshipSpec {
                source_storage: StoragePolicy::Table,
                target_storage: StoragePolicy::Sparse,
                cascade_despawn: true,
            },
        );
        let p1 = w.spawn(Default::default())?;
        let p2 = w.spawn(Default::default())?;
        let c = w.spawn(Default::default())?;
        w.insert_component(c, ExternalLink { target: p1 });
        assert_eq!(
            w.component::<ExternalTargetList>(p1).map(|l| l.sources()),
            Some(&[c][..])
        );
        // Re-target from p1 -> p2 updates both ends cleanly.
        w.insert_component(c, ExternalLink { target: p2 });
        assert!(w.component::<ExternalTargetList>(p1).is_none());
        assert_eq!(
            w.component::<ExternalTargetList>(p2).map(|l| l.sources()),
            Some(&[c][..])
        );
        // Despawning p2 cascades to c.
        w.despawn(p2);
        assert!(!w.is_alive(c));
        Ok(())
    }

    #[test]
    fn archetypes_move_noncopy_rows_and_repair_indices() -> anyhow::Result<()> {
        use std::sync::Arc;
        let mut w = World::new(Default::default(), 2)?;
        let ids = (0..96)
            .map(|_| w.spawn(Default::default()))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let shared = Arc::new(1u32);
        for (i, &id) in ids.iter().enumerate() {
            if i % 2 == 0 {
                w.insert_component(id, shared.clone());
            }
            w.insert_component(id, format!("row{i}"));
            if i % 2 != 0 {
                w.insert_component(id, shared.clone());
            }
        }
        assert_eq!(w.insert_batch(ids.iter().copied().zip(0_u32..)), 96);
        assert_eq!(w.query_batches::<String>().count(), 1);
        assert_eq!(w.query3::<u32, String, Arc<u32>>().count(), 96);
        for (i, &id) in ids.iter().enumerate() {
            if i % 3 == 0 {
                w.despawn(id);
            }
            if i % 3 == 1 {
                w.remove_component::<Arc<u32>>(id);
            }
        }
        for (id, v, name) in w.query2::<u32, String>() {
            assert_eq!(ids[*v as usize], id);
            assert_eq!(name, &format!("row{v}"));
        }
        assert_eq!(w.query_batches::<u32>().count(), 2);
        assert_eq!(Arc::strong_count(&shared), 33);
        drop(w);
        assert_eq!(Arc::strong_count(&shared), 1);
        Ok(())
    }

    #[test]
    fn explicit_dependency_orders_deferred_edits_at_the_phase_barrier() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let id = w.spawn(Default::default())?;
        w.insert_component(id, 0u16);
        let mut schedule = Schedule::default();
        let last = schedule.add_read::<u16>(|id, _, _, edits| edits.insert(id, 2u8));
        let first = schedule.add_read::<u16>(|id, _, _, edits| edits.insert(id, 1u8));
        schedule.after(last, first);
        let ctx = SystemContext::default();
        schedule.run(&mut w, ctx)?;
        assert_eq!(w.component::<u8>(id), Some(&2));
        Ok(())
    }

    #[test]
    fn concurrent_shared_readers_conflicts_and_ordered_commit() -> anyhow::Result<()> {
        let pool = engine_jobs::WorkerPool::new("ecs-test", 2);
        for parallel in [false, true] {
            let mut w = World::new(Default::default(), 2)?;
            for i in 0..256 {
                let id = w.spawn(Default::default())?;
                w.insert_component(id, 3i32);
                w.insert_component(id, 1u32);
                if i % 2 == 0 {
                    w.insert_component(id, 2i64);
                }
            }
            let mut schedule = Schedule::default();
            schedule.add_with::<u32, i32>(|id, a, b, _, cmd| {
                *a += *b as u32;
                cmd.insert(id, 1u8);
            });
            schedule.add_with::<i64, i32>(|id, a, b, _, cmd| {
                *a += i64::from(*b);
                cmd.insert(id, 2u8);
            });
            schedule.add_read::<u32>(|_, a, _, _| assert_eq!(*a, 4));
            schedule.add_write::<i32>(|_, a, _, _| *a = 8);
            schedule.add_write::<i32>(|_, a, _, _| assert_eq!(*a, 8));
            schedule.add(|w, _, _| assert_eq!(w.query::<u8>().count(), 0));
            assert_eq!(schedule.stage_count(), 4);
            let ctx = SystemContext::default();
            if parallel {
                schedule.run_parallel(&mut w, ctx, &pool)?;
            } else {
                schedule.run(&mut w, ctx)?;
            }
            assert_eq!(
                w.query2::<u8, i64>()
                    .filter(|(_, a, b)| **a == 2 && **b == 5)
                    .count(),
                128
            );
            assert_eq!(w.query::<u8>().filter(|(_, v)| **v == 1).count(), 128);
        }
        Ok(())
    }

    #[test]
    fn packed_queries_survive_swap_remove_and_join_in_either_order() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let a = w.spawn(Default::default())?;
        let b = w.spawn(Default::default())?;
        let c = w.spawn(Default::default())?;
        for (id, x) in [(a, 1), (b, 2), (c, 3)] {
            assert!(w.insert_component(id, x));
        }
        w.insert_component(b, 10_u16);
        w.insert_component(c, 20_u16);
        w.insert_component(b, 4_i32);
        assert_eq!(w.query::<i32>().count(), 3);
        w.for_each_mut_with::<i32, u16>(|_, x, v| *x += i32::from(*v));
        w.for_each_mut_with::<u16, i32>(|_, x, v| *x += *v as u16);
        assert_eq!(w.query2::<u16, i32>().count(), 2);
        assert_eq!(w.query2::<i32, u16>().count(), 2);
        assert_eq!(w.remove_component::<i32>(a), Some(1));
        assert_eq!(w.component::<i32>(c), Some(&23));
        w.despawn(b);
        assert_eq!(
            w.query2::<u16, i32>().collect::<Vec<_>>(),
            vec![(c, &43, &23)]
        );
        assert_eq!(w.query2::<u16, String>().count(), 0);
        Ok(())
    }

    #[test]
    fn schedules_commit_once_and_stale_commands_cannot_edit_recycled_entities() -> anyhow::Result<()>
    {
        let mut w = World::new(Default::default(), 2)?;
        let old = w.spawn(Default::default())?;
        w.insert_component(old, 2_i32);
        let mut schedule = Schedule::default();
        schedule.add(|world, _, cmd| {
            for (id, value) in world.query_mut::<i32>() {
                *value += 1;
                cmd.despawn(id);
                cmd.spawn(Default::default(), |w, new| {
                    w.insert_component(new, 9_i32);
                });
                cmd.insert(id, 42_i32);
                cmd.remove::<i32>(id);
                cmd.transform(id, DVec3::X, Quat::IDENTITY, None);
            }
        });
        schedule.add(move |world, _, _| assert_eq!(world.component::<i32>(old), Some(&3)));
        schedule.run(&mut w, SystemContext::default())?;
        let (new, v) = w.query::<i32>().next().unwrap();
        assert_eq!(*v, 9);
        assert_eq!(old.index, new.index);
        assert_ne!(old, new);
        assert_eq!(w.world_position(new), Some(DVec3::ZERO));
        assert!(!w.insert_component(old, 1_u8));
        Ok(())
    }

    #[test]
    fn mobile_rows_keep_components_and_do_not_duplicate_on_reload() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let row = || EntitySpawnDesc {
            tags: EntityTags::MOVABLE | EntityTags::PHYSICS_CAPABLE,
            ..Default::default()
        };
        w.register_chunk_blueprint(ChunkBlueprint {
            detail_entities: vec![row(), row(), row()],
            ..Default::default()
        });
        let mut res_cursor = MessageCursor::<ResidencyEvent>::new();
        let mut phys_cursor = MessageCursor::<PhysicsActivityEvent>::new();
        w.update_streaming(DVec3::ZERO)?;
        let ids: Vec<_> = w
            .read_messages(&mut res_cursor)
            .filter(|e| e.activated)
            .map(|e| e.entity)
            .collect();
        for &id in &ids {
            w.insert_component(id, 17_u32);
        }
        // Moving the first row swaps the last into its slot. Both must retain their source identity.
        for &i in &[0, 2] {
            w.set_world_transform(ids[i], DVec3::X * 155., Quat::IDENTITY, None);
            if i == 0 {
                assert_eq!(w.migrate_dirty()?, 1);
            }
        }
        // The second write arrived in the same frame as a camera teleport.
        assert_eq!(
            w.update_streaming(DVec3::Z * 4000.)?.migrations_this_frame,
            1
        );
        assert_eq!(w.query::<u32>().count(), 2);
        assert!(!w.is_alive(ids[1]));
        let exited: Vec<_> = w
            .read_messages(&mut res_cursor)
            .filter(|e| !e.activated)
            .map(|e| e.entity)
            .collect();
        assert_eq!(exited, vec![ids[1]]);
        let stats = w.update_streaming(DVec3::ZERO)?;
        assert_eq!(stats.total_entities, 3);
        assert_eq!(stats.committed_entities, 1);
        let events: Vec<_> = w.read_messages(&mut res_cursor).copied().collect();
        assert_eq!(events.iter().filter(|e| e.activated).count(), 1);
        assert_eq!(events.iter().filter(|e| !e.activated).count(), 0);
        assert_eq!(w.component::<u32>(ids[2]), Some(&17));
        let mut live_movable = Vec::new();
        w.for_each_tagged(EntityTags::MOVABLE, EntityTags::PROXY_LAYER, |id| {
            live_movable.push(id)
        });
        assert_eq!(live_movable.len(), 3);
        w.set_entity_sim_active(ids[0], true);
        let _ = w.read_messages(&mut phys_cursor).count();
        w.set_entity_sim_active(ids[0], false);
        w.despawn(ids[0]);
        assert_eq!(
            w.read_messages(&mut phys_cursor)
                .filter(|e| !e.active)
                .map(|e| e.entity)
                .collect::<Vec<_>>(),
            vec![ids[0]]
        );
        assert_eq!(w.query::<u32>().count(), 1);
        Ok(())
    }

    #[test]
    fn failed_deferred_spawn_releases_its_handle_and_discards_the_tail() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 1)?;
        let mut ids = Vec::new();
        for x in 0..16 {
            ids.push(w.spawn(EntitySpawnDesc {
                world_position: DVec3::X * (200. * x as f64),
                ..Default::default()
            })?);
        }
        let mut cmd = Commands::default();
        cmd.insert(ids[0], 10_i32);
        cmd.spawn(
            EntitySpawnDesc {
                world_position: -DVec3::X * 256.,
                ..Default::default()
            },
            |_, _| panic!("initializer ran after a failed allocation"),
        );
        cmd.despawn(ids[0]);
        assert!(cmd.apply(&mut w).is_err());
        cmd.apply(&mut w)?;
        assert_eq!(w.component::<i32>(ids[0]), Some(&10));
        assert_eq!(
            w.registry.slots().iter().filter(|loc| loc.is_alive()).count(),
            16
        );
        assert_eq!(w.chunk_count(), 16);
        w.despawn(ids[1]);
        let new = w.spawn(EntitySpawnDesc {
            world_position: -DVec3::X * 256.,
            ..Default::default()
        })?;
        assert!(w.is_alive(new));
        assert_eq!(w.registry.slots().len(), 17);
        Ok(())
    }

    #[test]
    fn indexed_candidates_match_full_scan_on_teleport_and_source_separation() -> anyhow::Result<()>
    {
        let mut w = World::new(Default::default(), 2)?;
        let mut expected = Vec::new();
        for x in -60..60 {
            for z in -50..50 {
                let coord = IVec3::new(x, 0, z);
                w.register_chunk_blueprint(ChunkBlueprint {
                    coord,
                    ..Default::default()
                });
                expected.push((coord, ChunkResidency::Unloaded));
            }
        }
        let p = |x, z| DVec3::new(x, 0., z);
        for sources in [
            StreamSources::camera(p(-0.01, -130.)),
            StreamSources::camera(p(25., -130.)),
            StreamSources {
                authority: p(-6000., -4500.),
                view: p(3100., 2933.),
                predicted: p(3100., -2260.),
            },
            StreamSources::camera(p(2e8, -2e8)),
            StreamSources::camera(p(-1., -1.)),
        ] {
            let extra = [p(4100., -3500.), p(-2300., 1000.)];
            let origins = if sources.view.x > 0. && sources.view.x < 5000. {
                &extra[..]
            } else {
                &[]
            };
            w.set_simulation_origins(origins)?;
            let stats = w.stream_sync(sources)?;
            let mut unloaded = 0;
            for (coord, state) in &mut expected {
                *state = w
                    .config
                    .plan(sources, Default::default())
                    .target(*coord, *state, origins);
                unloaded += u32::from(*state == ChunkResidency::Unloaded);
                assert_eq!(
                    w.chunk(*coord)
                        .map_or(ChunkResidency::Unloaded, |c| c.residency),
                    *state,
                    "{coord:?}"
                );
            }
            assert_eq!(stats.unloaded_blueprints, unloaded);
        }
        Ok(())
    }

    #[test]
    fn paged_changes_active_bits_and_independent_cursors() -> anyhow::Result<()> {
        let mut world = World::new(Default::default(), 4)?;
        let ids = world.spawn_batch((0..1563).map(|i| (EntitySpawnDesc::default(), (i,))))?;
        let since = world.change_tick();
        assert_eq!(world.component_page_stats().runtime_pages, 4);
        for (i, &id) in ids.iter().enumerate() {
            world.set_entity_sim_active(id, i % 5 == 0 && i >= 512);
        }
        let active = world
            .query_active::<i32>()
            .map(|(id, _)| id)
            .collect::<Vec<_>>();
        assert_eq!(active.len(), world.component_page_stats().active);
        assert!(active.iter().all(|id| id.index >= 512 && id.index % 5 == 0));
        let mut schedule = Schedule::default();
        schedule.add_write::<i32>(|_, v, _, _| *v += 10);
        let pool = engine_jobs::WorkerPool::new("paged", 3);
        let ctx = SystemContext::default();
        schedule.run_parallel(&mut world, ctx, &pool)?;
        assert_eq!(
            world
                .query_changed::<i32>(since)
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            active
        );
        let after = world.change_tick();
        for _ in 0..1025 {
            world.insert_component(ids[0], 2u16);
        }
        let tail = ids[1023];
        *world.component_mut::<i32>(tail).unwrap() = 77;
        world.despawn(ids[512]);
        assert_eq!(
            world
                .query_changed::<i32>(after)
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            [tail]
        );
        assert_eq!(world.query_changed::<i32>(since).count(), active.len() + 1);
        assert_eq!(world.query_active::<i32>().count(), active.len());
        assert_eq!(world.query_added::<i32>(since).count(), 0);
        assert_eq!(world.query_changed::<i32>(0).count(), ids.len() - 1);
        let run = schedule.add_write::<i32>(|_, v, _, _| *v += 1);
        schedule.set_active_only(run, false);
        schedule.run(&mut world, ctx)?;
        assert_eq!(world.component::<i32>(ids[1]), Some(&2));
        Ok(())
    }
    #[test]
    fn unloading_pages_drops_values_and_preserves_neighbors_and_dynamic_addresses()
    -> anyhow::Result<()> {
        use std::sync::Arc;
        let mut world = World::new(Default::default(), 4)?;
        for x in 0..2 {
            world.register_chunk_blueprint(ChunkBlueprint {
                coord: IVec3::X * x,
                detail_entities: vec![
                    EntitySpawnDesc {
                        tags: EntityTags::PHYSICS_CAPABLE,
                        ..Default::default()
                    };
                    600
                ],
                ..Default::default()
            });
        }
        let mut res_cursor = MessageCursor::<ResidencyEvent>::new();
        world.update_streaming(DVec3::ZERO)?;
        let ids: Vec<_> = world
            .read_messages(&mut res_cursor)
            .filter(|e| e.activated)
            .map(|e| e.entity)
            .collect();
        assert_eq!(ids.len(), 1200);
        let shared = Arc::new(7);
        world.insert_batch(ids.iter().map(|&id| (id, shared.clone())));
        let mobile = world.spawn(EntitySpawnDesc {
            tags: EntityTags::SPATIALLY_LOADED | EntityTags::MOVABLE,
            ..Default::default()
        })?;
        world.insert_component(mobile, shared.clone());
        let addr = world.location(mobile).unwrap().archetype_row();
        let saved = ids
            .iter()
            .filter(|&&id| world.authored_cell(id) == Some(IVec3::X))
            .map(|&id| (id, world.location(id).unwrap().archetype_row()))
            .collect::<Vec<_>>();
        let tick = world.change_tick();
        world.set_world_transform(mobile, DVec3::X * 150., Quat::IDENTITY, None);
        assert_eq!(world.migrate_dirty()?, 1);
        assert_eq!(world.component_page_stats().cell_pages, 4);
        assert_eq!(world.component_page_stats().runtime_pages, 1);
        world.unload_chunk(IVec3::ZERO);
        assert_eq!(world.component_page_stats().cell_pages, 2);
        assert_eq!(world.component_page_stats().cached_pages, 2);
        assert_eq!(Arc::strong_count(&shared), 602);
        assert_eq!(world.location(mobile).unwrap().archetype_row(), addr);
        for (id, address) in saved {
            assert_eq!(world.location(id).unwrap().archetype_row(), address);
        }
        assert_eq!(world.removed_since::<Arc<i32>>(tick).unwrap().count(), 600);
        let _ = world.read_messages(&mut res_cursor).count();
        world.update_streaming(DVec3::ZERO)?;
        assert_eq!(world.component_page_stats().cell_pages, 2);
        let fresh: Vec<_> = world
            .read_messages(&mut res_cursor)
            .filter(|e| e.activated)
            .map(|e| e.entity)
            .collect();
        world.insert_batch(fresh.into_iter().map(|id| (id, shared.clone())));
        assert_eq!(world.component_page_stats().cached_pages, 0);
        assert_eq!(world.query_added::<Arc<i32>>(tick).count(), 600);
        Ok(())
    }

    #[test]
    fn sparse_storage_never_migrates_archetypes_and_cleans_up_on_despawn_and_unload()
    -> anyhow::Result<()> {
        #[derive(Debug, PartialEq)]
        struct Burning(f32);
        #[derive(Debug, PartialEq)]
        struct AlertedTag;

        let mut w = World::new(Default::default(), 2)?;
        let e = w.spawn(Default::default())?;
        w.insert_bundle(e, (10u32, 20i64));
        let before = w.location(e).unwrap().archetype_row();
        assert!(w.insert_sparse(e, Burning(5.0)));
        assert!(w.insert_sparse(e, AlertedTag));
        assert_eq!(
            w.location(e).unwrap().archetype_row(),
            before,
            "sparse attach must not migrate archetype rows"
        );
        assert_eq!(w.sparse::<Burning>(e), Some(&Burning(5.0)));
        assert!(w.has_sparse::<AlertedTag>(e));
        assert_eq!(w.sparse_entry_count(), 2);

        w.sparse_mut::<Burning>(e).unwrap().0 = 2.5;
        assert_eq!(w.remove_sparse::<Burning>(e), Some(Burning(2.5)));
        assert_eq!(w.location(e).unwrap().archetype_row(), before);
        assert_eq!(w.sparse_entry_count(), 1);

        // Despawn cleans up remaining sparse tags automatically.
        w.despawn(e);
        assert_eq!(w.sparse_entry_count(), 0);
        assert_eq!(w.query_sparse::<AlertedTag>().count(), 0);

        // Unloading a streamed chunk also cleans up sparse tags on its entities.
        let mut res_cursor = MessageCursor::<ResidencyEvent>::new();
        let _ = w.read_messages(&mut res_cursor).count();
        w.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::ZERO,
            detail_entities: vec![
                EntitySpawnDesc {
                    tags: EntityTags::PHYSICS_CAPABLE,
                    ..Default::default()
                };
                4
            ],
            ..Default::default()
        });
        w.update_streaming(DVec3::ZERO)?;
        let ids: Vec<_> = w
            .read_messages(&mut res_cursor)
            .filter(|e| e.activated)
            .map(|e| e.entity)
            .collect();
        for &id in &ids {
            assert!(w.insert_sparse(id, AlertedTag));
        }
        assert_eq!(w.sparse_entry_count(), 4);
        w.unload_chunk(IVec3::ZERO);
        assert_eq!(w.sparse_entry_count(), 0);
        Ok(())
    }

    #[test]
    fn multi_component_parallel_queries_filters_sparse_and_page_fragments() -> anyhow::Result<()> {
        #[derive(Debug, PartialEq)]
        struct Pos(f32);
        #[derive(Debug, PartialEq)]
        struct Vel(f32);
        #[derive(Debug, PartialEq)]
        struct Acc(f32);
        #[derive(Debug, PartialEq)]
        struct FrozenTag;
        #[derive(Debug, PartialEq)]
        struct Boost(f32);
        #[derive(Debug, PartialEq)]
        struct PageScale(f32);

        let mut w = World::new(Default::default(), 4)?;
        let pool = engine_jobs::WorkerPool::new("multi-query-test", 4);
        let ids = w.spawn_batch((0..600).map(|i| {
            (
                EntitySpawnDesc::default(),
                (Pos(i as f32), Vel(1.0), Acc(2.0)),
            )
        }))?;
        // Freeze the first 100 entities via archetype tag so `.without::<FrozenTag>()` skips them.
        for &id in &ids[..100] {
            w.insert_component(id, FrozenTag);
        }
        // Attach a sparse Boost to every even non-frozen entity.
        for (idx, &id) in ids[100..].iter().enumerate() {
            if idx % 2 == 0 {
                w.insert_sparse(id, Boost(10.0));
            }
            w.set_page_fragment(id, PageScale(2.0));
        }
        w.insert_resource(0.5_f32);

        let mut s = Schedule::default();
        // Multi-write + read + resource + sparse_read + without filter + page fragment!
        s.add_page_query(
            QueryBuilder::new()
                .write::<Pos>()
                .write::<Vel>()
                .read::<Acc>()
                .without::<FrozenTag>()
                .resource::<f32>()
                .sparse_read::<Boost>(),
            |mut page, _, _| {
                let dt = *page.resource::<f32>();
                let scale = page.page_fragment::<PageScale>().map_or(1.0, |p| p.0);
                let boost = page.sparse::<Boost>();
                let ids = page.ids();
                let active_mask = page.contention_mask();
                assert_ne!(
                    active_mask, 0,
                    "contention mask must record active worker bit"
                );
                let (acc, pos, vel) = page.read_and_write2::<Acc, Pos, Vel>();
                for i in 0..ids.len() {
                    let extra = boost.and_then(|b| b.get(ids[i])).map_or(0.0, |b| b.0);
                    vel[i].0 += acc[i].0 * dt * scale;
                    pos[i].0 += vel[i].0 + extra;
                }
            },
        );
        // Verify add_write_with2 runs cleanly after in a second wave due to Pos/Vel hazard.
        s.add_write_with2::<Acc, Pos, Vel>(|_, acc, pos, vel, _, _| {
            acc.0 = pos.0 + vel.0;
        });
        assert_eq!(s.stage_count(), 2);
        s.run_parallel(&mut w, SystemContext::default(), &pool)?;

        // Frozen entities untouched.
        assert_eq!(w.component::<Vel>(ids[0]), Some(&Vel(1.0)));
        assert_eq!(w.component::<Pos>(ids[0]), Some(&Pos(0.0)));
        // Non-frozen even entity: vel = 1 + 2 * 0.5 * 2 = 3.0; pos = 100 + 3 + 10 = 113.0; acc = 116.0
        assert_eq!(w.component::<Vel>(ids[100]), Some(&Vel(3.0)));
        assert_eq!(w.component::<Pos>(ids[100]), Some(&Pos(113.0)));
        assert_eq!(w.component::<Acc>(ids[100]), Some(&Acc(116.0)));
        // Non-frozen odd entity (no sparse Boost): pos = 101 + 3 = 104.0
        assert_eq!(w.component::<Pos>(ids[101]), Some(&Pos(104.0)));
        Ok(())
    }

    #[test]
    fn commands_byte_tape_reuses_capacity_appends_and_drops_unapplied_without_leaks()
    -> anyhow::Result<()> {
        use std::sync::Arc;

        #[derive(Clone)]
        struct Guard(Arc<()>);
        let mut w = World::new(Default::default(), 2)?;
        let e = w.spawn(Default::default())?;
        let token = Arc::new(());

        // 1. Unapplied Commands dropped cleanly (both `clear()` and `Drop`).
        {
            let mut cmd = Commands::default();
            let g = Guard(Arc::clone(&token));
            assert_eq!(Arc::strong_count(&g.0), 2);
            cmd.insert(e, g);
            cmd.edit_entity(e, {
                let t = Arc::clone(&token);
                move |_, _| {
                    let _keep = t;
                }
            });
            assert_eq!(Arc::strong_count(&token), 3);
            cmd.clear();
            assert_eq!(Arc::strong_count(&token), 1);

            cmd.insert(e, Guard(Arc::clone(&token)));
            assert_eq!(Arc::strong_count(&token), 2);
        }
        assert_eq!(Arc::strong_count(&token), 1);

        // 2. Append preserves insertion order, 16B alignment, and reuses tape capacity across frames.
        let mut a = Commands::default();
        let mut b = Commands::default();
        a.transform(e, DVec3::new(1.0, 2.0, 3.0), Quat::IDENTITY, None);
        a.insert(e, 10i32);
        b.insert(e, 42i32);
        b.insert(e, String::from("byte-tape"));
        a.append(&mut b);
        assert!(b.is_empty());
        assert_eq!(a.len(), 4);
        a.apply(&mut w)?;
        assert_eq!(w.component::<i32>(e), Some(&42));
        assert_eq!(w.component::<String>(e).map(String::as_str), Some("byte-tape"));
        let cap = a.tape_capacity_bytes();
        assert!(cap > 0);
        for _ in 0..8 {
            a.transform(e, DVec3::new(4.0, 5.0, 6.0), Quat::IDENTITY, None);
            a.insert(e, 77i32);
            a.apply(&mut w)?;
        }
        assert_eq!(a.tape_capacity_bytes(), cap, "tape must reuse capacity across frames");
        Ok(())
    }
}
