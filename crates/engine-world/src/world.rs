use crate::block_soa::{self, BLOCK_ENTITY_CAPACITY, EntityRowData};
use crate::light::LightComponent;
use crate::scene_graph::SceneGraph;
use crate::streaming::{ChunkBlueprint, ChunkResidency, StreamingConfig, StreamingStats};
use crate::streaming::{ChunkSource, StreamQueue, StreamSources};
use anyhow::Result;
use engine_core::{AssetId, BlockId, EntityId, EntityTags, Transform, WorldMemoryArena};
use glam::{DVec3, IVec3, Mat4, Quat, Vec3};
use std::collections::{HashMap, HashSet};

/// Arena blocks with this owner are replaced by streaming. Live actors use separate blocks.
const AUTHORED: u32 = 1;

/// Stable across swap-removal in an authored block, for the lifetime of this source.
struct PromotedActor {
    source: IVec3,
    slot: (bool, usize),
}

pub const PERSISTENT_CHUNK_SLOT: u32 = u32::MAX;

/// Global O(1) indirection table entry mapping `EntityId.index -> (chunk, 64 KiB block, row)`.
#[derive(Clone, Copy, Debug)]
pub struct EntityLocation {
    pub generation: u32,
    pub alive: bool,
    pub persistent: bool,
    pub chunk_coord: IVec3,
    pub block_id: BlockId,
    pub row_index: u16,
    source_row: u32,
}

impl Default for EntityLocation {
    fn default() -> Self {
        Self {
            generation: 1,
            alive: false,
            persistent: false,
            chunk_coord: IVec3::ZERO,
            block_id: BlockId::INVALID,
            row_index: 0,
            source_row: 0,
        }
    }
}

/// Logical spatial chunk owning a list of pre-allocated 64 KiB `BlockId`s from `WorldMemoryArena`.
#[derive(Clone, Debug)]
pub struct SpatialChunk {
    pub coord: IVec3,
    pub slot_id: u32,
    pub residency: ChunkResidency,
    pub blocks: Vec<BlockId>,
}

