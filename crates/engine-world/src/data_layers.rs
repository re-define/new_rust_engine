//! Runtime Data Layer Switching (`DataLayerManager`), inspired by UE 5.10 `UDataLayerManager`.
//!
//! Allows dynamic toggling of world content overlays (quest phases, seasonal snow/festival
//! dressings, destructible fortress ruins, time-of-day props) across three runtime states:
//! - `Unloaded`: inert / not mounted.
//! - `Loaded`: blueprint/data staged in memory, visuals & entities not active.
//! - `Activated`: zero-entity `FastGeoPage` overlays mounted (tagged with `page_tag = layer_id`)
//!   and dynamic `EntitySpawnDesc`s live in `World`.

use crate::{EntitySpawnDesc, FastGeoPage, World};
use anyhow::{Result, bail};
use engine_core::EntityId;
use glam::IVec3;
use std::{collections::HashMap, sync::Arc};

/// Stable numeric identifier for a runtime Data Layer (`0` is reserved for the base world).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct DataLayerId(pub u32);

impl DataLayerId {
    pub const BASE: Self = Self(0);

    /// Distinct non-zero FastGeo page tag for Data Layer overlays (`0x4000_0000 | id`).
    #[inline]
    const fn page_tag(self) -> u32 {
        0x4000_0000u32 | (self.0 & 0x3fff_ffff)
    }
}

/// Runtime lifecycle state of a Data Layer (matches UE 5.10 `EDataLayerRuntimeState`).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum DataLayerState {
    #[default]
    Unloaded = 0,
    Loaded = 1,
    Activated = 2,
}

/// Chunk-scoped content belonging to a single Data Layer.
#[derive(Clone, Debug, Default)]
pub struct DataLayerEntry {
    pub coord: IVec3,
    pub fast_geo: Option<Arc<FastGeoPage>>,
    pub entities: Vec<EntitySpawnDesc>,
}

/// Summary of entities and FastGeo pages toggled during a Data Layer state transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DataLayerTransitionStats {
    pub mounted_fast_geo_pages: u32,
    pub unmounted_fast_geo_pages: u32,
    pub spawned_entities: u32,
    pub despawned_entities: u32,
}

struct LayerRecord {
    name: String,
    state: DataLayerState,
    entries: Vec<DataLayerEntry>,
    live_entities: Vec<EntityId>,
    mounted_coords: Vec<IVec3>,
}

/// World-owned manager of runtime-switchable Data Layers.
#[derive(Default)]
pub struct DataLayerManager {
    layers: HashMap<DataLayerId, LayerRecord>,
}

impl DataLayerManager {
    pub fn define_layer(
        &mut self,
        id: DataLayerId,
        name: impl Into<String>,
        initial_state: DataLayerState,
    ) {
        self.layers.entry(id).or_insert_with(|| LayerRecord {
            name: name.into(),
            state: initial_state,
            entries: Vec::new(),
            live_entities: Vec::new(),
            mounted_coords: Vec::new(),
        });
    }

    pub fn add_content(&mut self, id: DataLayerId, mut entry: DataLayerEntry) -> bool {
        let Some(rec) = self.layers.get_mut(&id) else {
            return false;
        };
        // Pre-tag FastGeo pages once on registration so activating a DataLayer is an O(1) `Arc::clone`
        // instead of deep-cloning every instance row and collider on each runtime toggle!
        if let Some(fg) = entry.fast_geo.take() {
            let page_tag = id.page_tag();
            let mut tagged = Arc::unwrap_or_clone(fg);
            tagged.coord = entry.coord;
            tagged.page_tag = page_tag;
            for (idx, col) in tagged.colliders.iter_mut().enumerate() {
                col.surrogate_key =
                    crate::FastGeoCollider::deterministic_key(entry.coord, page_tag, idx as u32);
            }
            entry.fast_geo = Some(Arc::new(tagged));
        }
        rec.entries.push(entry);
        true
    }

    pub fn state(&self, id: DataLayerId) -> DataLayerState {
        self.layers
            .get(&id)
            .map_or(DataLayerState::Unloaded, |l| l.state)
    }

    pub fn name(&self, id: DataLayerId) -> Option<&str> {
        self.layers.get(&id).map(|l| l.name.as_str())
    }

    pub fn layer_ids(&self) -> Vec<DataLayerId> {
        let mut ids: Vec<_> = self.layers.keys().copied().collect();
        ids.sort_unstable();
        ids
    }
}

impl World {
    pub fn data_layers(&self) -> &DataLayerManager {
        &self.data_layers
    }

    /// Define a runtime Data Layer (starts in `Unloaded` unless transitioned via `set_data_layer_state`).
    pub fn define_data_layer(&mut self, id: DataLayerId, name: impl Into<String>) {
        self.data_layers
            .define_layer(id, name, DataLayerState::Unloaded);
    }

    /// Register chunk-scoped `FastGeoPage` and/or `EntitySpawnDesc` content into a Data Layer.
    pub fn add_data_layer_content(&mut self, id: DataLayerId, entry: DataLayerEntry) -> bool {
        self.data_layers.add_content(id, entry)
    }

