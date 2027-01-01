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

mod dormant;
use crate::EntitySpawnDesc;
use anyhow::Result;
pub(crate) use dormant::{ActorState, ArchivedActor};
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
    #[serde(default)]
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
            self.runtime_entities.len() <= crate::world::registry::SOURCE_ROW_MASK as usize + 1,
            "too many saved runtime slots in {coord:?}"
        );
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
    pub(crate) dormant: dormant::DormantActors,
    // Independent authored and runtime generations. Clearing the saved
    // runtime overlay must not retarget references to unrelated blueprint rows.
    revisions: HashMap<IVec3, [u64; 2]>,
}

impl WorldPersistenceStore {
    pub(crate) fn source_revision(&self, from: crate::world::PromotedActor) -> Option<u64> {
        let runtime = from.slot.0 == crate::world::Layer::Runtime;
        if runtime {
            self.chunk_delta(from.source)?
                .runtime_entities
                .get(from.slot.1)?;
        }
        let rev = self
            .revisions
            .get(&from.source)
            .map_or(0, |r| r[usize::from(runtime)]);
        // Saturated generations are permanently retired.
        (rev != u64::MAX).then_some(rev)
    }

    pub(crate) fn replace_source(&mut self, coord: IVec3) {
        for rev in self.revisions.entry(coord).or_default() {
            *rev = rev.saturating_add(1);
        }
    }

    pub(crate) fn runtime_sources(&self) -> impl Iterator<Item = IVec3> + '_ {
        self.chunks
            .iter()
            .filter_map(|(&coord, delta)| (!delta.runtime_entities.is_empty()).then_some(coord))
    }

    pub(crate) fn destroyed_sources(
        &self,
    ) -> impl Iterator<Item = (IVec3, &HashSet<AuthoredSlotKey>)> {
        self.chunks.iter().filter_map(|(&coord, delta)| {
            (!delta.destroyed_slots.is_empty()).then_some((coord, &delta.destroyed_slots))
        })
    }

    pub(crate) fn changed_sources<'a>(
        &'a self,
        other: &'a Self,
    ) -> impl Iterator<Item = IVec3> + 'a {
        self.revisions
            .keys()
            .chain(other.revisions.keys())
            .copied()
            .filter(|c| self.revisions.get(c) != other.revisions.get(c))
    }

    /// No remaining gameplay deltas or actors. Identity generations survive
    /// a clear and still accompany the next save.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty() && self.dormant.is_empty()
    }

    #[inline]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
            + self
                .dormant
                .coords()
                .filter(|c| !self.chunks.contains_key(c))
                .count()
    }

    /// Number of saved dynamic actors currently outside the live ECS.
    pub fn dormant_count(&self) -> usize {
        self.dormant.len()
    }

    /// Inspect cold visual assets without materializing entities or allocating arena blocks.
    pub fn dormant_entities(&self) -> impl Iterator<Item = (IVec3, EntitySpawnDesc)> + '_ {
        self.dormant.entities()
    }

    /// An absent authoring cell must not also count this sleeping actor as a blueprint row.
    pub fn is_dormant_slot(&self, coord: IVec3, slot: AuthoredSlotKey) -> bool {
        self.dormant.slots(coord).is_some_and(|s| {
            s.contains_key(&(
                crate::world::Layer::from_source(slot.layer as u8),
                slot.index as usize,
            ))
        })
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
        self.dormant.forget_slot(coord, slot);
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
        self.dormant.forget_slot(coord, slot);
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
        self.dormant.clear_chunk(coord);
        if let Some(delta) = self.chunks.remove(&coord)
            && !delta.runtime_entities.is_empty()
        {
            let rev = &mut self.revisions.entry(coord).or_default()[1];
            *rev = rev.saturating_add(1);
        }
    }

    pub fn clear_all(&mut self) {
        self.dormant = Default::default();
        for (coord, delta) in self.chunks.drain() {
            if !delta.runtime_entities.is_empty() {
                let rev = &mut self.revisions.entry(coord).or_default()[1];
                *rev = rev.saturating_add(1);
            }
        }
    }

    // A noncanonical zero varint cannot prefix a postcard map emitted by the legacy writer.
    const MAGIC: &'static [u8] = b"\x80\0NREW";
    const VERSION: u8 = 2;

    /// Serialize an overlay, including sleeping actors. Use World::snapshot_persistence
    /// first when a save must also capture runtime actors that are currently awake.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.dormant.validate_sources(self)?;
        let mut bytes = Self::MAGIC.to_vec();
        bytes.push(Self::VERSION);
        bytes.extend(postcard::to_stdvec(self)?);
        Ok(bytes)
    }

    /// Accept the original single-map format as well as versioned actor archives.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let (store, rest) = if let Some(data) = bytes.strip_prefix(Self::MAGIC) {
            match data.split_first() {
                Some((&Self::VERSION, payload)) => postcard::take_from_bytes::<Self>(payload)?,
                Some((&1, payload)) => {
                    let ((chunks, dormant), rest) = postcard::take_from_bytes(payload)?;
                    let store = Self {
                        chunks,
                        dormant,
                        ..Self::default()
                    };
                    anyhow::ensure!(
                        !store.dormant.has_named_actors(),
                        "reserved actor identity key in v1 save"
                    );
                    (store, rest)
                }
                _ => anyhow::bail!("missing or unsupported persistence save version"),
            }
        } else {
            let (chunks, rest) = postcard::take_from_bytes(bytes)?;
            (
                Self {
                    chunks,
                    ..Default::default()
                },
                rest,
            )
        };
        anyhow::ensure!(rest.is_empty(), "trailing bytes in persistence save");
        store.dormant.validate_sources(&store)?;
        Ok(store)
    }
}

#[cfg(test)]
mod tests;
