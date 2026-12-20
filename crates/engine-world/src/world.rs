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
    Proxy,
    Detail,
    Shared,
}
impl Layer {
    fn overlay(state: ChunkResidency) -> Self {
        if state >= ChunkResidency::LoadedDormant {
            Self::Detail
        } else {
            Self::Proxy
        }
    }
    fn owner(self) -> u32 {
        if self == Self::Shared {
            SHARED
        } else {
            AUTHORED
        }
    }
    fn kind(self) -> crate::persistence::AuthoredLayerKind {
        match self {
            Self::Proxy => crate::persistence::AuthoredLayerKind::Proxy,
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

mod partition;
mod registry;
mod spatial;
use partition::WorldPartition;
pub use registry::{EntityLocation, EntityRegistry};

/// Logical spatial chunk owning a list of pre-allocated 64 KiB `BlockId`s from `WorldMemoryArena`.
#[derive(Clone, Debug)]
pub struct SpatialChunk {
    pub coord: IVec3,
    pub slot_id: u32,
    pub residency: ChunkResidency,
    pub activity: SystemActivity,
    pub blocks: Vec<BlockId>,
}

impl SpatialChunk {
    pub fn new(coord: IVec3, slot_id: u32, residency: ChunkResidency) -> Self {
        Self {
            coord,
            slot_id,
            residency,
            activity: if residency == ChunkResidency::ActiveSim {
                SystemActivity::ALL
            } else {
                SystemActivity::NONE
            },
            blocks: Vec::new(),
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
    pub(crate) fast_geo: crate::fast_geo::FastGeoRegistry,
    pub(crate) spatial_grid: crate::spatial_hash::SpatialHashGrid,
    pub(crate) persistence: crate::persistence::WorldPersistenceStore,
    pub(crate) data_layers: crate::data_layers::DataLayerManager,
    pub(crate) config: StreamingConfig,
    spatial: spatial::SpatialStore,
    partition: WorldPartition,
    pub(crate) registry: EntityRegistry,
    hierarchy: SceneGraph,
    activity: Activity,
    pub last_streaming_stats: StreamingStats,
}

#[derive(Default)]
struct Activity {
    entity_count: u32,
    active_foliage_count: u32,
    entered_active_physics: Vec<EntityId>,
    exited_active_physics: Vec<EntityId>,
    physics_poses: Vec<EntityId>,
}

#[inline]
fn is_foliage_entity(tags: EntityTags) -> bool {
    tags.intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE)
}

impl World {
    pub fn new(config: StreamingConfig, arena_mib: u32) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            config,
            components: Default::default(),
            resources: Default::default(),
            sparse: Default::default(),
            fast_geo: Default::default(),
            spatial_grid: Default::default(),
            persistence: Default::default(),
            data_layers: Default::default(),
            spatial: spatial::SpatialStore::new(arena_mib)?,
            partition: WorldPartition::default(),
            registry: EntityRegistry::default(),
            hierarchy: Default::default(),
            activity: Default::default(),
            last_streaming_stats: StreamingStats::default(),
        })
    }

    #[inline]
    pub fn location(&self, id: EntityId) -> Option<&EntityLocation> {
        self.registry.location(id)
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

    /// Mount an immutable zero-entity `FastGeoPage` (static visuals + static colliders).
    pub fn mount_fast_geo_page(&mut self, page: std::sync::Arc<crate::FastGeoPage>) {
        self.fast_geo.mount(page);
    }
    /// Unmount a `FastGeoPage` by `(coord, page_tag)`.
    pub fn unmount_fast_geo_page(&mut self, coord: IVec3, page_tag: u32) -> bool {
        self.fast_geo
            .unmount(crate::FastGeoPageKey { coord, page_tag })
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
    pub fn fast_geo_version(&self) -> u64 {
        self.fast_geo.version()
    }
    /// Drain mounted/unmounted `FastGeoPage` deltas for physics & render synchronization.
    pub fn drain_fast_geo_deltas(&mut self) -> Vec<crate::FastGeoDelta> {
        self.fast_geo.drain_deltas()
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
    }

    /// Return the stable authored chunk coordinate and slot key for a streamed entity.
    pub fn authored_slot_key(&self, id: EntityId) -> Option<(IVec3, crate::AuthoredSlotKey)> {
        let loc = self.registry.location(id)?;
        if !loc.authored || loc.persistent {
            return None;
        }
        let layer = crate::AuthoredLayerKind::from_u8(loc.source_layer)?;
        Some((
            loc.chunk_coord,
            crate::AuthoredSlotKey {
                layer,
                index: loc.source_row,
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

    /// Retrieve persisted custom gameplay state bytes for an authored entity if recorded.
    pub fn persisted_custom_state(&self, id: EntityId) -> Option<&[u8]> {
        let (coord, key) = self.authored_slot_key(id)?;
        Some(
            self.persistence
                .mutated_state(coord, key)?
                .custom_state
                .as_slice(),
        )
    }

    pub fn hierarchy_depth(&self, id: EntityId) -> u16 {
        self.hierarchy.depth(id)
    }

    /// Set a child's `LocalTransform` relative to its `SceneGraph` parent and mark it dirty.
    pub fn set_local_transform(&mut self, child: EntityId, local: crate::LocalTransform) -> bool {
        if !self.is_alive(child) {
            return false;
        }
        self.insert_component(child, local);
        self.hierarchy.mark_dirty(child);
        true
    }

    /// Atomically attach `child` to `parent` with a `LocalTransform` for top-down propagation.
    pub fn attach_with_local_transform(
        &mut self,
        child: EntityId,
        parent: EntityId,
        local: crate::LocalTransform,
    ) -> bool {
        if !self.attach(child, parent) {
            return false;
        }
        self.insert_component(child, local);
        self.hierarchy.mark_dirty(child);
        true
    }

    /// Propagate dirty parent-child `LocalTransform` hierarchies in strict ascending topological
    /// depth order (`1..=max_depth`) in a single pass. Returns the number of updated children.
    /// Entities with an active `BoneSocketAttachment` are skipped (driven by skeleton sockets).
    pub fn propagate_hierarchy_transforms(&mut self) -> u32 {
        if !self.hierarchy.has_dirty() {
            return 0;
        }
        let pairs = self.hierarchy.drain_dirty_topological();
        let mut updated = 0u32;
        for (child, parent) in pairs {
            if !self.is_alive(child) || !self.is_alive(parent) {
                continue;
            }
            if self.component::<BoneSocketAttachment>(child).is_some() {
                continue;
            }
            let Some(&local) = self.component::<crate::LocalTransform>(child) else {
                continue;
            };
            let Some(parent_pos) = self.world_position(parent) else {
                continue;
            };
            let Some(parent_row) = self.get_row(parent) else {
                continue;
            };
            let parent_rot = parent_row.transform.rot();
            let parent_scl = parent_row.transform.scl();
            let world_pos = parent_pos + (parent_rot * (parent_scl * local.position)).as_dvec3();
            let world_rot = (parent_rot * local.rotation).normalize();
            let world_scl = parent_scl * local.scale;
            self.write_world_transform_inner(child, world_pos, world_rot, Some(world_scl), false);
            updated += 1;
        }
        updated
    }
    pub fn name(&self, id: EntityId) -> Option<&str> {
        self.component::<crate::NameComponent>(id)
            .map(|n| n.0.as_str())
    }
    pub fn children(&self, id: EntityId) -> impl Iterator<Item = EntityId> + '_ {
        self.hierarchy.children(id)
    }
    pub fn parent(&self, id: EntityId) -> Option<EntityId> {
        self.hierarchy.parent(id)
    }
    pub fn attach(&mut self, child: EntityId, parent: EntityId) -> bool {
        if !self.is_alive(child) || !self.is_alive(parent) {
            return false;
        }
        self.hierarchy.attach(child, parent);
        let attached = self.parent(child) == Some(parent);
        if attached
            && self
                .component::<BoneSocketAttachment>(child)
                .is_some_and(|a| a.parent != parent)
        {
            self.set_bone_attachment(child, None);
        }
        attached
    }
    pub fn detach(&mut self, child: EntityId) {
        self.hierarchy.detach(child);
        self.remove_component::<BoneSocketAttachment>(child);
    }
    /// Attach a socket atomically with its hierarchy link. Clearing a socket
    /// keeps an ordinary parent link, detach removes both.
    pub fn set_bone_attachment(
        &mut self,
        child: EntityId,
        attachment: Option<BoneSocketAttachment>,
    ) -> bool {
        if let Some(a) = attachment {
            self.attach(child, a.parent) && self.insert_component(child, a)
        } else {
            self.remove_component::<BoneSocketAttachment>(child);
            self.is_alive(child)
        }
    }
    pub fn has_foliage_entities(&self) -> bool {
        self.activity.active_foliage_count > 0
    }

    /// Non-consuming view for agent and bone scheduling before body reconciliation.
    pub fn simulation_changes(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.activity
            .entered_active_physics
            .iter()
            .chain(&self.activity.exited_active_physics)
            .copied()
    }

    /// Authored poses changed since the last collision sync. Keep the latest
    /// transform per entity and retain the buffer across fixed-step batches.
    pub fn drain_physics_poses(&mut self, out: &mut Vec<EntityId>) {
        out.clear();
        std::mem::swap(out, &mut self.activity.physics_poses);
        out.sort_unstable_by_key(|id| id.to_u64());
        out.dedup();
    }

    /// Drain streaming physics lifecycle events (`entered_active_sim`, `exited_active_sim`) emitted
    /// by `update_streaming` / `unload_chunk` so `EngineRuntime` automatically synchronizes `PhysicsThread`!
    pub fn take_streaming_physics_events(&mut self) -> (Vec<EntityId>, Vec<EntityId>) {
        (
            std::mem::take(&mut self.activity.entered_active_physics),
            std::mem::take(&mut self.activity.exited_active_physics),
        )
    }

    #[inline]
    pub fn chunk_coord_for_pos(&self, world_pos: DVec3) -> IVec3 {
        crate::streaming::chunk_coord(world_pos, self.config.chunk_size_m)
    }

    #[inline]
    pub fn chunk_origin(&self, coord: IVec3) -> DVec3 {
        let s = f64::from(self.config.chunk_size_m);
        DVec3::new(coord.x as f64 * s, 0.0, coord.z as f64 * s)
    }

    #[inline]
    pub fn is_alive(&self, id: EntityId) -> bool {
        self.registry.location(id).is_some()
    }

    /// Cell that owns this streamed entity. Direct spawns and promoted
    /// runtime entities have no dependency on an authored layer.
    pub fn authored_cell(&self, id: EntityId) -> Option<IVec3> {
        let loc = self.registry.locations.get(id.index as usize)?;
        (loc.alive && loc.generation == id.generation && !loc.persistent && loc.authored)
            .then_some(loc.chunk_coord)
    }

    /// Spawn an entity into its owning spatial chunk (or Persistent Layer if `PERSISTENT`/`LIGHT_INFINITE`).
    pub fn spawn(&mut self, desc: EntitySpawnDesc) -> Result<EntityId> {
        let active = desc.tags.contains(EntityTags::PHYSICS_ACTIVE);
        let id = self.spawn_inner(desc, None)?;
        if active {
            self.activity.entered_active_physics.push(id);
        }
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
                desc.tags
                    .insert(EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT);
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
        loc.alive = true;
        loc.authored = authored.is_some() && !is_persistent;
        loc.activity = if loc.authored {
            self.spatial.chunks[&chunk_coord].activity
        } else {
            SystemActivity::ALL
        };
        loc.persistent = is_persistent;
        loc.chunk_coord = chunk_coord;
        loc.block_id = bid;
        loc.row_index = ridx;
        loc.source_row = 0;
        loc.source_layer = authored.map_or(0, |(_, layer)| layer.kind() as u8);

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
        self.retire_entity(id, tags);
    }

    fn retire_entity(&mut self, id: EntityId, tags: EntityTags) {
        if is_foliage_entity(tags) {
            self.activity.active_foliage_count =
                self.activity.active_foliage_count.saturating_sub(1);
        }
        let location = &self.registry.locations[id.index as usize];
        if location.persistent {
            self.spatial.persistent_positions.remove(&id);
        }
        if !location.authored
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
        self.components.clear_entity(id, &mut self.registry);
        self.sparse.clear_entity(id);
        if !self.spatial_grid.is_empty() {
            self.spatial_grid.remove(id);
        }
        self.registry.retire(id);
        self.activity.entity_count -= 1;
        if tags.contains(EntityTags::PHYSICS_ACTIVE) {
            self.activity.exited_active_physics.push(id);
        }
        self.spatial.migration_dirty.remove(&id);
        for child in self.hierarchy.remove_entity(id) {
            self.remove_component::<BoneSocketAttachment>(child);
        }
    }

    pub fn world_position(&self, id: EntityId) -> Option<DVec3> {
        if !self.is_alive(id) {
            return None;
        }
        let loc = self.registry.locations[id.index as usize];
        if loc.persistent {
            return self.spatial.persistent_positions.get(&id).copied();
        }
        let transform = block_soa::transforms(self.spatial.arena.block_bytes(loc.block_id))
            [loc.row_index as usize];
        Some(self.chunk_origin(loc.chunk_coord) + transform.pos().as_dvec3())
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
        let prev =
            block_soa::tags(self.spatial.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        self.components
            .set_active(&mut self.registry.locations[id.index as usize], activity);
        let mut tags = prev;
        activity.apply(&mut tags);
        if tags != prev {
            self.set_tags(id, tags);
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
        if tags.contains(EntityTags::PHYSICS_ACTIVE)
            && !tags.intersects(EntityTags::DYNAMIC_BODY | EntityTags::MOVER_ENABLED)
        {
            self.activity.physics_poses.push(id);
        }
        let origin = if loc.persistent {
            self.spatial.persistent_positions.insert(id, world_pos);
            DVec3::ZERO
        } else {
            if tags.contains(EntityTags::MOVABLE) {
                self.spatial.migration_dirty.insert(id);
            }
            self.chunk_origin(loc.chunk_coord)
        };
        let local = (world_pos - origin).as_vec3();
        let xfs = block_soa::transforms_mut(self.spatial.arena.block_bytes_mut(loc.block_id));
        let scl = scale.unwrap_or_else(|| xfs[loc.row_index as usize].scl());
        xfs[loc.row_index as usize] = Transform::from_trs(local, rot, scl);
        if mark_children_dirty && self.hierarchy.has_children(id) {
            self.hierarchy.mark_dirty(id);
        }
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
        let before = prev.contains(EntityTags::PHYSICS_ACTIVE);
        let after = tags.contains(EntityTags::PHYSICS_ACTIVE);
        if before != after {
            if after {
                self.activity.entered_active_physics.push(id);
            } else {
                self.activity.exited_active_physics.push(id);
            }
        }
        cols[loc.row_index as usize] = tags;
        if !loc.persistent
            && !prev.contains(EntityTags::MOVABLE)
            && tags.contains(EntityTags::MOVABLE)
        {
            self.spatial.migration_dirty.insert(id);
        }
    }

    /// Traversal in render order without decoding untouched SoA rows.
    pub fn for_each_block(&self, mut visit: impl FnMut(BlockId, DVec3, ChunkResidency, bool)) {
        for &bid in &self.spatial.persistent.blocks {
            visit(bid, DVec3::ZERO, ChunkResidency::ActiveSim, false);
        }
        for (&coord, chunk) in &self.spatial.chunks {
            let origin = self.chunk_origin(coord);
            for &bid in &chunk.blocks {
                let authored = matches!(
                    self.spatial.arena.header(bid).archetype_id,
                    AUTHORED | SHARED
                );
                visit(
                    bid,
                    origin,
                    if authored {
                        chunk.residency
                    } else {
                        ChunkResidency::ActiveSim
                    },
                    authored,
                );
            }
        }
    }

    /// Iterate all live entities across Persistent Layer and all resident Spatial Chunks.
    pub fn for_each_entity(&self, mut f: impl FnMut(IVec3, DVec3, ChunkResidency, EntityRowData)) {
        self.for_each_block(|bid, origin, residency, _| {
            let bytes = self.spatial.arena.block_bytes(bid);
            for i in 0..block_soa::block_count(bytes) {
                let row = block_soa::read_row(bytes, i);
                let loc = self.registry.locations[row.id.index as usize];
                let base = if loc.persistent {
                    self.spatial.persistent_positions[&row.id] - row.transform.pos().as_dvec3()
                } else {
                    origin
                };
                f(loc.chunk_coord, base, residency, row);
            }
        });
    }

    /// Snapshot all known spatial chunks (resident + unloaded blueprints) for UI World Partition visualization:
    /// returns `(coord, residency, entity_count, block_count)` sorted by `(z, x)`.
    pub fn chunk_grid_summary(&self) -> Vec<(IVec3, ChunkResidency, u32, u32)> {
        let resident = &self.spatial.chunks;
        let blueprints = &self.partition.blueprints;
        // A resident row takes precedence. The residency map is already indexed.
        let mut out = Vec::with_capacity(blueprints.len().max(resident.len()));
        for &coord in blueprints.keys() {
            if !resident.contains_key(&coord) {
                out.push((coord, ChunkResidency::Unloaded, 0, 0));
            }
        }
        for (&coord, chunk) in resident {
            let count = chunk
                .blocks
                .iter()
                .map(|&bid| block_soa::block_count(self.spatial.arena.block_bytes(bid)) as u32)
                .sum();
            out.push((coord, chunk.residency, count, chunk.blocks.len() as u32));
        }
        out.sort_unstable_by_key(|(c, _, _, _)| (c.z, c.x));
        out
    }

    /// Count live entities stored in the Persistent Layer.
    pub fn persistent_entity_count(&self) -> u32 {
        self.spatial
            .persistent
            .blocks
            .iter()
            .map(|&bid| block_soa::block_count(self.spatial.arena.block_bytes(bid)) as u32)
            .sum()
    }

    /// Collect entities living inside a specific spatial chunk (`Some(coord)`) or Persistent Layer (`None`).
    /// Returns `(residency, block_count, total_entities, sampled_rows)` where each row contains
    /// `(EntityRowData, world_position, display_name)`.
    pub fn inspect_chunk_entities(
        &self,
        coord: Option<IVec3>,
        max_items: usize,
    ) -> (
        ChunkResidency,
        u32,
        u32,
        Vec<(EntityRowData, DVec3, String)>,
    ) {
        let (chunk_opt, origin) = match coord {
            Some(c) => (self.spatial.chunks.get(&c), self.chunk_origin(c)),
            None => (Some(&self.spatial.persistent), DVec3::ZERO),
        };
        let Some(chunk) = chunk_opt else {
            return (ChunkResidency::Unloaded, 0, 0, Vec::new());
        };
        let mut total = 0u32;
        let mut rows = Vec::with_capacity(max_items.min(256));
        for &bid in &chunk.blocks {
            let bytes = self.spatial.arena.block_bytes(bid);
            let n = block_soa::block_count(bytes);
            total += n as u32;
            if rows.len() < max_items {
                for r in 0..n {
                    if rows.len() >= max_items {
                        break;
                    }
                    let row = block_soa::read_row(bytes, r);
                    let wpos = self
                        .spatial
                        .persistent_positions
                        .get(&row.id)
                        .copied()
                        .unwrap_or_else(|| origin + row.transform.pos().as_dvec3());
                    let name = self
                        .name(row.id)
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("Entity#{}", row.id.index));
                    rows.push((row, wpos, name));
                }
            }
        }
        (chunk.residency, chunk.blocks.len() as u32, total, rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Mat4;

    #[test]
    fn despawn_or_reparent_clears_socket_without_reusing_parent() -> Result<()> {
        let mut w = World::new(Default::default(), 1)?;
        let parent = w.spawn(Default::default())?;
        let other = w.spawn(Default::default())?;
        let child = w.spawn(Default::default())?;
        let socket = BoneSocketAttachment {
            parent,
            bone_index: 0,
            local_transform: Mat4::IDENTITY,
        };
        assert!(w.set_bone_attachment(child, Some(socket)));
        assert!(!w.attach(parent, child));
        assert!(w.attach(child, other));
        assert!(w.component::<BoneSocketAttachment>(child).is_none());
        assert!(w.set_bone_attachment(child, Some(socket)));
        w.despawn(parent);
        let new = w.spawn(Default::default())?;
        assert_eq!(new.index, parent.index);
        assert!(w.query::<BoneSocketAttachment>().next().is_none());
        assert!(w.parent(child).is_none());
        assert!(!w.attach(child, parent));
        Ok(())
    }

    #[test]
    fn chunk_migration_and_zero_fragmentation_unload() {
        let mut world = World::new(StreamingConfig::default(), 4).unwrap();
        let initial_free = world.spatial.arena.free_blocks_count();

        // Spawn a movable character + movable point light inside chunk (0,0)
        let hero = world
            .spawn(EntitySpawnDesc {
                name: "Hero".into(),
                world_position: DVec3::new(10.0, 0.0, 10.0),
                tags: EntityTags::VISIBLE
                    | EntityTags::MOVABLE
                    | EntityTags::SPATIALLY_LOADED
                    | EntityTags::HAS_SKELETON
                    | EntityTags::PHYSICS_CAPABLE,
                ..Default::default()
            })
            .unwrap();

        let torch = world
            .spawn(EntitySpawnDesc {
                name: "Hero Torch".into(),
                world_position: DVec3::new(10.5, 1.5, 10.0),
                tags: EntityTags::VISIBLE | EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED,
                light: Some(LightComponent::point([1.0, 0.7, 0.3], 25.0, 18.0, 0.2)),
                ..Default::default()
            })
            .unwrap();
        world.hierarchy.attach(torch, hero);

        assert_eq!(
            world.registry.locations[hero.index as usize].chunk_coord,
            IVec3::new(0, 0, 0)
        );

        // Move hero + torch across the chunk boundary beyond migration hysteresis into chunk (1,0)
        let cross_x =
            f64::from(world.config.chunk_size_m + world.config.migration_hysteresis_m + 2.0);
        world.set_world_transform(hero, DVec3::new(cross_x, 0.0, 10.0), Quat::IDENTITY, None);
        world.set_world_transform(
            torch,
            DVec3::new(cross_x + 0.5, 1.5, 10.0),
            Quat::IDENTITY,
            None,
        );

        let reqs = world.collect_migrations();
        assert_eq!(reqs.len(), 2);
        let moved = world.flush_migrations(&reqs).unwrap();
        assert_eq!(moved, 2);
        assert_eq!(
            world.spatial.arena.used_blocks_count(),
            1,
            "the empty origin block must be reusable"
        );
        assert_eq!(world.last_streaming_stats.migrations_this_frame, 2);
        assert_eq!(
            world
                .update_streaming(DVec3::ZERO)
                .unwrap()
                .migrations_this_frame,
            0
        );

        // Handles remain 100% valid, positions accurate, SceneGraph intact!
        assert_eq!(
            world.registry.locations[hero.index as usize].chunk_coord,
            IVec3::new(1, 0, 0)
        );
        assert_eq!(
            world.registry.locations[torch.index as usize].chunk_coord,
            IVec3::new(1, 0, 0)
        );
        assert!((world.world_position(hero).unwrap().x - cross_x).abs() < 1e-4);
        assert_eq!(world.hierarchy.parent(torch), Some(hero));

        // Unloading both chunks returns ALL 64 KiB blocks back to arena free-list!
        world.unload_chunk(IVec3::new(0, 0, 0));
        world.unload_chunk(IVec3::new(1, 0, 0));
        assert_eq!(world.spatial.arena.free_blocks_count(), initial_free);
    }

    #[test]
    fn grid_summary_merges_residency_with_sparse_blueprints_in_row_order() -> Result<()> {
        let mut w = World::new(StreamingConfig::default(), 1)?;
        let far = IVec3::new(-80, 0, 100);
        let other = IVec3::new(60, 0, -100);
        for coord in [far, IVec3::ZERO, other] {
            w.register_chunk_blueprint(ChunkBlueprint {
                coord,
                shared_entities: vec![],
                detail_entities: vec![EntitySpawnDesc::default()],
                proxy_entities: vec![],
                fast_geo: None,
            });
        }
        w.stream_sync(StreamSources::camera(DVec3::ZERO))?;
        // An unregistered spatial entity must be visible alongside the blueprints.
        let position = DVec3::new(-0.5, 0., 0.);
        let coord = w.chunk_coord_for_pos(position);
        w.spawn(EntitySpawnDesc {
            world_position: position,
            tags: EntityTags::SPATIALLY_LOADED,
            ..Default::default()
        })?;
        let rows = w.chunk_grid_summary();
        assert_eq!(
            rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            [other, coord, IVec3::ZERO, far]
        );
        assert_eq!(rows[0], (other, ChunkResidency::Unloaded, 0, 0));
        assert_eq!(rows[3], (far, ChunkResidency::Unloaded, 0, 0));
        assert_eq!((rows[1].2, rows[1].3), (1, 1));
        assert_eq!(rows[2], (IVec3::ZERO, ChunkResidency::ActiveSim, 1, 1));
        w.unload_chunk(IVec3::ZERO);
        assert_eq!(
            w.chunk_grid_summary()[2],
            (IVec3::ZERO, ChunkResidency::Unloaded, 0, 0)
        );
        Ok(())
    }

    #[test]
    fn sync_streaming_separates_simulation_and_view() {
        let mut w = World::new(StreamingConfig::default(), 1).unwrap();
        w.register_chunk_blueprint(ChunkBlueprint {
            shared_entities: vec![],
            coord: IVec3::ZERO,
            detail_entities: vec![EntitySpawnDesc::default()],
            proxy_entities: vec![],
            fast_geo: None,
        });
        let stats = w
            .stream_sync(StreamSources {
                simulation: DVec3::X * 5000.,
                ..StreamSources::camera(DVec3::ZERO)
            })
            .unwrap();
        assert_eq!((stats.active_chunks, stats.dormant_chunks), (0, 1));
        assert_eq!(w.update_streaming(DVec3::ZERO).unwrap().active_chunks, 1);
    }

    #[test]
    fn streamed_layers_never_own_runtime_actors_or_lose_precision() {
        let mut w = World::new(StreamingConfig::default(), 1).unwrap();
        let live = w
            .spawn(EntitySpawnDesc {
                tags: EntityTags::SPATIALLY_LOADED | EntityTags::MOVABLE,
                ..Default::default()
            })
            .unwrap();
        let remote = DVec3::new(1e10 + 0.125, 7.0, -1e10 + 0.725);
        let parent = w
            .spawn(EntitySpawnDesc {
                world_position: remote,
                tags: EntityTags::PERSISTENT,
                ..Default::default()
            })
            .unwrap();
        w.hierarchy.attach(live, parent);
        w.register_chunk_blueprint(ChunkBlueprint {
            shared_entities: vec![],
            coord: IVec3::ZERO,
            detail_entities: vec![EntitySpawnDesc::default()],
            proxy_entities: vec![EntitySpawnDesc::default()],
            fast_geo: None,
        });
        for (distance, count) in [(0., 3), (1000., 3), (2500., 2), (0., 3)] {
            let stats = w.update_streaming(DVec3::X * distance).unwrap();
            assert_eq!(stats.total_entities, count);
            assert!(w.is_alive(live));
            assert_eq!(w.hierarchy.parent(live), Some(parent));
            assert_eq!(w.world_position(parent), Some(remote));
        }
        w.set_world_transform(live, DVec3::X * 150., Quat::IDENTITY, None);
        assert_eq!(w.migrate_dirty().unwrap(), 1);
        assert_eq!(w.migrate_dirty().unwrap(), 0);
        w.update_streaming(DVec3::splat(5000.)).unwrap();
        assert!(w.is_alive(live));
        w.set_world_transform(parent, remote + DVec3::X, Quat::IDENTITY, None);
        assert_eq!(w.world_position(parent), Some(remote + DVec3::X));
    }

    #[test]
    fn file_streaming_is_bounded_cancellable_and_keeps_proxy_until_ready() {
        let cfg = StreamingConfig {
            max_transitions_per_frame: 1,
            max_spawns_per_frame: 1,
            ..Default::default()
        };
        let mut w = World::new(cfg, 1).unwrap();
        let path =
            std::env::temp_dir().join(format!("new-engine-cell-{}.json", std::process::id()));
        let cell = ChunkBlueprint {
            shared_entities: vec![],
            coord: IVec3::ZERO,
            proxy_entities: vec![EntitySpawnDesc::default()],
            detail_entities: vec![EntitySpawnDesc::default(); 2],
            fast_geo: None,
        };
        std::fs::write(&path, serde_json::to_vec(&cell).unwrap()).unwrap();
        w.register_chunk_file(IVec3::ZERO, path.clone());
        w.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::X,
            ..cell.clone()
        });
        let far = DVec3::new(1000., 0., 0.);
        assert_eq!(w.update_streaming(far).unwrap().proxy_chunks, 2);
        let near = StreamSources::camera(DVec3::ZERO);
        let first = w.stream_frame(near).unwrap();
        assert_eq!((first.proxy_chunks, first.deferred_transitions), (2, 2));
        assert_eq!(
            w.stream_frame(StreamSources::camera(far))
                .unwrap()
                .deferred_transitions,
            0
        );
        let sources = StreamSources {
            simulation: far,
            ..near
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let stats = w.stream_frame(sources).unwrap();
            assert!(stats.prepared_chunks <= 1 && stats.active_chunks == 0);
            assert_eq!(stats.dormant_chunks + stats.proxy_chunks, 2);
            if stats.deferred_transitions == 0 {
                assert_eq!((stats.total_entities, stats.dormant_chunks), (4, 2));
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::fs::remove_file(path).unwrap();
        assert_eq!(w.stream_frame(near).unwrap().active_chunks, 1);
        assert_eq!(w.stream_frame(near).unwrap().active_chunks, 2);
    }

    #[test]
    fn synchronous_teleport_can_reuse_the_entire_arena() -> Result<()> {
        let mut w = World::new(StreamingConfig::default(), 1)?;
        // The destination sorts ahead of the source in the spatial index.
        for base in [-100, 100] {
            for x in -2..2 {
                for z in -2..2 {
                    let coord = IVec3::new(x, 0, z + base);
                    w.register_chunk_blueprint(ChunkBlueprint {
                        coord,
                        detail_entities: vec![EntitySpawnDesc {
                            world_position: w.chunk_origin(coord),
                            ..Default::default()
                        }],
                        ..Default::default()
                    });
                }
            }
        }
        for z in [100, -100, 100] {
            let origin = w.chunk_origin(IVec3::new(0, 0, z));
            let stats = w.update_streaming(origin)?;
            assert_eq!(stats.active_chunks, 16);
            assert_eq!(stats.unloaded_blueprints, 16);
            assert_eq!(stats.total_entities, 16);
            assert_eq!(w.spatial.arena.free_blocks_count(), 0);
        }
        Ok(())
    }

    #[test]
    fn insufficient_space_preserves_resident_proxy() {
        let mut w = World::new(StreamingConfig::default(), 1).unwrap();
        w.register_chunk_blueprint(ChunkBlueprint {
            shared_entities: vec![],
            coord: IVec3::ZERO,
            proxy_entities: vec![EntitySpawnDesc::default()],
            detail_entities: vec![EntitySpawnDesc::default(); 16 * BLOCK_ENTITY_CAPACITY + 1],
            fast_geo: None,
        });
        w.update_streaming(DVec3::X * 1000.).unwrap();
        assert!(w.update_streaming(DVec3::ZERO).is_err());
        assert_eq!(
            w.spatial.chunks[&IVec3::ZERO].residency,
            ChunkResidency::ProxyOnly
        );
        assert_eq!(w.spatial.arena.used_blocks_count(), 1);
    }

    #[test]
    fn four_state_streaming_transitions() {
        let cfg = StreamingConfig::default();
        let mut world = World::new(cfg, 4).unwrap();
        // Place blueprint well outside prefetch_radius_m (520m) so camera at origin sees ProxyOnly
        let gx = ((cfg.prefetch_radius_m + cfg.chunk_size_m) / cfg.chunk_size_m).ceil() as i32;
        let coord = IVec3::new(gx, 0, 0);
        let half = f64::from(cfg.chunk_size_m) * 0.5;
        let center = world.chunk_origin(coord) + DVec3::new(half, 0.0, half);
        world.register_chunk_blueprint(ChunkBlueprint {
            shared_entities: vec![],
            coord,
            proxy_entities: vec![EntitySpawnDesc {
                name: "HLOD Proxy".into(),
                world_position: center,
                tags: EntityTags::VISIBLE | EntityTags::CAST_SHADOW,
                ..Default::default()
            }],
            detail_entities: vec![EntitySpawnDesc {
                name: "Full Shrine".into(),
                world_position: center,
                tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE | EntityTags::HAS_SKELETON,
                ..Default::default()
            }],
            fast_geo: None,
        });

        // 1. Camera at origin (beyond prefetch_radius_m, inside proxy_radius_m -> ProxyOnly)
        let s1 = world.update_streaming(DVec3::ZERO).unwrap();
        assert_eq!(s1.proxy_chunks, 1);
        assert_eq!(s1.active_chunks, 0);

        // 2. Camera moves into mid prefetch ring (between active_radius_m and prefetch_radius_m -> LoadedDormant)
        let mid_dist = f64::from((cfg.active_radius_m + cfg.prefetch_radius_m) * 0.5);
        let s_mid = world
            .update_streaming(DVec3::new(center.x - mid_dist, 0.0, center.z))
            .unwrap();
        assert_eq!(s_mid.dormant_chunks, 1);
        assert_eq!(s_mid.active_chunks, 0);

        // 3. Camera moves within active_radius_m -> ActiveSim (activates PHYSICS_ACTIVE | UAF_ACTIVE)
        let near_dist = f64::from(cfg.active_radius_m * 0.5);
        let s2 = world
            .update_streaming(DVec3::new(center.x - near_dist, 0.0, center.z))
            .unwrap();
        assert_eq!(s2.active_chunks, 1);
        let mut found_active = false;
        world.for_each_entity(|_, _, _, row| {
            if row
                .tags
                .contains(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE)
            {
                found_active = true;
            }
        });
        assert!(found_active);

        // 4. Downgrade only after the hysteresis band. Don't leave active flags on dormant entities.
        let edge = f64::from(cfg.active_radius_m + cfg.ring_hysteresis_m);
        assert_eq!(
            world
                .update_streaming(center + DVec3::X * edge)
                .unwrap()
                .active_chunks,
            1
        );
        assert_eq!(
            world
                .update_streaming(center + DVec3::X * (edge + 1.0))
                .unwrap()
                .dormant_chunks,
            1
        );
        let (entered, exited) = world.take_streaming_physics_events();
        assert_eq!(entered.len(), 1);
        assert_eq!(entered, exited);
        let active = EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE;
        assert!(!world.get_row(entered[0]).unwrap().tags.intersects(active));

        // 5. Camera moves far beyond proxy_radius_m -> Unloaded, blocks returned
        let far_x = center.x - f64::from(cfg.proxy_radius_m + cfg.ring_hysteresis_m + 200.0);
        let s3 = world.update_streaming(DVec3::new(far_x, 0.0, 0.0)).unwrap();
        assert_eq!(s3.active_chunks, 0);
        assert_eq!(s3.dormant_chunks, 0);
        assert_eq!(s3.proxy_chunks, 0);
        assert_eq!(s3.unloaded_blueprints, 1);
        assert!(!world.is_alive(entered[0]));
        let replacement = ChunkBlueprint {
            coord,
            ..Default::default()
        };
        world.register_chunk_blueprint(replacement);
        assert_eq!(
            world
                .update_streaming(DVec3::splat(far_x))
                .unwrap()
                .unloaded_blueprints,
            1
        );
    }

    #[test]
    fn hierarchy_propagates_deep_transforms_in_topological_depth_order() -> Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let root = w.spawn(EntitySpawnDesc {
            world_position: DVec3::new(10.0, 0.0, 0.0),
            ..Default::default()
        })?;
        let mid = w.spawn(Default::default())?;
        let leaf = w.spawn(Default::default())?;

        assert!(w.attach_with_local_transform(
            mid,
            root,
            crate::LocalTransform {
                position: Vec3::new(2.0, 0.0, 0.0),
                rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
                scale: Vec3::splat(2.0),
            },
        ));
        assert!(w.attach_with_local_transform(
            leaf,
            mid,
            crate::LocalTransform {
                position: Vec3::new(0.0, 0.0, 3.0),
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        ));
        assert_eq!(w.hierarchy_depth(root), 0);
        assert_eq!(w.hierarchy_depth(mid), 1);
        assert_eq!(w.hierarchy_depth(leaf), 2);

        // Single pass updates mid then leaf deterministically.
        assert_eq!(w.propagate_hierarchy_transforms(), 2);
        // Second call with no dirty edits does zero work.
        assert_eq!(w.propagate_hierarchy_transforms(), 0);

        let mid_pos = w.world_position(mid).unwrap();
        assert!((mid_pos - DVec3::new(12.0, 0.0, 0.0)).length() < 1e-4);
        // mid rotated +90 deg around Y maps +Z (0,0,3) * scale 2 -> (+6, 0, 0), so leaf = (18, 0, 0).
        let leaf_pos = w.world_position(leaf).unwrap();
        assert!((leaf_pos - DVec3::new(18.0, 0.0, 0.0)).length() < 1e-4);

        // Moving root automatically dirties the entire subtree.
        w.set_world_transform(root, DVec3::new(20.0, 5.0, 0.0), Quat::IDENTITY, None);
        assert_eq!(w.propagate_hierarchy_transforms(), 2);
        let leaf_after = w.world_position(leaf).unwrap();
        assert!((leaf_after - DVec3::new(28.0, 5.0, 0.0)).length() < 1e-4);
        Ok(())
    }
}
