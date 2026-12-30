//! Dynamic Entity Persistence Delta Layer (`WorldPersistenceStore`).
//!
//! Because streamed `.wcell` chunk blueprints are immutable cooked assets, gameplay
//! mutations (looted chests, destroyed crates, moved props, opened doors, custom quest
//! state) are recorded per spatial chunk as compact deltas (`ChunkDelta`) keyed by
//! stable authored slot identity (`AuthoredSlotKey`).
//!
//! When a chunk unloads and later reloads, `World::prepare_row` automatically:
//! - skips destroyed authored slots so they stay gone;
//! - patches surviving authored slots with their persisted transform and tags.
//!
//! Gameplay reads opaque bytes through `World::persisted_custom_state`. Save files use `postcard`.

use crate::EntitySpawnDesc;
use anyhow::Result;
use engine_core::EntityTags;
use glam::{DVec3, IVec3, Quat, Vec3};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

/// Identifies which immutable `.wcell` blueprint layer an authored entity came from.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[repr(u8)]
pub enum AuthoredLayerKind {
    Detail = 2,
    Shared = 3,
}

impl AuthoredLayerKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            2 => Some(Self::Detail),
            3 => Some(Self::Shared),
            _ => None,
        }
    }
}

/// Stable authored entity key within a spatial chunk across unload/reload cycles.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct AuthoredSlotKey {
    pub layer: AuthoredLayerKind,
    pub index: u32,
}

/// Persisted state delta for a single authored entity slot.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PersistedEntityState {
    pub world_position: DVec3,
    pub rotation: Quat,
    pub scale: Vec3,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<EntityTags>,
    /// Opaque gameplay-defined state bytes (e.g. chest opened flag, door angle, HP).
    #[serde(default)]
    pub custom_state: Vec<u8>,
}

/// Runtime-spawned dynamic entity persisted inside a chunk across unload/reload cycles.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PersistedRuntimeEntity {
    pub desc: EntitySpawnDesc,
    #[serde(default)]
    pub custom_state: Vec<u8>,
}

/// Per-chunk dynamic persistence overlay applied on top of an immutable `ChunkBlueprint`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ChunkDelta {
    pub destroyed_slots: HashSet<AuthoredSlotKey>,
    pub mutated_slots: HashMap<AuthoredSlotKey, PersistedEntityState>,
    pub runtime_entities: Vec<PersistedRuntimeEntity>,
}

impl ChunkDelta {
    /// Validate once before either the synchronous or the staged publisher
    /// acquires spatial rows. A save must not change a row's lifetime.
    pub(crate) fn validate_for_streaming(&self, coord: IVec3) -> Result<()> {
        anyhow::ensure!(
            self.runtime_entities.is_empty() || crate::EntityLocation::supports_chunk(coord),
            "saved entity chunk outside 16-bit range: {coord:?}"
        );
        for (i, row) in self.runtime_entities.iter().enumerate() {
            anyhow::ensure!(
                row.desc.valid_for_streaming(),
                "invalid saved runtime row {i} in {coord:?}"
            );
        }
        for (slot, state) in &self.mutated_slots {
            anyhow::ensure!(
                state.world_position.is_finite()
                    && state.rotation.is_normalized()
                    && state.scale.is_finite()
                    && state
                        .tags
                        .is_none_or(|t| !t.contains(EntityTags::PERSISTENT)),
                "invalid saved transform or tags at {slot:?} in {coord:?}"
            );
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.destroyed_slots.is_empty()
            && self.mutated_slots.is_empty()
            && self.runtime_entities.is_empty()
    }
}

/// SaveGame-ready store of all per-chunk persistence deltas across the open world.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WorldPersistenceStore {
    // A staged cell observes its delta by allocation identity. Serde writes only
    // the wrapped ChunkDelta, so existing save files have the same wire format.
    chunks: HashMap<IVec3, Arc<ChunkDelta>>,
}

impl WorldPersistenceStore {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    #[inline]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    pub fn chunk_delta(&self, coord: IVec3) -> Option<&ChunkDelta> {
        self.chunks.get(&coord).map(Arc::as_ref)
    }

    /// Hold a consistent view only during synchronous publication. Across
    /// frames a staged build must not force copy-on-write of the saved rows.
    pub(crate) fn snapshot_delta(&self, coord: IVec3) -> Option<Arc<ChunkDelta>> {
        self.chunks.get(&coord).cloned()
    }

    pub(crate) fn watch_delta(&self, coord: IVec3) -> Option<Weak<ChunkDelta>> {
        self.chunks.get(&coord).map(Arc::downgrade)
    }

    fn edit_delta(&mut self, coord: IVec3) -> &mut ChunkDelta {
        // A lone weak observer is detached without cloning the delta. Writes to
        // another cell never invalidate an in-progress build.
        Arc::make_mut(self.chunks.entry(coord).or_default())
    }

    pub fn mark_destroyed(&mut self, coord: IVec3, slot: AuthoredSlotKey) {
        let delta = self.edit_delta(coord);
        delta.mutated_slots.remove(&slot);
        delta.destroyed_slots.insert(slot);
    }

    pub fn is_destroyed(&self, coord: IVec3, slot: AuthoredSlotKey) -> bool {
        self.chunks
            .get(&coord)
            .is_some_and(|d| d.destroyed_slots.contains(&slot))
    }

    pub fn record_mutation(
        &mut self,
        coord: IVec3,
        slot: AuthoredSlotKey,
        state: PersistedEntityState,
    ) {
        let delta = self.edit_delta(coord);
        delta.destroyed_slots.remove(&slot);
        delta.mutated_slots.insert(slot, state);
    }

    pub fn mutated_state(
        &self,
        coord: IVec3,
        slot: AuthoredSlotKey,
    ) -> Option<&PersistedEntityState> {
        self.chunks.get(&coord)?.mutated_slots.get(&slot)
    }

    pub fn add_runtime_entity(
        &mut self,
        coord: IVec3,
        desc: EntitySpawnDesc,
        custom_state: Vec<u8>,
    ) {
        self.edit_delta(coord)
            .runtime_entities
            .push(PersistedRuntimeEntity { desc, custom_state });
    }

    pub fn clear_chunk(&mut self, coord: IVec3) {
        self.chunks.remove(&coord);
    }

    pub fn clear_all(&mut self) {
        self.chunks.clear();
    }

    /// Serialize all world persistence deltas into compact binary SaveGame bytes (`postcard`).
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_stdvec(self)?)
    }

    /// Deserialize world persistence deltas from binary SaveGame bytes (`postcard`).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let (store, rest) = postcard::take_from_bytes(bytes)?;
        anyhow::ensure!(rest.is_empty(), "trailing bytes in persistence save");
        Ok(store)
    }
}

#[cfg(test)]
mod tests;
