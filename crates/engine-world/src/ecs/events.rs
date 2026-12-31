//! Unified structural change event outlet & deferred hook flush coordinator.
//!
//! All structural mutations (`spawn`, `despawn`, `set_tags`, `set_entity_activity`,
//! `set_world_transform`, residency toggles, component add/replace/remove, resource edits)
//! route their side-effects and notifications through ONE outlet (`World::emit_structural`),
//! eliminating scattered ad-hoc side-channel ledgers.

use super::metadata::HookQueue;
use crate::{SystemActivity, World};
use engine_core::{EntityId, EntityTags};
use std::{any::TypeId, collections::VecDeque};

/// Canonical structural mutation event emitted by `World`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructuralEvent {
    Spawned {
        entity: EntityId,
        activated: bool,
        tags: EntityTags,
    },
    Despawned {
        entity: EntityId,
        was_activated: bool,
        tags: EntityTags,
    },
    ResidencyChanged {
        entity: EntityId,
        activated: bool,
    },
    TagsChanged {
        entity: EntityId,
        previous: EntityTags,
        current: EntityTags,
    },
    ActivityChanged {
        entity: EntityId,
        previous: SystemActivity,
        current: SystemActivity,
    },
    TransformChanged {
        entity: EntityId,
        tags: EntityTags,
    },
    ComponentAdded {
        entity: EntityId,
        component: TypeId,
        tick: u64,
    },
    ComponentInserted {
        entity: EntityId,
        component: TypeId,
        tick: u64,
    },
    ComponentReplaced {
        entity: EntityId,
        component: TypeId,
        tick: u64,
    },
    ComponentRemoved {
        entity: EntityId,
        component: TypeId,
        tick: u64,
    },
    ResourceChanged {
        resource: TypeId,
        tick: u64,
    },
    ResourceRemoved {
        resource: TypeId,
        tick: u64,
    },
}

/// Typed cross-module message: an entity entered or exited `Activated` residency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidencyEvent {
    pub entity: EntityId,
    pub activated: bool,
}

/// Typed cross-module message: an entity's `PHYSICS_ACTIVE` state changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicsActivityEvent {
    pub entity: EntityId,
    pub active: bool,
}

/// Typed cross-module message: an active non-dynamic, non-mover body had its world transform edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KinematicPoseEvent {
    pub entity: EntityId,
}

/// Unified structural event hub owned by `World`.
/// Holds the deferred hook action queue, re-entrancy flush depth guard, and bounded event journal.
#[derive(Default)]
pub(crate) struct StructuralEventBus {
    pub(crate) hook_queue: HookQueue,
    pub(crate) flush_depth: u32,
    journal: VecDeque<(u64, StructuralEvent)>,
    journal_seq: u64,
    pub(crate) residency_epoch: u64,
}

const STRUCTURAL_JOURNAL_LIMIT: usize = 8192;
const MAX_DEFERRED_WAVES: usize = 65_536;
const RETAINED_HOOK_ACTIONS: usize = 8192;

impl StructuralEventBus {
    /// Each collection starts empty. Nested edits cannot observe or consume
    /// commands that were already pending in the current wave.
    pub(crate) fn take_hook_buffer(&mut self) -> HookQueue {
        if self.hook_queue.is_empty() {
            std::mem::take(&mut self.hook_queue)
        } else {
            HookQueue::default()
        }
    }

    pub(crate) fn enqueue_hooks(&mut self, mut queue: HookQueue) {
        if self.hook_queue.is_empty() {
            // Adopt a bulk retirement without a second allocation or copy.
            self.hook_queue = queue;
        } else {
            self.hook_queue.actions.append(&mut queue.actions);
        }
    }

    pub(crate) fn push_journal(&mut self, event: StructuralEvent) {
        self.journal_seq = self.journal_seq.wrapping_add(1);
        if self.journal.len() >= STRUCTURAL_JOURNAL_LIMIT {
            self.journal.pop_front();
        }
        self.journal.push_back((self.journal_seq, event));
    }

    pub(crate) fn journal_since(
        &self,
        since_seq: u64,
    ) -> impl Iterator<Item = (u64, StructuralEvent)> + '_ {
        let start = self.journal.partition_point(|&(seq, _)| seq <= since_seq);
        self.journal.range(start..).copied()
    }

    pub(crate) fn journal_seq(&self) -> u64 {
        self.journal_seq
    }
}

impl World {
    /// Sequence cursor of the unified structural event journal.
    #[inline]
    pub fn structural_event_seq(&self) -> u64 {
        self.events.journal_seq()
    }

