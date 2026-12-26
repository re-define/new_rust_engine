use crate::VisibilityComponent;
use crate::block_soa::{self, BLOCK_ENTITY_CAPACITY, EntityRowData};
use crate::light::LightComponent;
use crate::scene_graph::SceneGraph;
use crate::streaming::{ChunkBlueprint, ChunkResidency, StreamingConfig, StreamingStats};
use crate::streaming::{ChunkSource, StreamQueue, StreamSources, SystemActivity};
use anyhow::Result;
use engine_core::{AssetId, BlockId, EntityId, EntityTags, Transform, WorldMemoryArena};
use glam::{DVec3, IVec3, Quat, Vec3};
use std::collections::{HashMap, HashSet};

/// Arena blocks with this owner are replaced by streaming. Live actors use separate blocks.
const AUTHORED: u32 = 1;
const SHARED: u32 = 2;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Layer {
    Detail,
    Shared,
}
impl Layer {
    fn owner(self) -> u32 {
        if self == Self::Shared {
            SHARED
        } else {
            AUTHORED
        }
    }
    fn kind(self) -> crate::persistence::AuthoredLayerKind {
        match self {
            Self::Detail => crate::persistence::AuthoredLayerKind::Detail,
            Self::Shared => crate::persistence::AuthoredLayerKind::Shared,
        }
    }
}

/// Stable across swap-removal in an authored block, for the lifetime of this source.
struct PromotedActor {
    source: IVec3,
    slot: (Layer, usize),
}

pub const PERSISTENT_CHUNK_SLOT: u32 = u32::MAX;

mod hierarchy;
mod inspect;
mod partition;
mod registry;
mod spatial;
#[cfg(test)]
mod tests;

use partition::WorldPartition;
pub use registry::{EntityLocation, EntityRegistry};

