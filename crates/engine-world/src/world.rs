use crate::VisibilityComponent;
use crate::block_soa::{self, BLOCK_ENTITY_CAPACITY, EntityRowData};
use crate::light::LightComponent;
use crate::scene_graph::SceneGraph;
use crate::streaming::{ChunkBlueprint, ChunkResidency, StreamingConfig, StreamingStats};
use crate::streaming::{ChunkSource, StreamQueue, StreamSources, SystemActivity};
use anyhow::Result;
use engine_core::{AssetId, BlockId, EntityId, EntityTags, Transform, WorldMemoryArena};
use glam::{DVec3, IVec3, Quat, Vec3};
use std::collections::HashMap;

/// Arena blocks with this owner are replaced by streaming. Live actors use separate blocks.
const AUTHORED: u32 = 1;
const SHARED: u32 = 2;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub(crate) enum Layer {
    Detail = crate::AuthoredLayerKind::Detail as u8,
    Shared = crate::AuthoredLayerKind::Shared as u8,
    // Persisted runtime rows occupy detail blocks but have their own slot namespace.
    Runtime = 4,
}
impl Layer {
    fn owner(self) -> u32 {
        if self == Self::Shared {
            SHARED
        } else {
            AUTHORED
        }
    }
    pub(crate) fn from_source(value: u8) -> Self {
        match crate::AuthoredLayerKind::from_u8(value) {
            Some(crate::AuthoredLayerKind::Detail) => Self::Detail,
            Some(crate::AuthoredLayerKind::Shared) => Self::Shared,
            None if value == Self::Runtime as u8 => Self::Runtime,
            None => unreachable!("invalid streaming source layer {value}"),
        }
    }
}

/// Stable across swap-removal in an authored block, for the lifetime of this source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) struct PromotedActor {
    pub(crate) source: IVec3,
    pub(crate) slot: (Layer, usize),
}

pub const PERSISTENT_CHUNK_SLOT: u32 = u32::MAX;

mod dynamic;
mod entity_ops;
pub use dynamic::KeepResident;
mod hierarchy;
mod identity;
pub(crate) use identity::DirectKey;
pub use identity::{EntityRef, EntityResolution, PersistenceEditor, PersistentEntityId};
mod inspect;
mod partition;
pub(crate) mod registry;
mod spatial;
#[cfg(test)]
mod tests;

use entity_ops::SpawnOwner;
use partition::WorldPartition;
pub use registry::{EntityLocation, EntityRegistry};

/// Logical spatial chunk owning a list of pre-allocated 64 KiB `BlockId`s from `WorldMemoryArena`.
#[derive(Clone, Debug)]
pub struct SpatialChunk {
    pub coord: IVec3,
    pub slot_id: u32,
    pub residency: ChunkResidency,
    pub blocks: Vec<BlockId>,
    has_moved_rows: bool,
    runtime_hold: crate::streaming::Retention,
    /// Staged zero-entity `FastGeoPage` retained across `Loaded <-> Activated` toggles
    /// so activation mounts in O(1) without disk I/O or entity allocation.
    pub staged_fast_geo: Option<std::sync::Arc<crate::FastGeoPage>>,
}

impl SpatialChunk {
    pub fn new(coord: IVec3, slot_id: u32, residency: ChunkResidency) -> Self {
        Self {
            coord,
            slot_id,
            residency,
            blocks: Vec::new(),
            has_moved_rows: false,
            runtime_hold: Default::default(),
            staged_fast_geo: None,
        }
    }
}

/// Complete entity spawn descriptor (attributes + tags + asset location handles + optional light).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EntitySpawnDesc {
    pub name: String,
    pub world_position: DVec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub bounds_radius: f32,
    pub tags: EntityTags,
    pub mesh: AssetId,
    pub material: AssetId,
    pub skeleton: AssetId,
    pub physics_proxy: AssetId,
    /// Optional GPU-native zero-flattening `NaniteAssemblyAsset` handle (overrides single-mesh draw).
    pub assembly: AssetId,
    pub tint: [f32; 4],
    pub light: Option<LightComponent>,
}

