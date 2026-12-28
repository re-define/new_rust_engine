//! Multi-consumer typed `MessageBus` (`MessageCursor<M>`) and reactive `ObserverRegistry`.
//!
//! - **Messages** solve the destructive-drain problem: multiple independent modules
//!   (`BodyBindings`, `AgentSets`, `physical::sync_bone_colliders`, UI, audio, gameplay)
//!   each keep their own `MessageCursor<M>` and read every published event independently
//!   without clobbering sibling consumers or relying on fragile system-ordering drains.
//! - **Observers** provide typed reactive callbacks (`OnAdd<T>`, `OnInsert<T>`, `OnReplace<T>`,
//!   `OnRemove<T>`, or custom trigger events) executed cleanly at structural flush boundaries
//!   with `(&E, &World, &mut Commands)`.

use super::{Commands, Component};
use crate::World;
use engine_core::EntityId;
use std::{
    any::{Any, TypeId},
    collections::{HashMap, VecDeque},
    marker::PhantomData,
    sync::Arc,
};

/// Typed lifecycle trigger event fired to observers registered via `world.observe::<OnAdd<T>>(...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnAdd<T: Component> {
    pub entity: EntityId,
    pub tick: u64,
    _marker: PhantomData<fn() -> T>,
}
impl<T: Component> OnAdd<T> {
    pub fn new(entity: EntityId, tick: u64) -> Self {
        Self {
            entity,
            tick,
            _marker: PhantomData,
        }
    }
}

/// Typed lifecycle trigger event fired to observers registered via `world.observe::<OnInsert<T>>(...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnInsert<T: Component> {
    pub entity: EntityId,
    pub tick: u64,
    _marker: PhantomData<fn() -> T>,
}
impl<T: Component> OnInsert<T> {
    pub fn new(entity: EntityId, tick: u64) -> Self {
        Self {
            entity,
            tick,
            _marker: PhantomData,
        }
    }
}

/// Typed lifecycle trigger event fired to observers registered via `world.observe::<OnReplace<T>>(...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnReplace<T: Component> {
    pub entity: EntityId,
    pub tick: u64,
    _marker: PhantomData<fn() -> T>,
}
impl<T: Component> OnReplace<T> {
    pub fn new(entity: EntityId, tick: u64) -> Self {
        Self {
            entity,
            tick,
            _marker: PhantomData,
        }
    }
}

/// Typed lifecycle trigger event fired to observers registered via `world.observe::<OnRemove<T>>(...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnRemove<T: Component> {
    pub entity: EntityId,
    pub tick: u64,
    _marker: PhantomData<fn() -> T>,
}
impl<T: Component> OnRemove<T> {
    pub fn new(entity: EntityId, tick: u64) -> Self {
        Self {
            entity,
            tick,
            _marker: PhantomData,
        }
    }
}

/// Independent per-consumer read cursor into `World`'s `Messages<M>` channel.
#[derive(Debug)]
pub struct MessageCursor<M: Component> {
    world_id: u64,
    next_seq: u64,
    _marker: PhantomData<fn() -> M>,
}

impl<M: Component> Clone for MessageCursor<M> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<M: Component> Copy for MessageCursor<M> {}

impl<M: Component> Default for MessageCursor<M> {
    fn default() -> Self {
        Self {
            world_id: 0,
            next_seq: 0,
            _marker: PhantomData,
        }
    }
}

impl<M: Component> MessageCursor<M> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.world_id = 0;
        self.next_seq = 0;
    }
}

const DEFAULT_MESSAGE_RETAIN_EPOCHS: u64 = 2;
const MAX_MESSAGES_PER_CHANNEL: usize = 65_536;

/// Double-epoch retained ring channel for a single message type `M`.
pub struct MessageChannel<M: Component> {
    /// `(seq, epoch, message)`
    entries: VecDeque<(u64, u64, M)>,
    next_seq: u64,
    dropped_before: u64,
}

impl<M: Component> Default for MessageChannel<M> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            next_seq: 0,
            dropped_before: 0,
        }
    }
}