    /// Inspect recent `StructuralEvent`s emitted after `since_seq`.
    pub fn structural_events_since(
        &self,
        since_seq: u64,
    ) -> impl Iterator<Item = (u64, StructuralEvent)> + '_ {
        self.events.journal_since(since_seq)
    }

    /// Enter a structural mutation scope; hooks triggered inside only enqueue and are flushed
    /// atomically when the outermost scope exits.
    #[inline]
    pub(crate) fn begin_structural_scope(&mut self) {
        self.events.flush_depth += 1;
    }

    /// Exit a structural mutation scope, flushing deferred hook actions and observers at depth 0.
    #[inline]
    pub(crate) fn end_structural_scope(&mut self) {
        debug_assert!(self.events.flush_depth > 0);
        self.events.flush_depth -= 1;
        if self.events.flush_depth == 0 {
            self.flush_deferred_hooks();
        }
    }

    /// Each wave drains exactly the entries present at its start. Count causal
    /// depth, not fan-out: one cell can legitimately retire >65,536 links.
    pub fn flush_deferred_hooks(&mut self) {
        if self.events.flush_depth > 0 {
            return;
        }
        self.events.flush_depth += 1;
        let mut waves = 0;
        let mut advance = || {
            waves += 1;
            assert!(
                waves <= MAX_DEFERRED_WAVES,
                "ECS deferred hook or observer cycle exceeded {MAX_DEFERRED_WAVES} waves"
            );
        };
        loop {
            while !self.events.hook_queue.is_empty() {
                advance();
                for _ in 0..self.events.hook_queue.actions.len() {
                    let action = self.events.hook_queue.actions.pop_front().unwrap();
                    action.execute(self);
                }
            }
            // Preserve observer FIFO before returning to observer-generated hooks.
            while self.observers.has_pending() {
                advance();
                self.flush_observer_wave();
            }
            if self.events.hook_queue.is_empty() {
                break;
            }
        }
        // Retain small buffers across waves. This is a cache bound only,
        // never a limit on the number of actions a cell may enqueue.
        if self.events.hook_queue.actions.capacity() > RETAINED_HOOK_ACTIONS {
            self.events.hook_queue = HookQueue::default();
        }
        self.events.flush_depth -= 1;
    }

    /// Single canonical outlet for structural world changes.
    /// Centrally derives residency, physics-active transitions, kinematic poses, and typed messages
    /// so no mutation site maintains ad-hoc duplicate ledgers.
    pub(crate) fn emit_structural(&mut self, event: StructuralEvent) {
        self.events.push_journal(event);
        match event {
            StructuralEvent::Spawned {
                entity,
                activated,
                tags,
            } => {
                if activated {
                    self.events.residency_epoch = self.events.residency_epoch.wrapping_add(1);
                    self.messages.send(ResidencyEvent {
                        entity,
                        activated: true,
                    });
                }
                if tags.contains(EntityTags::PHYSICS_ACTIVE) {
                    self.messages.send(PhysicsActivityEvent {
                        entity,
                        active: true,
                    });
                }
            }
            StructuralEvent::Despawned {
                entity,
                was_activated,
                tags,
            } => {
                if was_activated {
                    self.events.residency_epoch = self.events.residency_epoch.wrapping_add(1);
                    self.messages.send(ResidencyEvent {
                        entity,
                        activated: false,
                    });
                }
                if tags.contains(EntityTags::PHYSICS_ACTIVE) {
                    self.messages.send(PhysicsActivityEvent {
                        entity,
                        active: false,
                    });
                }
            }
            StructuralEvent::ResidencyChanged { entity, activated } => {
                self.events.residency_epoch = self.events.residency_epoch.wrapping_add(1);
                self.messages.send(ResidencyEvent { entity, activated });
            }
            StructuralEvent::TagsChanged {
                entity,
                previous,
                current,
            } => {
                let before = previous.contains(EntityTags::PHYSICS_ACTIVE);
                let after = current.contains(EntityTags::PHYSICS_ACTIVE);
                if before != after {
                    self.messages.send(PhysicsActivityEvent {
                        entity,
                        active: after,
                    });
                }
            }
            StructuralEvent::ActivityChanged { .. } => {}
            StructuralEvent::TransformChanged { entity, tags } => {
                if !self.spatial_grid.is_empty()
                    && let Some(&idx) = self.component::<crate::SpatialIndexed>(entity)
                    && let Some(pos) = self.world_position(entity)
                {
                    self.spatial_grid.upsert(entity, pos, idx.radius, idx.mask);
                }
                if tags.contains(EntityTags::PHYSICS_ACTIVE)
                    && !tags.intersects(EntityTags::DYNAMIC_BODY | EntityTags::MOVER_ENABLED)
                {
                    self.messages.send(KinematicPoseEvent { entity });
                }
            }
            StructuralEvent::ComponentRemoved { entity, .. } => {
                // Dropping an external owner, relation, or unsupported column may
                // release a distant actor even if the camera remains stationary.
                self.refresh_runtime_owner(entity);
            }
            StructuralEvent::ComponentAdded { .. }
            | StructuralEvent::ComponentInserted { .. }
            | StructuralEvent::ComponentReplaced { .. }
            | StructuralEvent::ResourceChanged { .. }
            | StructuralEvent::ResourceRemoved { .. } => {}
        }
    }
}

impl StructuralEventBus {
    /// One epoch per cell, including zero-entity visual pages. Deliver both journals
    /// while visiting the existing block columns instead of materializing another ID list.
    pub(crate) fn emit_residency_batch(
        &mut self,
        messages: &mut super::MessageBus,
        ids: impl Iterator<Item = EntityId>,
        activated: bool,
    ) {
        self.residency_epoch = self.residency_epoch.wrapping_add(1);
        messages.send_batch(ids.map(|entity| {
            self.push_journal(StructuralEvent::ResidencyChanged { entity, activated });
            ResidencyEvent { entity, activated }
        }));
    }
}
