//! Soft references follow actors across sleep, restore and generation changes.
//! They own neither ECS rows nor a residency lease.

use super::*;
use anyhow::ensure;
use serde::{Deserialize, Serialize};

/// Stable identity within one project's save and matching blueprint catalog.
/// A replacement at the same coordinate starts a new source generation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct PersistentEntityId(Identity);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
enum Identity {
    Slot(PromotedActor, u64),
    Direct(DirectKey),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub(crate) struct DirectKey {
    namespace: u64,
    object: u64,
}

impl DirectKey {
    pub(crate) const CODEC: &'static str = "world.actor-identity.v1";
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntityResolution {
    /// Published. Call is_entity_activated to distinguish a preload from an active entity.
    Resident(EntityId),
    /// Saved at its current coordinate, independent of the source cell.
    Dormant(IVec3),
    /// The source exists but its authored layer has not been published.
    Unloaded,
    /// Explicit tombstone in the authored delta.
    Destroyed,
    /// No matching source, direct key or surviving row.
    Missing,
}

/// A serialized reference contains only the identity. Neither a handle nor
/// its world stamp can escape the world that produced it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct EntityRef {
    pub identity: PersistentEntityId,
    #[serde(skip)]
    cached: Option<(u64, EntityId)>,
}

impl From<PersistentEntityId> for EntityRef {
    fn from(identity: PersistentEntityId) -> Self {
        Self {
            identity,
            cached: None,
        }
    }
}

impl EntityRef {
    pub fn resolve(&mut self, world: &World) -> EntityResolution {
        let stamp = world.world_id();
        if let Some((source, entity)) = self.cached
            && source == stamp
            && world.persistent_id(entity) == Some(self.identity)
        {
            return EntityResolution::Resident(entity);
        }
        let state = world.resolve_persistent_id(self.identity);
        self.cached = match state {
            EntityResolution::Resident(entity) => Some((stamp, entity)),
            _ => None,
        };
        state
    }
}

#[derive(Default)]
pub(super) struct Identities {
    // Allocate only for explicitly named actors.
    by_entity: HashMap<EntityId, DirectKey>,
    by_name: HashMap<DirectKey, EntityId>,
}

impl Identities {
    pub(super) fn validate(&self, store: &crate::WorldPersistenceStore) -> Result<()> {
        for &key in self.by_name.keys() {
            ensure!(
                store.dormant.destination(key).is_none(),
                "saved actor identity already live {key:?}"
            );
        }
        Ok(())
    }

    pub(super) fn attach(&mut self, key: DirectKey, entity: EntityId) {
        let prev = self.by_name.insert(key, entity);
        let old = self.by_entity.insert(entity, key);
        debug_assert!(prev.is_none() && old.is_none());
    }

    pub(super) fn release(&mut self, entity: EntityId) {
        if !self.by_entity.is_empty()
            && let Some(key) = self.by_entity.remove(&entity)
        {
            self.by_name.remove(&key);
        }
    }

    pub(super) fn key(&self, entity: EntityId) -> Option<DirectKey> {
        self.by_entity.get(&entity).copied()
    }

    pub(super) fn contains(&self, key: DirectKey) -> bool {
        self.by_name.contains_key(&key)
    }
}

impl World {
    /// Opt a direct spatial actor into soft references. The project supplies
    /// a stable key unique within its save. This does not pin the actor.
    pub fn bind_actor_identity(
        &mut self,
        entity: EntityId,
        namespace: u64,
        object: u64,
    ) -> Result<PersistentEntityId> {
        let key = DirectKey { namespace, object };
        let id = PersistentEntityId(Identity::Direct(key));
        if let Some(previous) = self.persistent_id(entity) {
            ensure!(
                previous == id,
                "entity {entity:?} already has another identity"
            );
            return Ok(id);
        }
        ensure!(
            self.spatial_sample(entity)
                .is_some_and(|s| Self::streamable_tags(s.tags)),
            "missing or non-streamable actor {entity:?}"
        );
        ensure!(
            !self.identities.contains(key) && self.persistence.dormant.destination(key).is_none(),
            "duplicate actor identity {key:?}"
        );
        self.identities.attach(key, entity);
        Ok(id)
    }

    /// The stable identity survives spatial moves and save/restore. Ordinary
    /// unbound direct spawns have only their generational EntityId.
    pub fn persistent_id(&self, entity: EntityId) -> Option<PersistentEntityId> {
        let loc = self.location(entity)?;
        if let Some(key) = self.identities.key(entity) {
            return Some(PersistentEntityId(Identity::Direct(key)));
        }
        let origin = self.entity_source(entity, loc)?;
        Some(PersistentEntityId(Identity::Slot(
            origin,
            self.persistence.source_revision(origin)?,
        )))
    }

    /// A cold slot lookup only searches its source layer. Long-lived callers
    /// should use EntityRef to cache the live handle across unchanged frames.
    pub fn resolve_persistent_id(&self, key: PersistentEntityId) -> EntityResolution {
        use EntityResolution::*;
        let (from, rev) = match key.0 {
            Identity::Direct(name) => {
                if let Some(&id) = self.identities.by_name.get(&name)
                    && self.is_alive(id)
                {
                    return Resident(id);
                }
                return self
                    .persistence
                    .dormant
                    .destination(name)
                    .map_or(Missing, Dormant);
            }
            Identity::Slot(from, rev) => (from, rev),
        };
        let PromotedActor { source, slot } = from;
        if self.persistence.source_revision(from) != Some(rev)
            || slot.1 > registry::SOURCE_ROW_MASK as usize
        {
            return Missing;
        }
        if let Some(&id) = self
            .partition
            .promoted
            .get(&source)
            .and_then(|s| s.get(&slot))
            && self.is_alive(id)
        {
            return Resident(id);
        }
        if let Some(&dest) = self
            .persistence
            .dormant
            .slots(source)
            .and_then(|s| s.get(&slot))
        {
            return Dormant(dest);
        }
        if let Some(layer) = crate::AuthoredLayerKind::from_u8(slot.0 as u8)
            && self.persistence.is_destroyed(
                source,
                crate::AuthoredSlotKey {
                    layer,
                    index: slot.1 as u32,
                },
            )
        {
            return Destroyed;
        }
        if self.chunk_residency(source) == ChunkResidency::Unloaded {
            return if self.partition.blueprints.contains_key(&source) {
                Unloaded
            } else {
                Missing
            };
        }
        let arena = &self.spatial.arena;
        for &block in &self.spatial.chunks[&source].blocks {
            if arena.header(block).archetype_id != slot.0.owner() {
                continue;
            }
            for &id in block_soa::ids(arena.block_bytes(block)) {
                let loc = &self.registry.locations[id.index as usize];
                if loc.source_layer() == slot.0 as u8 && loc.source_row() as usize == slot.1 {
                    return Resident(id);
                }
            }
        }
        Missing
    }
}