impl<M: Component> MessageChannel<M> {
    pub fn push(&mut self, epoch: u64, msg: M) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.entries.len() >= MAX_MESSAGES_PER_CHANNEL
            && let Some((old_seq, _, _)) = self.entries.pop_front()
        {
            self.dropped_before = old_seq.wrapping_add(1);
        }
        self.entries.push_back((seq, epoch, msg));
    }

    pub fn push_batch(&mut self, epoch: u64, msgs: impl IntoIterator<Item = M>) {
        for msg in msgs {
            self.push(epoch, msg);
        }
    }

    pub fn prune_older_than(&mut self, min_epoch: u64) {
        while let Some(&(seq, ep, _)) = self.entries.front() {
            if ep < min_epoch {
                self.entries.pop_front();
                self.dropped_before = seq.wrapping_add(1);
            } else {
                break;
            }
        }
    }

    pub fn read<'a>(
        &'a self,
        world_id: u64,
        cursor: &mut MessageCursor<M>,
    ) -> impl Iterator<Item = &'a M> {
        if cursor.world_id != world_id {
            cursor.world_id = world_id;
            cursor.next_seq = self.dropped_before;
        }
        let from = cursor.next_seq.max(self.dropped_before);
        let start = self.entries.partition_point(|&(seq, _, _)| seq < from);
        cursor.next_seq = self.next_seq;
        self.entries.range(start..).map(|(_, _, msg)| msg)
    }

    pub fn peek<'a>(
        &'a self,
        world_id: u64,
        cursor: &MessageCursor<M>,
    ) -> impl Iterator<Item = &'a M> {
        let from = if cursor.world_id != world_id {
            self.dropped_before
        } else {
            cursor.next_seq.max(self.dropped_before)
        };
        let start = self.entries.partition_point(|&(seq, _, _)| seq < from);
        self.entries.range(start..).map(|(_, _, msg)| msg)
    }

    pub fn missed(&self, world_id: u64, cursor: &MessageCursor<M>) -> bool {
        (cursor.world_id == world_id && cursor.next_seq < self.dropped_before)
            || (cursor.world_id == 0 && self.dropped_before > 0)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.dropped_before = self.next_seq;
    }
}

trait AnyMessageChannel: Any + Send + Sync {
    fn prune_older_than(&mut self, min_epoch: u64);
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<M: Component> AnyMessageChannel for MessageChannel<M> {
    fn prune_older_than(&mut self, min_epoch: u64) {
        MessageChannel::prune_older_than(self, min_epoch);
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// Multi-consumer typed message bus owned by `World`.
#[derive(Default)]
pub(crate) struct MessageBus {
    epoch: u64,
    channels: HashMap<TypeId, Box<dyn AnyMessageChannel>>,
}

impl MessageBus {
    pub(crate) fn send<M: Component>(&mut self, msg: M) {
        let ep = self.epoch;
        self.channel_mut::<M>().push(ep, msg);
    }

    pub(crate) fn send_batch<M: Component>(&mut self, msgs: impl IntoIterator<Item = M>) {
        let ep = self.epoch;
        self.channel_mut::<M>().push_batch(ep, msgs);
    }

    pub(crate) fn channel<M: Component>(&self) -> Option<&MessageChannel<M>> {
        self.channels
            .get(&TypeId::of::<M>())?
            .as_any()
            .downcast_ref::<MessageChannel<M>>()
    }

    fn channel_mut<M: Component>(&mut self) -> &mut MessageChannel<M> {
        self.channels
            .entry(TypeId::of::<M>())
            .or_insert_with(|| Box::new(MessageChannel::<M>::default()))
            .as_any_mut()
            .downcast_mut::<MessageChannel<M>>()
            .unwrap()
    }

    /// Advance the retention epoch (typically once per frame), pruning messages older than 2 epochs.
    pub(crate) fn advance_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        let min_epoch = self.epoch.saturating_sub(DEFAULT_MESSAGE_RETAIN_EPOCHS);
        for ch in self.channels.values_mut() {
            ch.prune_older_than(min_epoch);
        }
    }
}

/// Stable handle for unregistering an observer from `World`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObserverId(u64);

type ErasedObserverFn = Arc<dyn Fn(&dyn Any, &World, &mut Commands) + Send + Sync>;

struct ObserverEntry {
    id: ObserverId,
    callback: ErasedObserverFn,
}

/// Typed reactive observer registry owned by `World`.
#[derive(Default)]
pub(crate) struct ObserverRegistry {
    next_id: u64,
    by_event: HashMap<TypeId, Vec<ObserverEntry>>,
    pending: VecDeque<(TypeId, Box<dyn Any + Send + Sync>)>,
}

impl ObserverRegistry {
    pub(crate) fn register<E: Component>(
        &mut self,
        callback: impl Fn(&E, &World, &mut Commands) + Send + Sync + 'static,
    ) -> ObserverId {
        self.next_id += 1;
        let id = ObserverId(self.next_id);
        let erased: ErasedObserverFn = Arc::new(move |any, world, cmd| {
            let ev = any
                .downcast_ref::<E>()
                .expect("observer event type mismatch");
            callback(ev, world, cmd);
        });
        self.by_event
            .entry(TypeId::of::<E>())
            .or_default()
            .push(ObserverEntry {
                id,
                callback: erased,
            });
        id
    }

    pub(crate) fn unregister<E: Component>(&mut self, id: ObserverId) -> bool {
        let Some(list) = self.by_event.get_mut(&TypeId::of::<E>()) else {
            return false;
        };
        let before = list.len();
        list.retain(|e| e.id != id);
        let removed = list.len() != before;
        if list.is_empty() {
            self.by_event.remove(&TypeId::of::<E>());
        }
        removed
    }

    #[inline]
    pub(crate) fn has_observers(&self, ty: TypeId) -> bool {
        !self.by_event.is_empty() && self.by_event.contains_key(&ty)
    }

    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn enqueue<E: Component>(&mut self, event: E) {
        let ty = TypeId::of::<E>();
        if self.has_observers(ty) {
            self.pending.push_back((ty, Box::new(event)));
        }
    }

    pub(crate) fn pop_pending(&mut self) -> Option<(TypeId, Box<dyn Any + Send + Sync>)> {
        self.pending.pop_front()
    }

    pub(crate) fn callbacks(&self, ty: TypeId) -> Option<Vec<ErasedObserverFn>> {
        self.by_event
            .get(&ty)
            .map(|list| list.iter().map(|e| e.callback.clone()).collect())
    }
}

impl World {
    /// Publish a typed message to all independent `MessageCursor<M>` consumers.
    pub fn send_message<M: Component>(&mut self, message: M) {
        self.messages.send(message);
    }

    /// Publish a batch of typed messages to all independent `MessageCursor<M>` consumers.
    pub fn send_messages<M: Component>(&mut self, messages: impl IntoIterator<Item = M>) {
        self.messages.send_batch(messages);
    }

    /// Read all unread messages of type `M` using this consumer's independent `cursor`.
    /// Never removes messages for other consumers.
    pub fn read_messages<'a, M: Component>(
        &'a self,
        cursor: &mut MessageCursor<M>,
    ) -> impl Iterator<Item = &'a M> {
        let world_id = self.world_id();
        let range = self
            .messages
            .channel::<M>()
            .map(|ch| ch.read(world_id, cursor));
        range.into_iter().flatten()
    }