impl SpatialChunk {
    pub fn new(coord: IVec3, slot_id: u32, residency: ChunkResidency) -> Self {
        Self {
            coord,
            slot_id,
            residency,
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
    pub config: StreamingConfig,
    pub arena: WorldMemoryArena,
    pub chunks: HashMap<IVec3, SpatialChunk>,
    pub persistent: SpatialChunk,
    blueprints: HashMap<IVec3, ChunkSource>,
    stream_queue: StreamQueue,
    migration_dirty: HashSet<EntityId>,
    persistent_positions: HashMap<EntityId, DVec3>,
    stream_index: crate::streaming::StreamIndex,
    // Source slot -> live actor promoted out of its authored layer.
    promoted: HashMap<IVec3, HashMap<(bool, usize), EntityId>>,
    entity_count: u32,
    pub locations: Vec<EntityLocation>,
    free_entity_indices: Vec<u32>,
    next_chunk_slot: u32,
    pub scene_graph: SceneGraph,
    pub names: HashMap<EntityId, String>,
    pub lights: HashMap<EntityId, LightComponent>,
    pub bone_attachments: HashMap<EntityId, BoneSocketAttachment>,
    /// Optional GPU-native zero-flattening `NaniteAssemblyAsset` binding per entity (keeps 64 KiB SoA blocks unchanged!).
    assemblies: HashMap<EntityId, AssetId>,
    pub last_streaming_stats: StreamingStats,
    /// Entities that entered `ActiveSim` with `PHYSICS_CAPABLE` since last drain (consumed by Runtime -> PhysicsThread).
    entered_active_physics: Vec<EntityId>,
    /// Entities that left `ActiveSim` or unloaded since last drain (consumed by Runtime -> PhysicsThread).
    exited_active_physics: Vec<EntityId>,
    /// Live count of entities tagged `WIND_ANIMATED | VOXEL_FOLIAGE` so Runtime skips foliage skinning when 0.
    active_foliage_count: u32,
}

#[inline]
fn is_foliage_entity(tags: EntityTags) -> bool {
    tags.intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE)
}

#[inline]
fn apply_residency_tags(tags: &mut EntityTags, active: bool) {
    if active {
        if tags.contains(EntityTags::PHYSICS_CAPABLE) {
            tags.insert(EntityTags::PHYSICS_ACTIVE);
        }
        if tags.contains(EntityTags::HAS_SKELETON) {
            tags.insert(EntityTags::UAF_ACTIVE);
        }
    } else {
        tags.remove(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
    }
}

impl World {
    pub fn new(config: StreamingConfig, arena_mib: u32) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            config,
            components: Default::default(),
            arena: WorldMemoryArena::with_megabytes(arena_mib)?,
            chunks: HashMap::new(),
            persistent: SpatialChunk::new(
                IVec3::ZERO,
                PERSISTENT_CHUNK_SLOT,
                ChunkResidency::ActiveSim,
            ),
            blueprints: HashMap::new(),
            stream_queue: StreamQueue::default(),
            migration_dirty: HashSet::new(),
            persistent_positions: HashMap::new(),
            stream_index: Default::default(),
            promoted: HashMap::new(),
            entity_count: 0,
            locations: Vec::with_capacity(4096),
            free_entity_indices: Vec::new(),
            next_chunk_slot: 1,
            scene_graph: SceneGraph::default(),
            names: HashMap::new(),
            lights: HashMap::new(),
            bone_attachments: HashMap::new(),
            assemblies: HashMap::new(),
            last_streaming_stats: StreamingStats::default(),
            entered_active_physics: Vec::new(),
            exited_active_physics: Vec::new(),
            active_foliage_count: 0,
        })
    }

    #[inline]
    pub fn has_foliage_entities(&self) -> bool {
        self.active_foliage_count > 0
    }

    /// Drain streaming physics lifecycle events (`entered_active_sim`, `exited_active_sim`) emitted
    /// by `update_streaming` / `unload_chunk` so `EngineRuntime` automatically synchronizes `PhysicsThread`!
    pub fn take_streaming_physics_events(&mut self) -> (Vec<EntityId>, Vec<EntityId>) {
        (
            std::mem::take(&mut self.entered_active_physics),
            std::mem::take(&mut self.exited_active_physics),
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
        self.locations
            .get(id.index as usize)
            .is_some_and(|l| l.alive && l.generation == id.generation)
    }

    /// Cell that owns this streamed entity. Direct spawns and promoted
    /// runtime entities have no dependency on an authored layer.
    pub fn authored_cell(&self, id: EntityId) -> Option<IVec3> {
        let loc = self.locations.get(id.index as usize)?;
        (loc.alive
            && loc.generation == id.generation
            && !loc.persistent
            && self.arena.header(loc.block_id).archetype_id == AUTHORED)
            .then_some(loc.chunk_coord)
    }

    fn alloc_entity_id(&mut self) -> EntityId {
        if let Some(idx) = self.free_entity_indices.pop() {
            let loc = &mut self.locations[idx as usize];
            loc.alive = true;
            EntityId::new(idx, loc.generation)
        } else {
            let idx = self.locations.len() as u32;
            self.locations.push(EntityLocation {
                generation: 1,
                alive: true,
                ..Default::default()
            });
            EntityId::new(idx, 1)
        }
    }

    fn ensure_chunk(
        &mut self,
        coord: IVec3,
        default_residency: ChunkResidency,
    ) -> &mut SpatialChunk {
        let next_slot = &mut self.next_chunk_slot;
        self.chunks.entry(coord).or_insert_with(|| {
            let slot = *next_slot;
            *next_slot += 1;
            SpatialChunk::new(coord, slot, default_residency)
        })
    }

    fn insert_into_chunk_blocks(
        arena: &mut WorldMemoryArena,
        chunk: &mut SpatialChunk,
        row: EntityRowData,
        owner: u32,
    ) -> Result<(BlockId, u16)> {
        // Find a block with spare capacity, or borrow a fresh 64 KiB block in O(1)
        for &bid in &chunk.blocks {
            let header = arena.header(bid);
            if header.archetype_id != owner || header.count == header.capacity {
                continue;
            }
            let bytes = arena.block_bytes_mut(bid);
            if let Some(ridx) = block_soa::push_row(bytes, row) {
                return Ok((bid, ridx));
            }
        }
        let bid = arena
            .alloc_block(chunk.slot_id, owner, BLOCK_ENTITY_CAPACITY as u16)
            .ok_or_else(|| {
                anyhow::anyhow!("WorldMemoryArena exhausted (all 64 KiB blocks in use)")
            })?;
        chunk.blocks.push(bid);
        let ridx = block_soa::push_row(arena.block_bytes_mut(bid), row)
            .expect("fresh 64 KiB block has capacity");
        Ok((bid, ridx))
    }

    fn insert_spatial_row(
        &mut self,
        coord: IVec3,
        row: EntityRowData,
        owner: u32,
    ) -> Result<(BlockId, u16)> {
        use std::collections::hash_map::Entry;
        match self.chunks.entry(coord) {
            Entry::Occupied(mut entry) => {
                Self::insert_into_chunk_blocks(&mut self.arena, entry.get_mut(), row, owner)
            }
            Entry::Vacant(entry) => {
                let initial = if self.blueprints.contains_key(&coord) {
                    ChunkResidency::Unloaded
                } else {
                    ChunkResidency::ActiveSim
                };
                let mut chunk = SpatialChunk::new(coord, self.next_chunk_slot, initial);
                // Do not publish a phantom cell when the arena is exhausted.
                let location =
                    Self::insert_into_chunk_blocks(&mut self.arena, &mut chunk, row, owner)?;
                self.next_chunk_slot += 1;
                entry.insert(chunk);
                Ok(location)
            }
        }
    }

    /// Spawn an entity into its owning spatial chunk (or Persistent Layer if `PERSISTENT`/`LIGHT_INFINITE`).
    pub fn spawn(&mut self, desc: EntitySpawnDesc) -> Result<EntityId> {
        let active = desc.tags.contains(EntityTags::PHYSICS_ACTIVE);
        let id = self.spawn_inner(desc, None)?;
        if active {
            self.entered_active_physics.push(id);
        }
        Ok(id)
    }

    fn spawn_inner(
        &mut self,
        mut desc: EntitySpawnDesc,
        authored: Option<IVec3>,
    ) -> Result<EntityId> {
        if let Some(ref light) = desc.light {
            desc.tags.insert(EntityTags::LIGHT);
            if light.kind.is_infinite() {
                desc.tags
                    .insert(EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT);
            }
        }

        let id = self.alloc_entity_id();
        let result = self.allocate_row(id, desc, authored);
        if result.is_err() {
            self.locations[id.index as usize].alive = false;
            self.free_entity_indices.push(id.index);
        }
        result
    }

    fn allocate_row(
        &mut self,
        id: EntityId,
        desc: EntitySpawnDesc,
        authored: Option<IVec3>,
    ) -> Result<EntityId> {
        let is_persistent = desc.tags.contains(EntityTags::PERSISTENT)
            || !desc.tags.contains(EntityTags::SPATIALLY_LOADED);

        let chunk_coord = if is_persistent {
            IVec3::ZERO
        } else {
            authored.unwrap_or_else(|| self.chunk_coord_for_pos(desc.world_position))
        };
        let local_pos = (desc.world_position - self.chunk_origin(chunk_coord)).as_vec3();
        let row = EntityRowData {
            id,
            tags: desc.tags,
            transform: Transform::from_trs(local_pos, desc.rotation, desc.scale),
            bounds: [0.0, 0.0, 0.0, desc.bounds_radius],
            mesh: desc.mesh,
            material: desc.material,
            skeleton: desc.skeleton,
            physics_proxy: desc.physics_proxy,
            tint: desc.tint,
        };
        let (bid, ridx) = if is_persistent {
            let location =
                Self::insert_into_chunk_blocks(&mut self.arena, &mut self.persistent, row, 0)?;
            self.persistent_positions.insert(id, desc.world_position);
            location
        } else {
            self.insert_spatial_row(
                chunk_coord,
                row,
                if authored.is_some() { AUTHORED } else { 0 },
            )?
        };

        let loc = &mut self.locations[id.index as usize];
        loc.alive = true;
        loc.persistent = is_persistent;
        loc.chunk_coord = chunk_coord;
        loc.block_id = bid;
        loc.row_index = ridx;
        loc.source_row = 0;

        if !desc.name.is_empty() {
            self.names.insert(id, desc.name);
        }
        if let Some(light) = desc.light {
            self.lights.insert(id, light);
        }
        if desc.assembly.is_valid() {
            self.assemblies.insert(id, desc.assembly);
        }
        if is_foliage_entity(desc.tags) {
            self.active_foliage_count = self.active_foliage_count.saturating_add(1);
        }
        self.entity_count += 1;
        Ok(id)
    }

    pub fn despawn(&mut self, id: EntityId) {
        if !self.is_alive(id) {
            return;
        }
        let loc = self.locations[id.index as usize];
        let tags = block_soa::tags(self.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        let moved = block_soa::swap_remove_row(
            self.arena.block_bytes_mut(loc.block_id),
            loc.row_index as usize,
        );
        if let Some(moved_id) = moved {
            self.locations[moved_id.index as usize].row_index = loc.row_index;
        }
        self.release_empty_block(loc);
        self.retire_entity(id, tags);
    }

    fn retire_entity(&mut self, id: EntityId, tags: EntityTags) {
        if is_foliage_entity(tags) {
            self.active_foliage_count = self.active_foliage_count.saturating_sub(1);
        }
        if !self.promoted.is_empty()
            && let Some(actor) = self.component::<PromotedActor>(id)
        {
            let (source, slot) = (actor.source, actor.slot);
            if let Some(slots) = self.promoted.get_mut(&source)
                && slots.get(&slot) == Some(&id)
            {
                slots.remove(&slot);
                if slots.is_empty() {
                    self.promoted.remove(&source);
                }
            }
        }
        let entry = &mut self.locations[id.index as usize];
        entry.alive = false;
        entry.generation = entry.generation.wrapping_add(1).max(1);
        entry.block_id = BlockId::INVALID;
        self.free_entity_indices.push(id.index);

        self.entity_count -= 1;
        self.components.clear_entity(id);
        if tags.contains(EntityTags::PHYSICS_ACTIVE) {
            self.exited_active_physics.push(id);
        }
        self.persistent_positions.remove(&id);
        self.migration_dirty.remove(&id);
        self.scene_graph.remove_entity(id);
        self.names.remove(&id);
        self.lights.remove(&id);
        self.bone_attachments.remove(&id);
        self.assemblies.remove(&id);
    }

    fn release_empty_block(&mut self, loc: EntityLocation) {
        if self.arena.header(loc.block_id).count != 0 {
            return;
        }
        if loc.persistent {
            self.persistent.blocks.retain(|id| *id != loc.block_id);
        } else if let Some(chunk) = self.chunks.get_mut(&loc.chunk_coord) {
            chunk.blocks.retain(|id| *id != loc.block_id);
            if chunk.blocks.is_empty()
                && (chunk.residency == ChunkResidency::Unloaded
                    || !self.blueprints.contains_key(&loc.chunk_coord))
            {
                self.chunks.remove(&loc.chunk_coord);
            }
        }
        self.arena.free_block(loc.block_id);
    }

    pub fn assemblies(&self) -> &HashMap<EntityId, AssetId> {
        &self.assemblies
    }

    pub fn set_assembly(&mut self, id: EntityId, assembly: AssetId) {
        if !self.is_alive(id) {
            return;
        }
        if assembly.is_valid() {
            self.assemblies.insert(id, assembly);
        } else {
            self.assemblies.remove(&id);
        }
        let header = self
            .arena
            .header_mut(self.locations[id.index as usize].block_id);
        header.version = header.version.wrapping_add(1);
    }

    pub fn world_position(&self, id: EntityId) -> Option<DVec3> {
        if !self.is_alive(id) {
            return None;
        }
        let loc = self.locations[id.index as usize];
        if loc.persistent {
            return self.persistent_positions.get(&id).copied();
        }
        let transform =
            block_soa::transforms(self.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        Some(self.chunk_origin(loc.chunk_coord) + transform.pos().as_dvec3())
    }

    pub fn get_row(&self, id: EntityId) -> Option<EntityRowData> {
        if !self.is_alive(id) {
            return None;
        }
        let loc = self.locations[id.index as usize];
        Some(block_soa::read_row(
            self.arena.block_bytes(loc.block_id),
            loc.row_index as usize,
        ))
    }

    /// Toggle `PHYSICS_ACTIVE` and `UAF_ACTIVE` flags on an entity according to active simulation range.
    pub fn set_entity_sim_active(&mut self, id: EntityId, active: bool) {
        if !self.is_alive(id) {
            return;
        }
        let loc = self.locations[id.index as usize];
        let prev = block_soa::tags(self.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        let mut tags = prev;
        apply_residency_tags(&mut tags, active);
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
        if !self.is_alive(id) {
            return;
        }
        let loc = self.locations[id.index as usize];
        let origin = if loc.persistent {
            self.persistent_positions.insert(id, world_pos);
            DVec3::ZERO
        } else {
            if block_soa::tags(self.arena.block_bytes(loc.block_id))[loc.row_index as usize]
                .contains(EntityTags::MOVABLE)
            {
                self.migration_dirty.insert(id);
            }
            self.chunk_origin(loc.chunk_coord)
        };
        let local = (world_pos - origin).as_vec3();
        let xfs = block_soa::transforms_mut(self.arena.block_bytes_mut(loc.block_id));
        let scl = scale.unwrap_or_else(|| xfs[loc.row_index as usize].scl());
        xfs[loc.row_index as usize] = Transform::from_trs(local, rot, scl);
    }

    pub fn set_tags(&mut self, id: EntityId, tags: EntityTags) {
        if !self.is_alive(id) {
            return;
        }
        let loc = self.locations[id.index as usize];
        let cols = block_soa::tags_mut(self.arena.block_bytes_mut(loc.block_id));
        let prev = cols[loc.row_index as usize];
        if is_foliage_entity(prev) != is_foliage_entity(tags) {
            if is_foliage_entity(tags) {
                self.active_foliage_count = self.active_foliage_count.saturating_add(1);
            } else {
                self.active_foliage_count = self.active_foliage_count.saturating_sub(1);
            }
        }
        let before = prev.contains(EntityTags::PHYSICS_ACTIVE);
        let after = tags.contains(EntityTags::PHYSICS_ACTIVE);
        if before != after {
            if after {
                self.entered_active_physics.push(id);
            } else {
                self.exited_active_physics.push(id);
            }
        }
        cols[loc.row_index as usize] = tags;
        if !loc.persistent
            && !prev.contains(EntityTags::MOVABLE)
            && tags.contains(EntityTags::MOVABLE)
        {
            self.migration_dirty.insert(id);
        }
    }

    /// Only transforms written since the previous migration barrier can have crossed a boundary.
    pub fn collect_migrations(&self) -> Vec<MigrationRequest> {
        let mut requests = Vec::new();
        let size = self.config.chunk_size_m;
        let h = self.config.migration_hysteresis_m;
        for &entity in &self.migration_dirty {
            let Some(row) = self.get_row(entity) else {
                continue;
            };
            if !row.tags.contains(EntityTags::MOVABLE) {
                continue;
            }
            let p = row.transform.pos();
            if p.x >= -h && p.x < size + h && p.z >= -h && p.z < size + h {
                continue;
            }
            let from_chunk = self.locations[entity.index as usize].chunk_coord;
            let position = self.chunk_origin(from_chunk) + p.as_dvec3();
            let to_chunk = self.chunk_coord_for_pos(position);
            if to_chunk != from_chunk {
                requests.push(MigrationRequest {
                    entity,
                    from_chunk,
                    to_chunk,
                    new_local_pos: (position - self.chunk_origin(to_chunk)).as_vec3(),
                });
            }
        }
        requests.sort_unstable_by_key(|m| m.entity.index);
        requests
    }

    pub fn migrate_dirty(&mut self) -> Result<u32> {
        let requests = self.collect_migrations();
        let moved = self.flush_migrations(&requests)?;
        self.migration_dirty.clear();
        Ok(moved)
    }

    /// Execute deferred cross-chunk migrations atomically in a GT sync point:
    /// 1) Read source SoA row, 2) Write into destination chunk's 64 KiB block with updated local pos,
    /// 3) Update `EntityLocationTable`, 4) Swap-remove source block (zero holes!),
    /// 5) Return empty source blocks if needed. All external `EntityId` handles stay 100% valid.
    pub fn flush_migrations(&mut self, requests: &[MigrationRequest]) -> Result<u32> {
        let mut migrated = 0u32;
        for req in requests {
            if !self.is_alive(req.entity) {
                continue;
            }
            let src_loc = self.locations[req.entity.index as usize];
            if src_loc.persistent || src_loc.chunk_coord != req.from_chunk {
                continue;
            }

            let mut row = block_soa::read_row(
                self.arena.block_bytes(src_loc.block_id),
                src_loc.row_index as usize,
            );
            row.transform.position = req.new_local_pos.to_array();

            let (dst_bid, dst_row) = self.insert_spatial_row(req.to_chunk, row, 0)?;

            if self.arena.header(src_loc.block_id).archetype_id == AUTHORED {
                let detail =
                    self.chunks[&req.from_chunk].residency >= ChunkResidency::LoadedDormant;
                let slot = (detail, src_loc.source_row as usize);
                self.promoted
                    .entry(req.from_chunk)
                    .or_default()
                    .insert(slot, req.entity);
                self.insert_component(
                    req.entity,
                    PromotedActor {
                        source: req.from_chunk,
                        slot,
                    },
                );
            }
            // Swap-remove from source 64 KiB block
            let moved_tail = block_soa::swap_remove_row(
                self.arena.block_bytes_mut(src_loc.block_id),
                src_loc.row_index as usize,
            );
            if let Some(tail_id) = moved_tail {
                self.locations[tail_id.index as usize].row_index = src_loc.row_index;
            }

            self.release_empty_block(src_loc);
            // Update migrated entity's indirection entry
            let loc = &mut self.locations[req.entity.index as usize];
            loc.chunk_coord = req.to_chunk;
            loc.block_id = dst_bid;
            loc.row_index = dst_row;
            migrated += 1;
        }
        self.last_streaming_stats.migrations_this_frame = migrated;
        Ok(migrated)
    }

    /// Recycle the entities in this spatial chunk and return all
    /// its 64 KiB `BlockId`s directly back to `WorldMemoryArena`'s free-list with zero heap fragmentation.
    pub fn unload_chunk(&mut self, coord: IVec3) {
        self.stream_index.reset(coord);
        self.retire_blocks(coord, false);
        self.stream_queue.cancel(coord);
    }

    fn retire_blocks(&mut self, coord: IVec3, authored_only: bool) {
        let Some(mut chunk) = self.chunks.remove(&coord) else {
            return;
        };
        chunk.blocks.retain(|&bid| {
            if authored_only && self.arena.header(bid).archetype_id != AUTHORED {
                return true;
            }
            let count = self.arena.header(bid).count as usize;
            for i in 0..count {
                let bytes = self.arena.block_bytes(bid);
                let (id, tags) = (block_soa::ids(bytes)[i], block_soa::tags(bytes)[i]);
                self.retire_entity(id, tags);
            }
            self.arena.free_block(bid);
            false
        });
        if !chunk.blocks.is_empty() {
            chunk.residency = ChunkResidency::Unloaded;
            self.chunks.insert(coord, chunk);
        }
    }

    pub fn register_chunk_blueprint(&mut self, bp: ChunkBlueprint) {
        self.register_source(bp.coord, ChunkSource::Memory(std::sync::Arc::new(bp)));
    }

    pub fn register_chunk_file(&mut self, coord: IVec3, file: std::path::PathBuf) {
        self.register_source(coord, ChunkSource::File(file));
    }

    fn register_source(&mut self, coord: IVec3, source: ChunkSource) {
        self.stream_queue.cancel(coord);
        self.promoted.remove(&coord);
        if self.blueprints.insert(coord, source).is_none() {
            self.stream_index.add(coord);
        } else {
            self.stream_index.reset(coord);
        }
        self.retire_blocks(coord, true);
    }

    pub fn blueprints(&self) -> &HashMap<IVec3, ChunkSource> {
        &self.blueprints
    }

    /// Synchronous for initial placement, deterministic captures and explicit teleports.
    pub fn update_streaming(&mut self, position: DVec3) -> Result<StreamingStats> {
        self.stream_sync(StreamSources::camera(position))
    }

    pub fn stream_sync(&mut self, sources: StreamSources) -> Result<StreamingStats> {
        self.stream(sources, false)
    }

    pub fn stream_frame(&mut self, sources: StreamSources) -> Result<StreamingStats> {
        self.stream(sources, true)
    }

    fn toggle_simulation(&mut self, coord: IVec3, desired: ChunkResidency) {
        let chunk = self.chunks.get_mut(&coord).expect("resident detail layer");
        chunk.residency = desired;
        let active = desired == ChunkResidency::ActiveSim;
        for &bid in &chunk.blocks {
            if self.arena.header(bid).archetype_id != AUTHORED {
                continue;
            }
            let bytes = self.arena.block_bytes_mut(bid);
            for (&id, &tags) in block_soa::ids(bytes).iter().zip(block_soa::tags(bytes)) {
                if tags.contains(EntityTags::PHYSICS_CAPABLE)
                    && tags.contains(EntityTags::PHYSICS_ACTIVE) != active
                {
                    if active {
                        self.entered_active_physics.push(id)
                    } else {
                        self.exited_active_physics.push(id)
                    }
                }
            }
            for tags in block_soa::tags_mut(bytes) {
                apply_residency_tags(tags, active);
            }
        }
    }

    // After migration the source cell can no longer drive physics or animation.
    // Visit just these actors, without touching the static population.
    fn update_promoted(&mut self, origin: DVec3) {
        let mut changed = Vec::new();
        for (id, _) in self.query::<PromotedActor>() {
            let loc = self.locations[id.index as usize];
            let bytes = self.arena.block_bytes(loc.block_id);
            let i = loc.row_index as usize;
            let tags = block_soa::tags(bytes)[i];
            let was_active = tags.intersects(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
            let pos = self.chunk_origin(loc.chunk_coord)
                + block_soa::transforms(bytes)[i].pos().as_dvec3();
            let active = self.config.simulation_active(pos, origin, was_active);
            let mut next = tags;
            apply_residency_tags(&mut next, active);
            if tags != next {
                changed.push((id, next));
            }
        }
        for (id, tags) in changed {
            self.set_tags(id, tags);
        }
    }

    fn spawn_count(&self, coord: IVec3, detail: bool, rows: usize) -> usize {
        let moved = self.promoted.get(&coord).map_or(0, |slots| {
            slots
                .iter()
                .filter(|&(&(layer, index), &id)| {
                    layer == detail && index < rows && self.is_alive(id)
                })
                .count()
        });
        rows - moved
    }

    fn has_room(&self, coord: IVec3, rows: usize) -> bool {
        let reclaim = self.chunks.get(&coord).map_or(0, |chunk| {
            chunk
                .blocks
                .iter()
                .filter(|&&bid| self.arena.header(bid).archetype_id == AUTHORED)
                .count()
        });
        rows.div_ceil(BLOCK_ENTITY_CAPACITY) <= self.arena.free_blocks_count() as usize + reclaim
    }

    fn stream(&mut self, sources: StreamSources, budgeted: bool) -> Result<StreamingStats> {
        use ChunkResidency::*;
        // A physics result can move an authored row in the same frame that
        // streaming retires its source cell. Transfer ownership first.
        let mut stats = StreamingStats {
            migrations_this_frame: self.migrate_dirty()?,
            ..Default::default()
        };
        self.update_promoted(sources.simulation);
        self.stream_queue.drain();
        let cfg = self.config;
        let size = f64::from(cfg.chunk_size_m);
        let mut changes = Vec::new();
        stats.unloaded_blueprints = self.stream_index.unloaded();
        self.stream_index
            .visit(&cfg, sources, |index, coord, current| {
                let center = DVec3::new(
                    (coord.x as f64 + 0.5) * size,
                    0.,
                    (coord.z as f64 + 0.5) * size,
                );
                let (desired, distance) = sources.target(center, current, &cfg);
                let toggle = current >= LoadedDormant && desired >= LoadedDormant;
                if current != desired {
                    changes.push((coord, current, desired, distance, toggle, index));
                }
            });
        if budgeted {
            // Make space, then prioritize active simulation and near full-detail cells.
            changes.sort_by(|a, b| {
                let rank = |state| match state {
                    Unloaded => 0,
                    ActiveSim => 1,
                    LoadedDormant => 2,
                    ProxyOnly => 3,
                };
                rank(a.2).cmp(&rank(b.2)).then_with(|| a.3.total_cmp(&b.3))
            });
            for &(coord, _, desired, _, toggle, _) in &changes {
                if !toggle && desired != Unloaded {
                    self.stream_queue.request(
                        coord,
                        desired >= LoadedDormant,
                        &self.blueprints[&coord],
                    )?;
                }
            }
        } else if changes.iter().any(|c| c.2 == Unloaded) {
            // A synchronous teleport may need every block from the previous area.
            changes.sort_by_key(|c| c.2 != Unloaded);
        }

        self.stream_queue.discard_unrequested();
        let start = std::time::Instant::now();
        let mut committed = 0;
        stats.deferred_transitions = changes.len() as u32;
        for (coord, current, desired, _, toggle, index) in changes {
            if budgeted
                && committed > 0
                && (committed >= cfg.max_transitions_per_frame
                    || start.elapsed().as_secs_f32() * 1000. >= cfg.commit_budget_ms)
            {
                break;
            }
            if desired == Unloaded {
                self.retire_blocks(coord, true);
                stats.chunks_unloaded_this_frame += 1;
            } else if toggle {
                self.toggle_simulation(coord, desired);
            } else {
                let detail = desired >= LoadedDormant;
                let rows = if budgeted {
                    let Some(len) = self.stream_queue.ready(coord) else {
                        continue;
                    };
                    let len = self.spawn_count(coord, detail, len);
                    // A single large cell may consume a whole frame to avoid starvation.
                    if (committed > 0
                        && stats.committed_entities as usize + len > cfg.max_spawns_per_frame)
                        || !self.has_room(coord, len)
                    {
                        continue;
                    }
                    stats.prepared_chunks += 1;
                    self.stream_queue.take(coord)?
                } else {
                    let rows = self.blueprints[&coord].read(coord, detail)?;
                    anyhow::ensure!(
                        self.has_room(coord, self.spawn_count(coord, detail, rows.len())),
                        "no space for chunk {coord:?}"
                    );
                    rows
                };
                // All data and arena capacity are guaranteed before retiring the old proxy.
                self.retire_blocks(coord, true);
                self.ensure_chunk(coord, desired).residency = desired;
                for (index, mut d) in rows.into_iter().enumerate() {
                    if self
                        .promoted
                        .get(&coord)
                        .and_then(|m| m.get(&(detail, index)))
                        .is_some_and(|&id| self.is_alive(id))
                    {
                        continue;
                    }
                    stats.committed_entities += 1;
                    d.tags.insert(EntityTags::SPATIALLY_LOADED);
                    if desired == ProxyOnly {
                        d.tags.insert(EntityTags::HLOD_PROXY);
                    }
                    apply_residency_tags(&mut d.tags, desired == ActiveSim);
                    let phys = d.tags.contains(EntityTags::PHYSICS_ACTIVE);
                    let id = self.spawn_inner(d, Some(coord))?;
                    self.locations[id.index as usize].source_row = index as u32;
                    if phys {
                        self.entered_active_physics.push(id);
                    }
                }
                if desired > current {
                    stats.chunks_loaded_this_frame += 1;
                } else {
                    stats.chunks_unloaded_this_frame += 1;
                }
            }
            self.stream_index.set(index, desired);
            stats.unloaded_blueprints += u32::from(desired == Unloaded);
            stats.unloaded_blueprints -= u32::from(current == Unloaded);
            stats.deferred_transitions -= 1;
            committed += 1;
        }

        // Gather stats
        for chunk in self.chunks.values() {
            match chunk.residency {
                ChunkResidency::ActiveSim => stats.active_chunks += 1,
                ChunkResidency::LoadedDormant => stats.dormant_chunks += 1,
                ChunkResidency::ProxyOnly => stats.proxy_chunks += 1,
                ChunkResidency::Unloaded => {}
            }
        }
        stats.total_entities = self.entity_count;
        self.last_streaming_stats = stats;
        Ok(stats)
    }

    /// Traversal in render order without decoding untouched SoA rows.
    pub fn for_each_block(&self, mut visit: impl FnMut(BlockId, DVec3, ChunkResidency, bool)) {
        for &bid in &self.persistent.blocks {
            visit(bid, DVec3::ZERO, ChunkResidency::ActiveSim, false);
        }
        for (&coord, chunk) in &self.chunks {
            let origin = self.chunk_origin(coord);
            for &bid in &chunk.blocks {
                let authored = self.arena.header(bid).archetype_id == AUTHORED;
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
            let bytes = self.arena.block_bytes(bid);
            for i in 0..block_soa::block_count(bytes) {
                let row = block_soa::read_row(bytes, i);
                let loc = self.locations[row.id.index as usize];
                let base = if loc.persistent {
                    self.persistent_positions[&row.id] - row.transform.pos().as_dvec3()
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
        let mut by_coord: HashMap<IVec3, (ChunkResidency, u32, u32)> =
            HashMap::with_capacity(self.blueprints.len().max(self.chunks.len()));
        for &coord in self.blueprints.keys() {
            by_coord.insert(coord, (ChunkResidency::Unloaded, 0, 0));
        }
        for (&coord, chunk) in &self.chunks {
            let mut ent_cnt = 0u32;
            for &bid in &chunk.blocks {
                ent_cnt += block_soa::block_count(self.arena.block_bytes(bid)) as u32;
            }
            by_coord.insert(coord, (chunk.residency, ent_cnt, chunk.blocks.len() as u32));
        }
        let mut out: Vec<(IVec3, ChunkResidency, u32, u32)> = by_coord
            .into_iter()
            .map(|(c, (r, e, b))| (c, r, e, b))
            .collect();
        out.sort_unstable_by_key(|(c, _, _, _)| (c.z, c.x));
        out
    }

    /// Count live entities stored in the Persistent Layer.
    pub fn persistent_entity_count(&self) -> u32 {
        self.persistent
            .blocks
            .iter()
            .map(|&bid| block_soa::block_count(self.arena.block_bytes(bid)) as u32)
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
            Some(c) => (self.chunks.get(&c), self.chunk_origin(c)),
            None => (Some(&self.persistent), DVec3::ZERO),
        };
        let Some(chunk) = chunk_opt else {
            return (ChunkResidency::Unloaded, 0, 0, Vec::new());
        };
        let mut total = 0u32;
        let mut rows = Vec::with_capacity(max_items.min(256));
        for &bid in &chunk.blocks {
            let bytes = self.arena.block_bytes(bid);
            let n = block_soa::block_count(bytes);
            total += n as u32;
            if rows.len() < max_items {
                for r in 0..n {
                    if rows.len() >= max_items {
                        break;
                    }
                    let row = block_soa::read_row(bytes, r);
                    let wpos = self
                        .persistent_positions
                        .get(&row.id)
                        .copied()
                        .unwrap_or_else(|| origin + row.transform.pos().as_dvec3());
                    let name = self
                        .names
                        .get(&row.id)
                        .cloned()
                        .unwrap_or_else(|| format!("Entity#{}", row.id.index));
                    rows.push((row, wpos, name));
                }
            }
        }
        (chunk.residency, chunk.blocks.len() as u32, total, rows)
    }

    pub fn world_mat4(&self, id: EntityId) -> Option<Mat4> {
        let pos = self.world_position(id)?;
        let row = self.get_row(id)?;
        Some(Mat4::from_scale_rotation_translation(
            row.transform.scl(),
            row.transform.rot(),
            pos.as_vec3(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_migration_and_zero_fragmentation_unload() {
        let mut world = World::new(StreamingConfig::default(), 4).unwrap();
        let initial_free = world.arena.free_blocks_count();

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
        world.scene_graph.attach(torch, hero);

        assert_eq!(
            world.locations[hero.index as usize].chunk_coord,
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
            world.arena.used_blocks_count(),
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
            world.locations[hero.index as usize].chunk_coord,
            IVec3::new(1, 0, 0)
        );
        assert_eq!(
            world.locations[torch.index as usize].chunk_coord,
            IVec3::new(1, 0, 0)
        );
        assert!((world.world_position(hero).unwrap().x - cross_x).abs() < 1e-4);
        assert_eq!(world.scene_graph.parent(torch), Some(hero));

        // Unloading both chunks returns ALL 64 KiB blocks back to arena free-list!
        world.unload_chunk(IVec3::new(0, 0, 0));
        world.unload_chunk(IVec3::new(1, 0, 0));
        assert_eq!(world.arena.free_blocks_count(), initial_free);
    }

    #[test]
    fn sync_streaming_separates_simulation_and_view() {
        let mut w = World::new(StreamingConfig::default(), 1).unwrap();
        w.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::ZERO,
            detail_entities: vec![EntitySpawnDesc::default()],
            proxy_entities: vec![],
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
        w.scene_graph.attach(live, parent);
        w.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::ZERO,
            detail_entities: vec![EntitySpawnDesc::default()],
            proxy_entities: vec![EntitySpawnDesc::default()],
        });
        for (distance, count) in [(0., 3), (1000., 3), (2500., 2), (0., 3)] {
            let stats = w.update_streaming(DVec3::X * distance).unwrap();
            assert_eq!(stats.total_entities, count);
            assert!(w.is_alive(live));
            assert_eq!(w.scene_graph.parent(live), Some(parent));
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
            coord: IVec3::ZERO,
            proxy_entities: vec![EntitySpawnDesc::default()],
            detail_entities: vec![EntitySpawnDesc::default(); 2],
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
            assert_eq!(w.arena.free_blocks_count(), 0);
        }
        Ok(())
    }

    #[test]
    fn insufficient_space_preserves_resident_proxy() {
        let mut w = World::new(StreamingConfig::default(), 1).unwrap();
        w.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::ZERO,
            proxy_entities: vec![EntitySpawnDesc::default()],
            detail_entities: vec![EntitySpawnDesc::default(); 16 * BLOCK_ENTITY_CAPACITY + 1],
        });
        w.update_streaming(DVec3::X * 1000.).unwrap();
        assert!(w.update_streaming(DVec3::ZERO).is_err());
        assert_eq!(w.chunks[&IVec3::ZERO].residency, ChunkResidency::ProxyOnly);
        assert_eq!(w.arena.used_blocks_count(), 1);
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
}