/// Logical spatial chunk owning a list of pre-allocated 64 KiB `BlockId`s from `WorldMemoryArena`.
#[derive(Clone, Debug)]
pub struct SpatialChunk {
    pub coord: IVec3,
    pub slot_id: u32,
    pub residency: ChunkResidency,
    pub blocks: Vec<BlockId>,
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

pub(super) const RUNTIME_PERSISTED_SOURCE_LAYER: u8 = 4;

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
            registry: EntityRegistry::default(),
            hierarchy: Default::default(),
            activity: Default::default(),
            last_streaming_stats: StreamingStats::default(),
        };
        world.register_builtin_relationships();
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
    pub fn persistence_mut(&mut self) -> &mut crate::WorldPersistenceStore {
        &mut self.persistence
    }
    pub fn load_persistence(&mut self, store: crate::WorldPersistenceStore) {
        self.persistence = store;
        self.partition.bump_structural_epoch();
    }

    /// Return the stable authored chunk coordinate and slot key for a streamed entity.
    pub fn authored_slot_key(&self, id: EntityId) -> Option<(IVec3, crate::AuthoredSlotKey)> {
        let loc = self.registry.location(id)?;
        if !loc.is_authored() || loc.is_persistent() {
            return None;
        }
        let layer = crate::AuthoredLayerKind::from_u8(loc.source_layer())?;
        Some((
            loc.chunk_coord(),
            crate::AuthoredSlotKey {
                layer,
                index: loc.source_row(),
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
        self.persistence.record_mutation(
            coord,
            key,
            crate::PersistedEntityState {
                world_position: pos,
                rotation: row.transform.rot(),
                scale: row.transform.scl(),
                tags: Some(row.tags),
                custom_state,
            },
        );
        true
    }

    /// Retrieve persisted custom gameplay state bytes for an authored or persisted runtime entity.
    pub fn persisted_custom_state(&self, id: EntityId) -> Option<&[u8]> {
        if let Some((coord, key)) = self.authored_slot_key(id) {
            return Some(
                self.persistence
                    .mutated_state(coord, key)?
                    .custom_state
                    .as_slice(),
            );
        }
        let loc = self.registry.location(id)?;
        if loc.source_layer() == RUNTIME_PERSISTED_SOURCE_LAYER {
            return self
                .persistence
                .chunk_delta(loc.chunk_coord())?
                .runtime_entities
                .get(loc.source_row() as usize)
                .map(|r| r.custom_state.as_slice());
        }
        None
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
        let Some(loc) = self.registry.location(id) else {
            return false;
        };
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
        let loc = self.registry.locations.get(id.index as usize)?;
        (loc.is_alive() && loc.generation == id.generation && !loc.is_persistent() && loc.is_authored())
            .then_some(loc.chunk_coord())
    }

    /// Spawn an entity into its owning spatial chunk (or Persistent Layer if `PERSISTENT` / infinite light).
    pub fn spawn(&mut self, desc: EntitySpawnDesc) -> Result<EntityId> {
        let tags = desc.tags;
        let id = self.spawn_inner(desc, None)?;
        self.emit_structural(crate::StructuralEvent::Spawned {
            entity: id,
            activated: true,
            tags,
        });
        Ok(id)
    }

    fn spawn_inner(
        &mut self,
        mut desc: EntitySpawnDesc,
        authored: Option<(IVec3, Layer)>,
    ) -> Result<EntityId> {
        if let Some(ref light) = desc.light {
            desc.tags.insert(EntityTags::LIGHT);
            if light.kind.is_infinite() {
                desc.tags.insert(EntityTags::PERSISTENT);
            }
        }

        let id = self.registry.allocate();
        let result = self.allocate_row(id, desc, authored);
        if result.is_err() {
            self.registry.retire(id);
        }
        result
    }

    fn make_row(id: EntityId, desc: &EntitySpawnDesc, origin: DVec3) -> EntityRowData {
        let local_pos = (desc.world_position - origin).as_vec3();
        EntityRowData {
            id,
            tags: desc
                .tags
                .without(EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::CLUSTER_LOD),
            transform: Transform::from_trs(local_pos, desc.rotation, desc.scale),
            bounds: [0.0, 0.0, 0.0, desc.bounds_radius],
        }
    }

    fn allocate_row(
        &mut self,
        id: EntityId,
        mut desc: EntitySpawnDesc,
        authored: Option<(IVec3, Layer)>,
    ) -> Result<EntityId> {
        let is_persistent = desc.tags.contains(EntityTags::PERSISTENT)
            || !desc.tags.contains(EntityTags::SPATIALLY_LOADED);

        let chunk_coord = if is_persistent {
            IVec3::ZERO
        } else {
            authored.map_or_else(
                || self.chunk_coord_for_pos(desc.world_position),
                |(coord, _)| coord,
            )
        };
        let row = Self::make_row(id, &desc, self.chunk_origin(chunk_coord));
        let (bid, ridx) = if is_persistent {
            let location = Self::insert_into_chunk_blocks(
                &mut self.spatial.arena,
                &mut self.spatial.persistent,
                row,
                0,
            )?;
            self.spatial
                .persistent_positions
                .insert(id, desc.world_position);
            location
        } else {
            self.insert_spatial_row(
                chunk_coord,
                row,
                authored.map_or(0, |(_, layer)| layer.owner()),
            )?
        };

        let loc = &mut self.registry.locations[id.index as usize];
        loc.set_alive(true);
        let is_authored = authored.is_some() && !is_persistent;
        loc.set_authored(is_authored);
        // Authored streamed cells start simulation-inert until Physics/UAF/Mover/AI
        // independently activate their own domains over Activated entities.
        loc.set_activity(if is_authored {
            SystemActivity::NONE
        } else {
            SystemActivity::ALL
        });
        loc.set_persistent(is_persistent);
        loc.set_chunk_coord(chunk_coord);
        loc.block_id = bid;
        loc.row_index = ridx;
        loc.set_source(0, authored.map_or(0, |(_, layer)| layer.kind() as u8));

        self.components
            .spawn_columns(&mut self.registry, id, &mut desc);
        if is_foliage_entity(desc.tags) {
            self.activity.active_foliage_count =
                self.activity.active_foliage_count.saturating_add(1);
        }
        self.activity.entity_count += 1;
        Ok(id)
    }

    pub fn despawn(&mut self, id: EntityId) {
        if !self.is_alive(id) {
            return;
        }
        self.begin_structural_scope();
        let was_activated = self.is_entity_activated(id);
        let loc = self.registry.locations[id.index as usize];
        let tags =
            block_soa::tags(self.spatial.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        let moved = block_soa::swap_remove_row(
            self.spatial.arena.block_bytes_mut(loc.block_id),
            loc.row_index as usize,
        );
        if let Some(moved_id) = moved {
            self.registry.locations[moved_id.index as usize].row_index = loc.row_index;
        }
        self.release_empty_block(loc);
        self.retire_entity(id, tags, was_activated);
        self.end_structural_scope();
    }

    fn retire_entity(&mut self, id: EntityId, tags: EntityTags, was_activated: bool) {
        self.begin_structural_scope();
        if is_foliage_entity(tags) {
            self.activity.active_foliage_count =
                self.activity.active_foliage_count.saturating_sub(1);
        }
        let location = self.registry.locations[id.index as usize];
        if location.is_persistent() {
            self.spatial.persistent_positions.remove(&id);
        }
        if !location.is_authored()
            && !self.partition.promoted.is_empty()
            && let Some(actor) = self.component::<PromotedActor>(id)
        {
            let (source, slot) = (actor.source, actor.slot);
            if let Some(slots) = self.partition.promoted.get_mut(&source)
                && slots.get(&slot) == Some(&id)
            {
                slots.remove(&slot);
                if slots.is_empty() {
                    self.partition.promoted.remove(&source);
                }
            }
        }

        // Fire registered `OnRemove` hooks (including generic `Relationship` / `RelationshipTarget`
        // cleanup for `ChildOf`, `Children`, `BoneSocketAttachment`, `BoneSocketChildren`) BEFORE
        // erasing component storage so hooks can inspect linked entities and enqueue deferred edits.
        let mut remove_hooks = Vec::new();
        for &ty in self.components.entity_component_types(id, &self.registry) {
            if self.meta.has_on_remove(ty) {
                remove_hooks.push(ty);
            }
        }
        for ty in self.sparse.attached_types_for(id) {
            if self.meta.has_on_remove(ty) {
                remove_hooks.push(ty);
            }
        }
        if !remove_hooks.is_empty() {
            let tick = self.components.changes.advance();
            for ty in remove_hooks {
                self.run_component_hooks(id, ty, crate::HookKind::OnRemove, tick);
            }
        }

        self.components.clear_entity(id, &mut self.registry);
        let removed_sparse = self.sparse.clear_entity(id);
        if !removed_sparse.is_empty() {
            let tick = self.components.changes.advance();
            for ty in removed_sparse {
                self.components.changes.remove(ty, id, tick);
            }
        }
        if !self.spatial_grid.is_empty() {
            self.spatial_grid.remove(id);
        }
        self.registry.retire(id);
        self.activity.entity_count -= 1;
        self.spatial.migration_dirty.remove(&id);
        // Safety unlink for any direct `SceneGraph` link without `ChildOf`; relationship cleanup
        // for `ChildOf` / `BoneSocketAttachment` runs via the queued `OnRemove` hooks above.
        self.hierarchy.remove_entity(id);
        self.emit_structural(crate::StructuralEvent::Despawned {
            entity: id,
            was_activated,
            tags,
        });
        self.end_structural_scope();
    }

    pub fn world_position(&self, id: EntityId) -> Option<DVec3> {
        if !self.is_alive(id) {
            return None;
        }
        let loc = self.registry.locations[id.index as usize];
        if loc.is_persistent() {
            return self.spatial.persistent_positions.get(&id).copied();
        }
        let transform = block_soa::transforms(self.spatial.arena.block_bytes(loc.block_id))
            [loc.row_index as usize];
        Some(self.chunk_origin(loc.chunk_coord()) + transform.pos().as_dvec3())
    }

    pub fn get_row(&self, id: EntityId) -> Option<EntityRowData> {
        if !self.is_alive(id) {
            return None;
        }
        let loc = self.registry.locations[id.index as usize];
        Some(block_soa::read_row(
            self.spatial.arena.block_bytes(loc.block_id),
            loc.row_index as usize,
        ))
    }

    /// Toggle a single simulation domain (`Physics`, `Animation`, `Mover`, `Ai`) independently
    /// without clobbering other domains owned by sibling modules.
    pub fn set_entity_domain_active(
        &mut self,
        id: EntityId,
        domain: crate::SimulationDomain,
        active: bool,
    ) {
        if !self.is_alive(id) {
            return;
        }
        let mut activity = self.registry.locations[id.index as usize].activity();
        match domain {
            crate::SimulationDomain::Any => {
                activity = if active {
                    SystemActivity::ALL
                } else {
                    SystemActivity::NONE
                };
            }
            crate::SimulationDomain::Physics => activity.physics = active,
            crate::SimulationDomain::Animation => activity.animation = active,
            crate::SimulationDomain::Mover => activity.mover = active,
            crate::SimulationDomain::Ai => activity.ai = active,
        }
        self.set_entity_activity(id, activity);
    }

    /// Toggle `PHYSICS_ACTIVE` and `UAF_ACTIVE` flags on an entity according to active simulation range.
    pub fn set_entity_sim_active(&mut self, id: EntityId, active: bool) {
        self.set_entity_activity(
            id,
            if active {
                SystemActivity::ALL
            } else {
                SystemActivity::NONE
            },
        )
    }
    pub fn set_entity_activity(&mut self, id: EntityId, activity: SystemActivity) {
        if !self.is_alive(id) {
            return;
        }
        let loc = self.registry.locations[id.index as usize];
        let prev_activity = loc.activity();
        let prev =
            block_soa::tags(self.spatial.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        self.components
            .set_active(&mut self.registry.locations[id.index as usize], activity);
        let mut tags = prev;
        activity.apply(&mut tags);
        if tags != prev {
            // Mutate only simulation activation bits via `block_metadata_mut` so static
            // render page caches (`RenderWorld`) are NEVER invalidated by physics/UAF toggles!
            let cols = block_soa::tags_mut(self.spatial.arena.block_metadata_mut(loc.block_id));
            cols[loc.row_index as usize] = tags;
            self.emit_structural(crate::StructuralEvent::TagsChanged {
                entity: id,
                previous: prev,
                current: tags,
            });
        } else if prev_activity != activity {
            self.emit_structural(crate::StructuralEvent::ActivityChanged {
                entity: id,
                previous: prev_activity,
                current: activity,
            });
        }
    }

    pub fn set_world_transform(
        &mut self,
        id: EntityId,
        world_pos: DVec3,
        rot: Quat,
        scale: Option<Vec3>,
    ) {
        self.write_world_transform_inner(id, world_pos, rot, scale, true);
    }

    fn write_world_transform_inner(
        &mut self,
        id: EntityId,
        world_pos: DVec3,
        rot: Quat,
        scale: Option<Vec3>,
        mark_children_dirty: bool,
    ) {
        if !self.is_alive(id) {
            return;
        }
        let loc = self.registry.locations[id.index as usize];
        let tags =
            block_soa::tags(self.spatial.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        let origin = if loc.is_persistent() {
            self.spatial.persistent_positions.insert(id, world_pos);
            DVec3::ZERO
        } else {
            if tags.contains(EntityTags::MOVABLE) {
                self.spatial.migration_dirty.insert(id);
            }
            self.chunk_origin(loc.chunk_coord())
        };
        let local = (world_pos - origin).as_vec3();
        let xfs = block_soa::transforms_mut(self.spatial.arena.block_bytes_mut(loc.block_id));
        let scl = scale.unwrap_or_else(|| xfs[loc.row_index as usize].scl());
        xfs[loc.row_index as usize] = Transform::from_trs(local, rot, scl);
        if mark_children_dirty && self.hierarchy.has_children(id) {
            self.hierarchy.mark_dirty(id);
        }
        self.emit_structural(crate::StructuralEvent::TransformChanged { entity: id, tags });
    }

    /// Toggle an entity's render visibility via `VisibilityComponent` without relocating it.
    pub fn set_visible(&mut self, id: EntityId, visible: bool) -> bool {
        if !self.is_alive(id) {
            return false;
        }
        if let Some(vis) = self.component::<VisibilityComponent>(id)
            && vis.0 == visible
        {
            return true;
        }
        if let Some(vis) = self.component_mut::<VisibilityComponent>(id) {
            vis.0 = visible;
            true
        } else {
            self.insert_component(id, VisibilityComponent(visible))
        }
    }

    /// Return whether `id` is currently marked visible by `VisibilityComponent`.
    pub fn is_visible(&self, id: EntityId) -> bool {
        self.component::<VisibilityComponent>(id)
            .is_some_and(|v| v.0)
    }

    /// Simulation and spatial bits. Render flags in scene descriptions become
    /// VisibilityComponent, ShadowComponent and ClusterGeometryComponent at spawn.
    pub fn set_tags(&mut self, id: EntityId, tags: EntityTags) {
        let tags =
            tags.without(EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::CLUSTER_LOD);
        if !self.is_alive(id) {
            return;
        }
        let loc = self.registry.locations[id.index as usize];
        let cols = block_soa::tags_mut(self.spatial.arena.block_bytes_mut(loc.block_id));
        let prev = cols[loc.row_index as usize];
        if is_foliage_entity(prev) != is_foliage_entity(tags) {
            if is_foliage_entity(tags) {
                self.activity.active_foliage_count =
                    self.activity.active_foliage_count.saturating_add(1);
            } else {
                self.activity.active_foliage_count =
                    self.activity.active_foliage_count.saturating_sub(1);
            }
        }
        cols[loc.row_index as usize] = tags;
        if !loc.is_persistent()
            && !prev.contains(EntityTags::MOVABLE)
            && tags.contains(EntityTags::MOVABLE)
        {
            self.spatial.migration_dirty.insert(id);
        }
        if prev != tags {
            self.emit_structural(crate::StructuralEvent::TagsChanged {
                entity: id,
                previous: prev,
                current: tags,
            });
        }
    }
}