    /// Non-advancing peek over unread messages of type `M`.
    pub fn peek_messages<'a, M: Component>(
        &'a self,
        cursor: &MessageCursor<M>,
    ) -> impl Iterator<Item = &'a M> {
        let world_id = self.world_id();
        let range = self
            .messages
            .channel::<M>()
            .map(|ch| ch.peek(world_id, cursor));
        range.into_iter().flatten()
    }

    /// True if messages were pruned before `cursor` caught up (consumer should rebuild cache).
    pub fn messages_missed<M: Component>(&self, cursor: &MessageCursor<M>) -> bool {
        self.messages
            .channel::<M>()
            .is_some_and(|ch| ch.missed(self.world_id(), cursor))
    }

    /// Advance the message bus epoch (retaining 2 frames of history and pruning older messages).
    pub fn advance_message_epoch(&mut self) {
        self.messages.advance_epoch();
    }

    /// Register a typed observer for event `E` (e.g. `OnAdd<T>`, `OnRemove<T>`, `ResidencyEvent`,
    /// or custom gameplay events). Observers receive `(&E, &World, &mut Commands)`.
    pub fn observe<E: Component>(
        &mut self,
        callback: impl Fn(&E, &World, &mut Commands) + Send + Sync + 'static,
    ) -> ObserverId {
        self.observers.register(callback)
    }

    /// Remove a previously registered observer by `ObserverId`.
    pub fn unobserve<E: Component>(&mut self, id: ObserverId) -> bool {
        self.observers.unregister::<E>(id)
    }

    /// Trigger a typed event to all registered `observe::<E>` listeners.
    /// Enqueues safely if called inside a structural hook scope; flushes immediately otherwise.
    pub fn trigger<E: Component>(&mut self, event: E) {
        self.observers.enqueue(event);
        if self.events.flush_depth == 0 {
            self.flush_deferred_hooks();
        }
    }

    pub(crate) fn emit_lifecycle_observer<E: Component>(&mut self, event: E) {
        self.observers.enqueue(event);
    }

    pub(crate) fn flush_observers_inner(&mut self) {
        while let Some((ty, boxed)) = self.observers.pop_pending() {
            let Some(callbacks) = self.observers.callbacks(ty) else {
                continue;
            };
            let mut commands = Commands::default();
            for cb in &callbacks {
                cb(&*boxed, self, &mut commands);
            }
            if !commands.is_empty()
                && let Err(err) = commands.apply(self)
            {
                eprintln!("[ECS] observer deferred Commands::apply failed: {err:#}");
                debug_assert!(false, "observer Commands::apply failed: {err:#}");
            }
        }
    }
}
