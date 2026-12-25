//! Dynamic Entity Persistence Delta Layer (`WorldPersistenceStore`).
//!
//! Because streamed `.wcell` chunk blueprints are immutable cooked assets, gameplay
//! mutations (looted chests, destroyed crates, moved props, opened doors, custom quest
//! state) are recorded per spatial chunk as compact deltas (`ChunkDelta`) keyed by
//! stable authored slot identity (`AuthoredSlotKey`).
//!
//! When a chunk unloads and later reloads, `World::prepare_row` automatically:
//! - skips destroyed authored slots so they stay gone;
//! - patches mutated authored slots with their persisted transform, tags, and custom state;
//! - supports full SaveGame binary (`postcard`) and JSON serialization.

use crate::EntitySpawnDesc;
use anyhow::Result;
use engine_core::EntityTags;
use glam::{DVec3, IVec3, Quat, Vec3};
use std::collections::{HashMap, HashSet};

/// Identifies which immutable `.wcell` blueprint layer an authored entity came from.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[repr(u8)]
pub enum AuthoredLayerKind {
    Proxy = 1,
    Detail = 2,
    Shared = 3,
}

impl AuthoredLayerKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Proxy),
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
    chunks: HashMap<IVec3, ChunkDelta>,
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
        self.chunks.get(&coord)
    }

    pub fn mark_destroyed(&mut self, coord: IVec3, slot: AuthoredSlotKey) {
        let delta = self.chunks.entry(coord).or_default();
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
        let delta = self.chunks.entry(coord).or_default();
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
        self.chunks
            .entry(coord)
            .or_default()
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

    /// Serialize to JSON for human-readable save inspection or debug snapshots.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Deserialize from JSON.
    pub fn from_json(json: &str) -> Result<Self> {
        Ok(serde_json::from_str(json)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChunkBlueprint, EntitySpawnDesc, StreamSources, World};

    #[test]
    fn persistence_deltas_survive_chunk_unload_reload_and_savegame_roundtrip() -> Result<()> {
        let mut world = World::new(Default::default(), 2)?;
        world.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::ZERO,
            detail_entities: vec![
                EntitySpawnDesc {
                    name: "CrateA".into(),
                    world_position: DVec3::new(10.0, 0.0, 10.0),
                    tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE,
                    ..Default::default()
                },
                EntitySpawnDesc {
                    name: "ChestB".into(),
                    world_position: DVec3::new(20.0, 0.0, 10.0),
                    tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });

        let mut res_cursor = crate::MessageCursor::<crate::ResidencyEvent>::new();
        // 1. Load chunk (0,0)
        world.stream_sync(StreamSources::camera(DVec3::ZERO))?;
        let ids: Vec<_> = world
            .read_messages(&mut res_cursor)
            .filter(|e| e.activated)
            .map(|e| e.entity)
            .collect();
        assert_eq!(ids.len(), 2);
        let crate_a = ids
            .iter()
            .copied()
            .find(|&id| world.name(id) == Some("CrateA"))
            .unwrap();
        let chest_b = ids
            .iter()
            .copied()
            .find(|&id| world.name(id) == Some("ChestB"))
            .unwrap();

        // 2. Destroy CrateA permanently, move ChestB and attach custom "opened" byte payload.
        assert!(world.record_authored_destroyed(crate_a));
        assert!(!world.is_alive(crate_a));
        let new_pos = DVec3::new(24.5, 1.25, 13.0);
        let new_rot = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        world.set_world_transform(chest_b, new_pos, new_rot, Some(Vec3::splat(1.5)));
        assert!(world.record_authored_state(chest_b, b"looted=1".to_vec()));

        // 3. Serialize SaveGame binary bytes, unload chunk, create a brand-new World with the saved deltas!
        let save_bytes = world.persistence().to_bytes()?;
        world.unload_chunk(IVec3::ZERO);

        let restored_store = WorldPersistenceStore::from_bytes(&save_bytes)?;
        let mut world2 = World::new(Default::default(), 2)?;
        world2.load_persistence(restored_store);
        world2.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::ZERO,
            detail_entities: vec![
                EntitySpawnDesc {
                    name: "CrateA".into(),
                    world_position: DVec3::new(10.0, 0.0, 10.0),
                    tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE,
                    ..Default::default()
                },
                EntitySpawnDesc {
                    name: "ChestB".into(),
                    world_position: DVec3::new(20.0, 0.0, 10.0),
                    tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });

        let mut res_cursor2 = crate::MessageCursor::<crate::ResidencyEvent>::new();
        let stats = world2.stream_sync(StreamSources::camera(DVec3::ZERO))?;
        assert_eq!(stats.total_entities, 1, "destroyed CrateA must stay gone");
        let reloaded: Vec<_> = world2
            .read_messages(&mut res_cursor2)
            .filter(|e| e.activated)
            .map(|e| e.entity)
            .collect();
        assert_eq!(reloaded.len(), 1);
        let reloaded_chest = reloaded[0];
        assert_eq!(world2.name(reloaded_chest), Some("ChestB"));
        let pos = world2.world_position(reloaded_chest).unwrap();
        assert!((pos - new_pos).length() < 1e-4);
        assert_eq!(
            world2.persisted_custom_state(reloaded_chest),
            Some(b"looted=1".as_slice())
        );
        Ok(())
    }

    #[test]
    fn runtime_entities_in_chunk_delta_restore_on_sync_and_staged_reload() -> Result<()> {
        for max_spawns in [256usize, 1usize] {
            let mut world = World::new(
                crate::StreamingConfig {
                    max_spawns_per_frame: max_spawns,
                    ..Default::default()
                },
                2,
            )?;
            world.persistence_mut().add_runtime_entity(
                IVec3::ZERO,
                EntitySpawnDesc {
                    name: "DroppedSword".into(),
                    world_position: DVec3::new(14.0, 1.5, 9.0),
                    tags: EntityTags::VISIBLE,
                    ..Default::default()
                },
                b"durability=77".to_vec(),
            );
            let save_bytes = world.persistence().to_bytes()?;
            let restored = WorldPersistenceStore::from_bytes(&save_bytes)?;

            let mut world2 = World::new(
                crate::StreamingConfig {
                    max_spawns_per_frame: max_spawns,
                    ..Default::default()
                },
                2,
            )?;
            world2.load_persistence(restored);
            world2.register_chunk_blueprint(ChunkBlueprint {
                coord: IVec3::ZERO,
                detail_entities: vec![EntitySpawnDesc {
                    name: "AuthoredRock".into(),
                    world_position: DVec3::new(5.0, 0.0, 5.0),
                    tags: EntityTags::VISIBLE,
                    ..Default::default()
                }],
                shared_entities: vec![EntitySpawnDesc {
                    name: "SharedLamp".into(),
                    world_position: DVec3::new(8.0, 2.0, 8.0),
                    tags: EntityTags::VISIBLE,
                    ..Default::default()
                }],
                ..Default::default()
            });

            if max_spawns == 256 {
                world2.stream_sync(StreamSources::camera(DVec3::ZERO))?;
            } else {
                loop {
                    let s = world2.stream_frame(StreamSources::camera(DVec3::ZERO))?;
                    if s.deferred_transitions == 0 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }

            assert_eq!(world2.last_streaming_stats.total_entities, 3);
            let mut found_sword = None;
            world2.for_each_entity(|_, _, _, row| {
                if world2.name(row.id) == Some("DroppedSword") {
                    found_sword = Some(row.id);
                }
            });
            let sword_id = found_sword.expect("persisted runtime entity must be spawned");
            assert!(
                (world2.world_position(sword_id).unwrap() - DVec3::new(14.0, 1.5, 9.0)).length()
                    < 1e-4
            );
            assert_eq!(
                world2.persisted_custom_state(sword_id),
                Some(b"durability=77".as_slice())
            );
            // Must NOT collide with authored slot 0 when record_authored_destroyed is called.
            assert!(!world2.record_authored_destroyed(sword_id));
            assert!(world2.is_alive(sword_id));

            // Unload and reload must cleanly retire and restore exactly once (no duplication).
            world2.stream_sync(StreamSources::camera(DVec3::X * 5000.0))?;
            assert_eq!(world2.last_streaming_stats.total_entities, 0);
            world2.stream_sync(StreamSources::camera(DVec3::ZERO))?;
            assert_eq!(world2.last_streaming_stats.total_entities, 3);
        }
        Ok(())
    }
}