    /// Query the current runtime state of a Data Layer.
    pub fn data_layer_state(&self, id: DataLayerId) -> DataLayerState {
        self.data_layers.state(id)
    }

    /// Transition a Data Layer between `Unloaded`, `Loaded`, and `Activated`.
    /// - Entering `Activated` mounts its `FastGeoPage` overlays (using `page_tag = layer_tag`)
    ///   and spawns its dynamic entities.
    /// - Leaving `Activated` cleanly unmounts its `FastGeoPage` overlays and despawns its live
    ///   entities without disturbing the base world or other active layers.
    pub fn set_data_layer_state(
        &mut self,
        id: DataLayerId,
        target: DataLayerState,
    ) -> Result<DataLayerTransitionStats> {
        if id == DataLayerId::BASE {
            bail!("DataLayerId::BASE (0) cannot be toggled via DataLayerManager");
        }
        let Some(rec) = self.data_layers.layers.get(&id) else {
            bail!("unknown DataLayerId({})", id.0);
        };
        let prev = rec.state;
        if prev == target {
            return Ok(DataLayerTransitionStats::default());
        }

        let page_tag = id.page_tag();
        let mut stats = DataLayerTransitionStats::default();

        if prev == DataLayerState::Activated && target != DataLayerState::Activated {
            let (coords, entities) = {
                let rec = self.data_layers.layers.get_mut(&id).unwrap();
                rec.state = target;
                (
                    std::mem::take(&mut rec.mounted_coords),
                    std::mem::take(&mut rec.live_entities),
                )
            };
            for coord in coords {
                if self.unmount_fast_geo_page(coord, page_tag) {
                    stats.unmounted_fast_geo_pages += 1;
                }
            }
            for entity in entities {
                if self.is_alive(entity) {
                    self.despawn(entity);
                    stats.despawned_entities += 1;
                }
            }
        } else if prev != DataLayerState::Activated && target == DataLayerState::Activated {
            let entries = self.data_layers.layers[&id].entries.clone();
            let mut mounted_coords = Vec::new();
            let mut live_entities = Vec::new();
            for entry in entries {
                if let Some(fg) = entry.fast_geo {
                    self.mount_fast_geo_page(fg);
                    mounted_coords.push(entry.coord);
                    stats.mounted_fast_geo_pages += 1;
                }
                for desc in entry.entities {
                    // The layer owns exactly these handles until its explicit deactivation.
                    let pin = Self::streamable_tags(desc.tags);
                    let eid = self.spawn(desc)?;
                    if pin {
                        self.insert_component(eid, crate::KeepResident);
                    }
                    live_entities.push(eid);
                    stats.spawned_entities += 1;
                }
            }
            let rec = self.data_layers.layers.get_mut(&id).unwrap();
            rec.state = target;
            rec.mounted_coords = mounted_coords;
            rec.live_entities = live_entities;
        } else {
            self.data_layers.layers.get_mut(&id).unwrap().state = target;
        }

        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FastGeoInstance, World};
    use engine_core::AssetId;
    use glam::DVec3;

    #[test]
    fn data_layers_toggle_fast_geo_and_entities_without_touching_base_world() -> Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let base_hero = w.spawn(EntitySpawnDesc {
            name: "Hero".into(),
            ..Default::default()
        })?;

        let festival = DataLayerId(10);
        w.define_data_layer(festival, "NightFestival");
        let mut fg = FastGeoPage::new(IVec3::ZERO, 0);
        fg.instances.push(FastGeoInstance {
            world_position: DVec3::new(5.0, 2.0, 5.0),
            mesh: AssetId(77),
            ..Default::default()
        });
        assert!(w.add_data_layer_content(
            festival,
            DataLayerEntry {
                coord: IVec3::ZERO,
                fast_geo: Some(Arc::new(fg)),
                entities: vec![EntitySpawnDesc {
                    name: "LanternKeeper".into(),
                    ..Default::default()
                }],
            }
        ));

        // Loaded keeps layer inert.
        let s_load = w.set_data_layer_state(festival, DataLayerState::Loaded)?;
        assert_eq!(s_load.mounted_fast_geo_pages, 0);
        assert_eq!(s_load.spawned_entities, 0);
        assert_eq!(w.fast_geo_page_count(), 0);

        // Activated mounts FastGeo overlay + spawns dynamic entities.
        let s_act = w.set_data_layer_state(festival, DataLayerState::Activated)?;
        assert_eq!(s_act.mounted_fast_geo_pages, 1);
        assert_eq!(s_act.spawned_entities, 1);
        assert_eq!(w.fast_geo_instance_count(), 1);
        assert!(w.is_alive(base_hero));

        // Unloading tears down only festival content; base hero remains untouched!
        let s_off = w.set_data_layer_state(festival, DataLayerState::Unloaded)?;
        assert_eq!(s_off.unmounted_fast_geo_pages, 1);
        assert_eq!(s_off.despawned_entities, 1);
        assert_eq!(w.fast_geo_instance_count(), 0);
        assert!(w.is_alive(base_hero));
        Ok(())
    }
}
