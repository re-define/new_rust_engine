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
mod enabled;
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
pub use events::{KinematicPoseEvent, PhysicsActivityEvent, ResidencyEvent, StructuralEvent};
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
    Added, Changed, ComponentDelta, DeltaCursor, DeltaWindow, QueryPage, RemovedEvents, With,
    Without, WorldFetch, WorldFilter,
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
            let (boxed, f) = unsafe {
                ptr.cast::<(Box<P>, fn(P, &mut World) -> anyhow::Result<()>)>()
                    .read()
            };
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
            let (value, f) = unsafe {
                ptr.cast::<(P, fn(P, &mut World) -> anyhow::Result<()>)>()
                    .read()
            };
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
mod tests;