impl Default for EntitySpawnDesc {
    fn default() -> Self {
        Self {
            name: String::new(),
            world_position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            bounds_radius: 1.0,
            tags: EntityTags::VISIBLE | EntityTags::SPATIALLY_LOADED,
            mesh: AssetId::INVALID,
            material: AssetId::INVALID,
            skeleton: AssetId::INVALID,
            physics_proxy: AssetId::INVALID,
            assembly: AssetId::INVALID,
            tint: [1.0, 1.0, 1.0, 1.0],
            light: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MigrationRequest {
    pub entity: EntityId,
    pub from_chunk: IVec3,
    pub to_chunk: IVec3,
    pub new_local_pos: Vec3,
}

/// Tracked `World` resource storing additional world-partition simulation/streaming origins.
/// Mutating through `world.resource_mut::<SimulationOrigins>()` or `world.set_simulation_origins()`
/// automatically stamps its resource change tick and invalidates `WorldPartition`'s pose hash.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SimulationOrigins(pub Vec<DVec3>);

/// Tracked `World` resource storing weighted streaming anchor volumes (split-screen, portals, cinematics).
/// Mutating through `world.resource_mut::<StreamingSources>()` or `world.set_streaming_sources()`
/// automatically stamps its resource change tick and invalidates `WorldPartition`'s pose hash.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamingSources(pub Vec<crate::StreamingSource>);

/// Generic skeletal bone-socket attachment (UE5 `AttachToComponent(SocketName)` /
/// `FNaniteAssembly` bone inheritance): locks a child entity's world transform each frame to
/// `parent_world * parent_bone_matrix[bone_index] * local_transform`!
#[derive(Clone, Copy, Debug)]
pub struct BoneSocketAttachment {
    pub parent: EntityId,
    pub bone_index: u16,
    pub local_transform: glam::Mat4,
}

/// Spatial fields needed by CPU consumers, resolved from one generation-checked
/// location. Persistent positions keep their original double precision.
#[derive(Clone, Copy)]
pub struct SpatialSample {
    pub position: DVec3,
    pub rotation: Quat,
    pub radius: f32,
    pub tags: EntityTags,
    pub activity: SystemActivity,
}

/// Chunk-partitioned open World backed by a pre-allocated 64 KiB `WorldMemoryArena`.
pub struct World {
    pub(crate) components: crate::ecs::Components,
    pub(crate) resources: crate::ecs::Resources,
    pub(crate) sparse: crate::ecs::SparseStorage,
    pub(crate) meta: crate::ecs::ComponentRegistry,
    pub(crate) events: crate::ecs::StructuralEventBus,
    pub(crate) messages: crate::ecs::MessageBus,
    pub(crate) observers: crate::ecs::ObserverRegistry,
    pub(crate) fast_geo: crate::fast_geo::FastGeoRegistry,
    pub(crate) spatial_grid: crate::spatial_hash::SpatialHashGrid,
    pub(crate) persistence: crate::persistence::WorldPersistenceStore,
    pub(crate) data_layers: crate::data_layers::DataLayerManager,
    pub(crate) config: StreamingConfig,
    spatial: spatial::SpatialStore,
    partition: WorldPartition,
    identities: identity::Identities,
    dynamic_components: dynamic::ComponentCodecs,
    pub(crate) registry: EntityRegistry,
    pub(crate) hierarchy: SceneGraph,
    activity: Activity,
    pub last_streaming_stats: StreamingStats,
}

#[derive(Default)]
struct Activity {
    entity_count: u32,
    active_foliage_count: u32,
}

#[inline]
fn is_foliage_entity(tags: EntityTags) -> bool {
    tags.intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE)
}

impl World {
    pub fn new(config: StreamingConfig, arena_mib: u32) -> Result<Self> {
        config.validate()?;
        let mut partition = WorldPartition::default();
        partition.configure_cell_grid(config.chunk_size_m, config.chunk_height_m);
        let mut world = Self {
            config,
            components: Default::default(),
            resources: Default::default(),
            sparse: Default::default(),
            meta: Default::default(),
            events: Default::default(),
            messages: Default::default(),
            observers: Default::default(),
            fast_geo: Default::default(),
            spatial_grid: Default::default(),
            persistence: Default::default(),
            data_layers: Default::default(),
            spatial: spatial::SpatialStore::new(arena_mib)?,
            partition,
            identities: Default::default(),
            dynamic_components: Default::default(),
            registry: EntityRegistry::default(),
            hierarchy: Default::default(),
            activity: Default::default(),
            last_streaming_stats: StreamingStats::default(),
        };
        world.register_builtin_relationships();
        world
            .register_component::<KeepResident>()
            .storage(crate::StoragePolicy::Sparse);
        world
            .register_component::<engine_core::GameplayTagContainer>()
            .storage(crate::StoragePolicy::Sparse);
        world.insert_resource(engine_core::GameplayTagRegistry::new());
        world.insert_resource(config);
        world.insert_resource(SimulationOrigins::default());
        world.insert_resource(StreamingSources::default());
        Ok(world)
    }

    #[inline]
    pub fn location(&self, id: EntityId) -> Option<&EntityLocation> {
        self.registry.location(id)
    }

    /// Attach a dot-separated hierarchical gameplay tag (e.g. `"Status.Combat.Stunned"`) to
    /// `entity` via zero-migration `StoragePolicy::Sparse` storage.
    pub fn add_gameplay_tag(
        &mut self,
        entity: EntityId,
        tag_name: &str,
    ) -> engine_core::GameplayTag {
        let tag = self
            .resource_mut::<engine_core::GameplayTagRegistry>()
            .expect("World always owns GameplayTagRegistry")
            .register(tag_name);
        if !tag.is_valid() || !self.is_alive(entity) {
            return tag;
        }
        if let Some(container) = self.sparse_mut::<engine_core::GameplayTagContainer>(entity) {
            container.add(tag);
        } else {
            let mut container = engine_core::GameplayTagContainer::new();
            container.add(tag);
            self.insert_sparse(entity, container);
        }
        tag
    }

    /// Detach a gameplay tag by name from `entity`.
    pub fn remove_gameplay_tag(&mut self, entity: EntityId, tag_name: &str) -> bool {
        let Some(tag) = self
            .resource::<engine_core::GameplayTagRegistry>()
            .and_then(|reg| reg.get(tag_name))
        else {
            return false;
        };
        self.sparse_mut::<engine_core::GameplayTagContainer>(entity)
            .is_some_and(|c| c.remove(tag))
    }

    /// True if `entity` carries any tag matching `query` or a descendant of `query`.
    pub fn has_gameplay_tag(&self, entity: EntityId, query: &str) -> bool {
        let Some(reg) = self.resource::<engine_core::GameplayTagRegistry>() else {
            return false;
        };
        let Some(tag) = reg.get(query) else {
            return false;
        };
        self.sparse::<engine_core::GameplayTagContainer>(entity)
            .is_some_and(|c| c.has_matching(tag, reg))
    }
    pub fn config(&self) -> StreamingConfig {
        self.config
    }
    pub fn chunk_count(&self) -> usize {
        self.spatial.chunks.len()
    }
    pub fn arena(&self) -> &WorldMemoryArena {
        &self.spatial.arena
    }
    pub fn chunk(&self, coord: IVec3) -> Option<&SpatialChunk> {
        self.spatial.chunks.get(&coord)
    }

    /// Mount an immutable zero-entity `FastGeoPage` (static visuals + static colliders)
    /// and broadcast `FastGeoDelta` to all independent `MessageCursor<FastGeoDelta>` consumers.
    pub fn mount_fast_geo_page(&mut self, page: std::sync::Arc<crate::FastGeoPage>) {
        for delta in self.fast_geo.mount(page).into_iter().flatten() {
            self.messages.send(delta);
        }
    }
    /// Unmount a `FastGeoPage` by `(coord, page_tag)` and broadcast `FastGeoDelta::Unmounted`.
    pub fn unmount_fast_geo_page(&mut self, coord: IVec3, page_tag: u32) -> bool {
        if let Some(delta) = self
            .fast_geo
            .unmount(crate::FastGeoPageKey { coord, page_tag })
        {
            self.messages.send(delta);
            true
        } else {
            false
        }
    }
    pub fn fast_geo_pages(&self) -> impl Iterator<Item = &std::sync::Arc<crate::FastGeoPage>> {
        self.fast_geo.pages()
    }
    pub fn fast_geo_page(
        &self,
        coord: IVec3,
        page_tag: u32,
    ) -> Option<&std::sync::Arc<crate::FastGeoPage>> {
        self.fast_geo.get(crate::FastGeoPageKey { coord, page_tag })
    }
    pub fn fast_geo_page_count(&self) -> usize {
        self.fast_geo.page_count()
    }
    pub fn fast_geo_instance_count(&self) -> usize {
        self.fast_geo.instance_count()
    }
    pub fn fast_geo_collider_count(&self) -> usize {
        self.fast_geo.collider_count()
    }
    pub fn fast_geo_cluster_count(&self) -> usize {
        self.fast_geo.cluster_count()
    }
    pub fn fast_geo_compressed_cluster_count(&self) -> usize {
        self.fast_geo.compressed_cluster_count()
    }
    pub fn fast_geo_version(&self) -> u64 {
        self.fast_geo.version()
    }

    pub fn spatial_grid(&self) -> &crate::SpatialHashGrid {
        &self.spatial_grid
    }
    pub fn spatial_grid_mut(&mut self) -> &mut crate::SpatialHashGrid {
        &mut self.spatial_grid
    }
    pub fn persistence(&self) -> &crate::WorldPersistenceStore {
        &self.persistence
    }
    /// Install saved deltas before loading the scene. Reject overlapping live
    /// actors instead of materializing duplicate handles alongside the save.
    pub fn load_persistence(&mut self, store: crate::WorldPersistenceStore) -> Result<()> {
        store.dormant.validate_sources(&store)?;
        self.identities.validate(&store)?;
        // An unrelated save can reuse the same revision and row number.
        // Only a shared, unchanged delta is interchangeable while owners live.
        for c in self.persistence.runtime_sources() {
            let unchanged = self
                .persistence
                .chunk_delta(c)
                .zip(store.chunk_delta(c))
                .is_some_and(|(old, new)| std::ptr::eq(old, new));
            if !unchanged {
                self.ensure_runtime_slots_free(c)?;
            }
        }
        for (coord, destroyed) in store.destroyed_sources() {
            self.ensure_slots_free(coord, |layer, index| {
                crate::AuthoredLayerKind::from_u8(layer as u8).is_some_and(|layer| {
                    destroyed.contains(&crate::AuthoredSlotKey {
                        layer,
                        index: index as u32,
                    })
                })
            })?;
        }
        for c in self.persistence.changed_sources(&store) {
            anyhow::ensure!(
                self.chunk_residency(c) == ChunkResidency::Unloaded
                    && !self.partition.promoted.contains_key(&c),
                "cannot change generation of a resident source {c:?}"
            );
        }
        if store.dormant_count() != 0 {
            for (&coord, chunk) in &self.spatial.chunks {
                anyhow::ensure!(
                    chunk.residency == ChunkResidency::Unloaded
                        || store.dormant.slots(coord).is_none(),
                    "saved source {coord:?} already has a resident layer"
                );
                for &bid in &chunk.blocks {
                    let arena = &self.spatial.arena;
                    if arena.header(bid).archetype_id == 0 {
                        anyhow::ensure!(
                            !block_soa::tags(arena.block_bytes(bid))
                                .iter()
                                .copied()
                                .any(Self::streamable_tags),
                            "load a dynamic save before spawning spatial actors in {coord:?}"
                        );
                    }
                }
            }
        }
        // Two saves may suppress the same number of different source rows.
        // Discard unpublished columns even if neither source has a ChunkDelta.
        self.reset_saved_build(&store);
        self.persistence = store;
        self.partition.bump_structural_epoch();
        Ok(())
    }

    /// Return the stable authored chunk coordinate and slot key for a streamed entity.
    pub fn authored_slot_key(&self, id: EntityId) -> Option<(IVec3, crate::AuthoredSlotKey)> {
        let loc = self.registry.location(id)?;
        let origin = self.entity_source(id, loc)?;
        let layer = crate::AuthoredLayerKind::from_u8(origin.slot.0 as u8)?;
        Some((
            origin.source,
            crate::AuthoredSlotKey {
                layer,
                index: origin.slot.1 as u32,
            },
        ))
    }

    /// Permanently mark an authored entity slot destroyed in `WorldPersistenceStore` and despawn it.
    pub fn record_authored_destroyed(&mut self, id: EntityId) -> bool {
        let Some((coord, key)) = self.authored_slot_key(id) else {
            return false;
        };
        self.persistence.mark_destroyed(coord, key);
        self.despawn(id);
        true
    }

    /// Snapshot an authored entity's current transform, tags, and custom gameplay state into `WorldPersistenceStore`.
    pub fn record_authored_state(&mut self, id: EntityId, custom_state: Vec<u8>) -> bool {
        let Some((coord, key)) = self.authored_slot_key(id) else {
            return false;
        };
        let Some(pos) = self.world_position(id) else {
            return false;
        };
        let Some(row) = self.get_row(id) else {
            return false;
        };
        let tags = self.saved_tags(id, row.tags);
        self.persistence.record_mutation(
            coord,
            key,
            crate::PersistedEntityState {
                world_position: pos,
                rotation: row.transform.rot(),
                scale: row.transform.scl(),
                tags: Some(tags),
                custom_state,
            },
        );
        true
    }

    fn saved_tags(&self, id: EntityId, tags: EntityTags) -> EntityTags {
        // make_row strips presentation flags. Persist their live component values
        // so a later spawn decodes the same visibility, shadow and geometry policy.
        let mut tags = tags.without(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
        if self.is_visible(id) {
            tags.insert(EntityTags::VISIBLE);
        }
        if self
            .component::<crate::ShadowComponent>(id)
            .is_some_and(|s| s.cast)
        {
            tags.insert(EntityTags::CAST_SHADOW);
        }
        if let Some(geometry) = self.component::<crate::ClusterGeometryComponent>(id) {
            tags.remove(EntityTags::TRADITIONAL_MESH);
            match geometry.mode {
                crate::GeometryMode::Auto => {}
                crate::GeometryMode::Traditional => tags.insert(EntityTags::TRADITIONAL_MESH),
                crate::GeometryMode::ClusterLod => tags.insert(EntityTags::CLUSTER_LOD),
            }
        }
        tags
    }

    // Promotion detaches live pages from the streaming cell. Save data still
    // belongs to the immutable source slot, even after later migrations.
    fn entity_source(&self, id: EntityId, loc: &EntityLocation) -> Option<PromotedActor> {
        if loc.is_authored() {
            Some(PromotedActor {
                source: loc.chunk_coord(),
                slot: (
                    Layer::from_source(loc.source_layer()),
                    loc.source_row() as usize,
                ),
            })
        } else {
            let actor = self.component::<PromotedActor>(id)?;
            // Replacing the source blueprint invalidates its prior slot identities.
            let slots = self.partition.promoted.get(&actor.source)?;
            (slots.get(&actor.slot) == Some(&id)).then_some(*actor)
        }
    }

    /// Retrieve persisted custom gameplay state bytes for an authored or persisted runtime entity.
    pub fn persisted_custom_state(&self, id: EntityId) -> Option<&[u8]> {
        let origin = self.entity_source(id, self.location(id)?)?;
        let delta = self.persistence.chunk_delta(origin.source)?;
        Some(
            if let Some(layer) = crate::AuthoredLayerKind::from_u8(origin.slot.0 as u8) {
                &delta
                    .mutated_slots
                    .get(&crate::AuthoredSlotKey {
                        layer,
                        index: origin.slot.1 as u32,
                    })?
                    .custom_state
            } else {
                &delta.runtime_entities.get(origin.slot.1)?.custom_state
            },
        )
    }

    pub fn name(&self, id: EntityId) -> Option<&str> {
        self.component::<crate::NameComponent>(id)
            .map(|n| n.0.as_str())
    }

    pub fn has_foliage_entities(&self) -> bool {
        self.activity.active_foliage_count > 0
    }

    pub fn has_fast_geo_wind(&self) -> bool {
        self.fast_geo.has_wind()
    }

    /// True when an entity is live in the world (persistent, runtime/promoted, or inside an `Activated` cell).
    /// Entities in staged `Loaded` cells return `false` and remain hidden from rendering and simulation.
    #[inline]
    pub fn is_entity_activated(&self, id: EntityId) -> bool {
        self.registry
            .location(id)
            .is_some_and(|loc| self.location_activated(loc))
    }

    #[inline]
    fn location_activated(&self, loc: &EntityLocation) -> bool {
        if loc.is_persistent() || !loc.is_authored() {
            return true;
        }
        self.spatial
            .chunks
            .get(&loc.chunk_coord())
            .is_some_and(|c| c.residency == ChunkResidency::Activated)
    }

    #[inline]
    pub fn chunk_residency(&self, coord: IVec3) -> ChunkResidency {
        self.spatial
            .chunks
            .get(&coord)
            .map_or(ChunkResidency::Unloaded, |c| c.residency)
    }

    pub fn activated_chunks(&self) -> impl Iterator<Item = IVec3> + '_ {
        self.spatial.chunks.iter().filter_map(|(&coord, chunk)| {
            (chunk.residency == ChunkResidency::Activated).then_some(coord)
        })
    }

    #[inline]
    pub fn residency_epoch(&self) -> u64 {
        self.events.residency_epoch
    }

    #[inline]
    pub fn chunk_coord_for_pos(&self, world_pos: DVec3) -> IVec3 {
        self.config.chunk_coord(world_pos)
    }

    #[inline]
    pub fn chunk_origin(&self, coord: IVec3) -> DVec3 {
        self.config.chunk_origin(coord)
    }

    #[inline]
    pub fn is_alive(&self, id: EntityId) -> bool {
        self.registry.location(id).is_some()
    }

    /// Cell that owns this streamed entity. Direct spawns and promoted
    /// runtime entities have no dependency on an authored layer.
    pub fn authored_cell(&self, id: EntityId) -> Option<IVec3> {
        let loc = self.registry.location(id)?;
        loc.is_authored().then_some(loc.chunk_coord())
    }
}
