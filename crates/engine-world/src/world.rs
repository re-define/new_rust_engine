use crate::block_soa::{self, BLOCK_ENTITY_CAPACITY, EntityRowData};
use crate::light::LightComponent;
use crate::scene_graph::{Prefab, PrefabNode, SceneGraph};
use crate::streaming::{ChunkBlueprint, ChunkResidency, StreamingConfig, StreamingStats};
use anyhow::Result;
use engine_core::{
    AssetId, BlockId, EntityId, EntityTags, Transform, UntypedAssetRef, WorldMemoryArena,
};
use glam::{DVec3, IVec3, Mat4, Quat, Vec3};
use std::collections::HashMap;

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
#[derive(Clone, Debug)]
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
    pub tint: [f32; 4],
    pub extra_assets: Vec<UntypedAssetRef>,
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
            tint: [1.0, 1.0, 1.0, 1.0],
            extra_assets: Vec::new(),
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

/// Chunk-partitioned open World backed by a pre-allocated 64 KiB `WorldMemoryArena`.
pub struct World {
    pub config: StreamingConfig,
    pub arena: WorldMemoryArena,
    pub chunks: HashMap<IVec3, SpatialChunk>,
    pub persistent: SpatialChunk,
    pub blueprints: HashMap<IVec3, ChunkBlueprint>,
    pub locations: Vec<EntityLocation>,
    free_entity_indices: Vec<u32>,
    next_chunk_slot: u32,
    pub scene_graph: SceneGraph,
    pub names: HashMap<EntityId, String>,
    pub lights: HashMap<EntityId, LightComponent>,
    pub extra_assets: HashMap<EntityId, Vec<UntypedAssetRef>>,
    pub last_streaming_stats: StreamingStats,
    /// Entities that entered `ActiveSim` with `PHYSICS_CAPABLE` since last drain (consumed by Runtime -> PhysicsThread).
    entered_active_physics: Vec<EntityId>,
    /// Entities that left `ActiveSim` or unloaded since last drain (consumed by Runtime -> PhysicsThread).
    exited_active_physics: Vec<EntityId>,
}

impl World {
    pub fn new(config: StreamingConfig, arena_mib: u32) -> Result<Self> {
        Ok(Self {
            config,
            arena: WorldMemoryArena::with_megabytes(arena_mib)?,
            chunks: HashMap::new(),
            persistent: SpatialChunk::new(IVec3::ZERO, PERSISTENT_CHUNK_SLOT, ChunkResidency::ActiveSim),
            blueprints: HashMap::new(),
            locations: Vec::with_capacity(4096),
            free_entity_indices: Vec::new(),
            next_chunk_slot: 1,
            scene_graph: SceneGraph::default(),
            names: HashMap::new(),
            lights: HashMap::new(),
            extra_assets: HashMap::new(),
            last_streaming_stats: StreamingStats::default(),
            entered_active_physics: Vec::new(),
            exited_active_physics: Vec::new(),
        })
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
        let s = f64::from(self.config.chunk_size_m);
        IVec3::new(
            (world_pos.x / s).floor() as i32,
            0, // 2D horizontal world partition grid (X, Z)
            (world_pos.z / s).floor() as i32,
        )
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

    fn ensure_chunk(&mut self, coord: IVec3, default_residency: ChunkResidency) -> &mut SpatialChunk {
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
    ) -> Result<(BlockId, u16)> {
        // Find a block with spare capacity, or borrow a fresh 64 KiB block in O(1)
        for &bid in &chunk.blocks {
            let bytes = arena.block_bytes_mut(bid);
            if let Some(ridx) = block_soa::push_row(bytes, row) {
                return Ok((bid, ridx));
            }
        }
        let bid = arena
            .alloc_block(chunk.slot_id, 0, BLOCK_ENTITY_CAPACITY as u16)
            .ok_or_else(|| anyhow::anyhow!("WorldMemoryArena exhausted (all 64 KiB blocks in use)"))?;
        chunk.blocks.push(bid);
        let ridx = block_soa::push_row(arena.block_bytes_mut(bid), row)
            .expect("fresh 64 KiB block has capacity");
        Ok((bid, ridx))
    }

    /// Spawn an entity into its owning spatial chunk (or Persistent Layer if `PERSISTENT`/`LIGHT_INFINITE`).
    pub fn spawn(&mut self, mut desc: EntitySpawnDesc) -> Result<EntityId> {
        if let Some(ref light) = desc.light {
            desc.tags.insert(EntityTags::LIGHT);
            if light.kind.is_infinite() {
                desc.tags.insert(EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT);
            }
        }

        let id = self.alloc_entity_id();
        let is_persistent = desc.tags.contains(EntityTags::PERSISTENT)
            || !desc.tags.contains(EntityTags::SPATIALLY_LOADED);

        let (chunk_coord, local_pos, bid, ridx) = if is_persistent {
            let local_pos = desc.world_position.as_vec3();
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
            let (bid, ridx) = Self::insert_into_chunk_blocks(&mut self.arena, &mut self.persistent, row)?;
            (IVec3::ZERO, local_pos, bid, ridx)
        } else {
            let coord = self.chunk_coord_for_pos(desc.world_position);
            let origin = self.chunk_origin(coord);
            let local_pos = (desc.world_position - origin).as_vec3();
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
            let next_slot = &mut self.next_chunk_slot;
            let chunk = self.chunks.entry(coord).or_insert_with(|| {
                let s = *next_slot;
                *next_slot += 1;
                SpatialChunk::new(coord, s, ChunkResidency::ActiveSim)
            });
            let (bid, ridx) = Self::insert_into_chunk_blocks(&mut self.arena, chunk, row)?;
            (coord, local_pos, bid, ridx)
        };
        let _ = local_pos;

        let loc = &mut self.locations[id.index as usize];
        loc.alive = true;
        loc.persistent = is_persistent;
        loc.chunk_coord = chunk_coord;
        loc.block_id = bid;
        loc.row_index = ridx;

        if !desc.name.is_empty() {
            self.names.insert(id, desc.name);
        }
        if let Some(light) = desc.light {
            self.lights.insert(id, light);
        }
        if !desc.extra_assets.is_empty() {
            self.extra_assets.insert(id, desc.extra_assets);
        }
        Ok(id)
    }

    /// Instantiate a UE6-style compositional `Prefab` hierarchy into the World.
    pub fn spawn_prefab(&mut self, prefab: &Prefab, root_world_pos: DVec3, root_rot: Quat) -> Result<EntityId> {
        self.spawn_prefab_node(&prefab.root, None, root_world_pos, root_rot)
    }

    fn spawn_prefab_node(
        &mut self,
        node: &PrefabNode,
        parent: Option<EntityId>,
        parent_pos: DVec3,
        parent_rot: Quat,
    ) -> Result<EntityId> {
        let world_pos = parent_pos + (parent_rot * node.local_transform.pos()).as_dvec3();
        let world_rot = (parent_rot * node.local_transform.rot()).normalize();
        let id = self.spawn(EntitySpawnDesc {
            name: node.name.clone(),
            world_position: world_pos,
            rotation: world_rot,
            scale: node.local_transform.scl(),
            bounds_radius: 1.5,
            tags: node.tags,
            mesh: node.mesh,
            material: node.material,
            skeleton: node.skeleton,
            physics_proxy: node.physics_proxy,
            tint: node.tint,
            extra_assets: Vec::new(),
            light: node.light,
        })?;
        if let Some(p) = parent {
            self.scene_graph.attach(id, p);
        }
        for child in &node.children {
            self.spawn_prefab_node(child, Some(id), world_pos, world_rot)?;
        }
        Ok(id)
    }

    pub fn despawn(&mut self, id: EntityId) {
        if !self.is_alive(id) {
            return;
        }
        let loc = self.locations[id.index as usize];
        let moved = block_soa::swap_remove_row(
            self.arena.block_bytes_mut(loc.block_id),
            loc.row_index as usize,
        );
        if let Some(moved_id) = moved {
            self.locations[moved_id.index as usize].row_index = loc.row_index;
        }
        let entry = &mut self.locations[id.index as usize];
        entry.alive = false;
        entry.generation = entry.generation.wrapping_add(1).max(1);
        entry.block_id = BlockId::INVALID;
        self.free_entity_indices.push(id.index);

        self.scene_graph.remove_entity(id);
        self.names.remove(&id);
        self.lights.remove(&id);
        self.extra_assets.remove(&id);
    }

    pub fn world_position(&self, id: EntityId) -> Option<DVec3> {
        if !self.is_alive(id) {
            return None;
        }
        let loc = self.locations[id.index as usize];
        let row = block_soa::read_row(self.arena.block_bytes(loc.block_id), loc.row_index as usize);
        let origin = if loc.persistent {
            DVec3::ZERO
        } else {
            self.chunk_origin(loc.chunk_coord)
        };
        Some(origin + row.transform.pos().as_dvec3())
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
        let tags = block_soa::tags_mut(self.arena.block_bytes_mut(loc.block_id));
        if let Some(t) = tags.get_mut(loc.row_index as usize) {
            if active {
                if t.contains(EntityTags::PHYSICS_CAPABLE) {
                    t.insert(EntityTags::PHYSICS_ACTIVE);
                }
                if t.contains(EntityTags::HAS_SKELETON) {
                    t.insert(EntityTags::UAF_ACTIVE);
                }
            } else {
                t.remove(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
            }
        }
    }

    pub fn set_world_transform(&mut self, id: EntityId, world_pos: DVec3, rot: Quat, scale: Option<Vec3>) {
        if !self.is_alive(id) {
            return;
        }
        let loc = self.locations[id.index as usize];
        let origin = if loc.persistent {
            DVec3::ZERO
        } else {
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
        cols[loc.row_index as usize] = tags;
    }

    /// Scan all `MOVABLE` spatially-loaded entities and collect cross-chunk migration requests
    /// using `migration_hysteresis_m` margin to prevent boundary oscillation.
    pub fn collect_migrations(&self) -> Vec<MigrationRequest> {
        let mut reqs = Vec::new();
        let size = self.config.chunk_size_m;
        let margin = self.config.migration_hysteresis_m;

        for (&coord, chunk) in &self.chunks {
            let origin = self.chunk_origin(coord);
            for &bid in &chunk.blocks {
                let bytes = self.arena.block_bytes(bid);
                let ids = block_soa::ids(bytes);
                let tags = block_soa::tags(bytes);
                let xfs = block_soa::transforms(bytes);
                for i in 0..ids.len() {
                    if !tags[i].contains(EntityTags::MOVABLE) {
                        continue;
                    }
                    let p = xfs[i].pos();
                    if p.x < -margin || p.x >= size + margin || p.z < -margin || p.z >= size + margin {
                        let world_pos = origin + p.as_dvec3();
                        let new_coord = self.chunk_coord_for_pos(world_pos);
                        if new_coord != coord {
                            let new_local = (world_pos - self.chunk_origin(new_coord)).as_vec3();
                            reqs.push(MigrationRequest {
                                entity: ids[i],
                                from_chunk: coord,
                                to_chunk: new_coord,
                                new_local_pos: new_local,
                            });
                        }
                    }
                }
            }
        }
        reqs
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

            // Ensure destination chunk exists (activate if a movable entity enters it!)
            let next_slot = &mut self.next_chunk_slot;
            let dst_chunk = self.chunks.entry(req.to_chunk).or_insert_with(|| {
                let s = *next_slot;
                *next_slot += 1;
                SpatialChunk::new(req.to_chunk, s, ChunkResidency::ActiveSim)
            });
            let (dst_bid, dst_row) =
                Self::insert_into_chunk_blocks(&mut self.arena, dst_chunk, row)?;

            // Swap-remove from source 64 KiB block
            let moved_tail = block_soa::swap_remove_row(
                self.arena.block_bytes_mut(src_loc.block_id),
                src_loc.row_index as usize,
            );
            if let Some(tail_id) = moved_tail {
                self.locations[tail_id.index as usize].row_index = src_loc.row_index;
            }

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

    /// O(1) unload of a spatial chunk: clears non-movable chunk entities and returns all
    /// its 64 KiB `BlockId`s directly back to `WorldMemoryArena`'s free-list with zero heap fragmentation.
    pub fn unload_chunk(&mut self, coord: IVec3) {
        let Some(chunk) = self.chunks.remove(&coord) else {
            return;
        };
        let mut to_recycle = Vec::new();
        for &bid in &chunk.blocks {
            let bytes = self.arena.block_bytes(bid);
            let n = block_soa::block_count(bytes);
            let ids: Vec<(EntityId, EntityTags)> = (0..n)
                .map(|r| {
                    let row = block_soa::read_row(bytes, r);
                    (row.id, row.tags)
                })
                .collect();
            for (id, tags) in ids {
                if self.is_alive(id) {
                    if tags.contains(EntityTags::PHYSICS_ACTIVE)
                        || tags.contains(EntityTags::PHYSICS_CAPABLE)
                    {
                        self.exited_active_physics.push(id);
                    }
                    let loc = &mut self.locations[id.index as usize];
                    loc.alive = false;
                    loc.generation = loc.generation.wrapping_add(1).max(1);
                    loc.block_id = BlockId::INVALID;
                    self.free_entity_indices.push(id.index);
                    self.scene_graph.remove_entity(id);
                    self.names.remove(&id);
                    self.lights.remove(&id);
                    self.extra_assets.remove(&id);
                }
            }
            to_recycle.push(bid);
        }
        self.arena.free_blocks(&to_recycle);
    }

    /// Register a cooked `ChunkBlueprint` for automatic 4-state distance-ring streaming.
    pub fn register_chunk_blueprint(&mut self, bp: ChunkBlueprint) {
        self.blueprints.insert(bp.coord, bp);
    }

    /// Evaluate streaming rings around `streaming_source` (camera/player) and transition chunks
    /// across `Unloaded <-> ProxyOnly <-> LoadedDormant <-> ActiveSim`.
    pub fn update_streaming(&mut self, streaming_source: DVec3) -> Result<StreamingStats> {
        let mut stats = StreamingStats::default();
        let coords: Vec<IVec3> = self.blueprints.keys().copied().collect();
        let half = f64::from(self.config.chunk_size_m) * 0.5;

        for coord in coords {
            let center = self.chunk_origin(coord) + DVec3::new(half, 0.0, half);
            let dist = ((center.x - streaming_source.x).powi(2)
                + (center.z - streaming_source.z).powi(2))
            .sqrt() as f32;

            let current = self
                .chunks
                .get(&coord)
                .map(|c| c.residency)
                .unwrap_or(ChunkResidency::Unloaded);

            // Apply ring hysteresis on downgrades to prevent boundary oscillation/pop-in flicker
            let h = self.config.ring_hysteresis_m;
            let active_lim = if current >= ChunkResidency::ActiveSim {
                self.config.active_radius_m + h
            } else {
                self.config.active_radius_m
            };
            let prefetch_lim = if current >= ChunkResidency::LoadedDormant {
                self.config.prefetch_radius_m + h
            } else {
                self.config.prefetch_radius_m
            };
            let proxy_lim = if current >= ChunkResidency::ProxyOnly {
                self.config.proxy_radius_m + h
            } else {
                self.config.proxy_radius_m
            };

            let desired = if dist <= active_lim {
                ChunkResidency::ActiveSim
            } else if dist <= prefetch_lim {
                ChunkResidency::LoadedDormant
            } else if dist <= proxy_lim {
                ChunkResidency::ProxyOnly
            } else {
                ChunkResidency::Unloaded
            };

            if current != desired {
                match (current, desired) {
                    (_, ChunkResidency::Unloaded) => {
                        self.unload_chunk(coord);
                        stats.chunks_unloaded_this_frame += 1;
                    }
                    (ChunkResidency::Unloaded, ChunkResidency::ProxyOnly) => {
                        let bp = self.blueprints[&coord].clone();
                        self.ensure_chunk(coord, ChunkResidency::ProxyOnly).residency =
                            ChunkResidency::ProxyOnly;
                        for mut d in bp.proxy_entities {
                            d.tags.insert(EntityTags::HLOD_PROXY | EntityTags::SPATIALLY_LOADED);
                            d.tags.remove(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
                            self.spawn(d)?;
                        }
                        stats.chunks_loaded_this_frame += 1;
                    }
                    (
                        ChunkResidency::Unloaded | ChunkResidency::ProxyOnly,
                        ChunkResidency::LoadedDormant | ChunkResidency::ActiveSim,
                    ) => {
                        // Replace proxy-only entities with full chunk blueprint entities
                        self.unload_chunk(coord);
                        let bp = self.blueprints[&coord].clone();
                        self.ensure_chunk(coord, desired).residency = desired;
                        let activate = desired == ChunkResidency::ActiveSim;
                        for mut d in bp.detail_entities {
                            d.tags.insert(EntityTags::SPATIALLY_LOADED);
                            let phys_act = activate && d.tags.contains(EntityTags::PHYSICS_CAPABLE);
                            if phys_act {
                                d.tags.insert(EntityTags::PHYSICS_ACTIVE);
                            } else {
                                d.tags.remove(EntityTags::PHYSICS_ACTIVE);
                            }
                            if activate && d.tags.contains(EntityTags::HAS_SKELETON) {
                                d.tags.insert(EntityTags::UAF_ACTIVE);
                            } else {
                                d.tags.remove(EntityTags::UAF_ACTIVE);
                            }
                            let eid = self.spawn(d)?;
                            if phys_act {
                                self.entered_active_physics.push(eid);
                            }
                        }
                        stats.chunks_loaded_this_frame += 1;
                    }
                    (ChunkResidency::LoadedDormant, ChunkResidency::ActiveSim) => {
                        if let Some(chunk) = self.chunks.get_mut(&coord) {
                            chunk.residency = ChunkResidency::ActiveSim;
                            for &bid in &chunk.blocks {
                                let bytes = self.arena.block_bytes_mut(bid);
                                let n = block_soa::block_count(bytes);
                                for r in 0..n {
                                    let row = block_soa::read_row(bytes, r);
                                    if row.tags.contains(EntityTags::PHYSICS_CAPABLE) {
                                        self.entered_active_physics.push(row.id);
                                    }
                                }
                                let tags = block_soa::tags_mut(bytes);
                                for t in tags {
                                    if t.contains(EntityTags::PHYSICS_CAPABLE) {
                                        t.insert(EntityTags::PHYSICS_ACTIVE);
                                    }
                                    if t.contains(EntityTags::HAS_SKELETON) {
                                        t.insert(EntityTags::UAF_ACTIVE);
                                    }
                                }
                            }
                        }
                    }
                    (ChunkResidency::ActiveSim, ChunkResidency::LoadedDormant) => {
                        if let Some(chunk) = self.chunks.get_mut(&coord) {
                            chunk.residency = ChunkResidency::LoadedDormant;
                            for &bid in &chunk.blocks {
                                let bytes = self.arena.block_bytes_mut(bid);
                                let n = block_soa::block_count(bytes);
                                for r in 0..n {
                                    let row = block_soa::read_row(bytes, r);
                                    if row.tags.contains(EntityTags::PHYSICS_ACTIVE)
                                        || row.tags.contains(EntityTags::PHYSICS_CAPABLE)
                                    {
                                        self.exited_active_physics.push(row.id);
                                    }
                                }
                                let tags = block_soa::tags_mut(bytes);
                                for t in tags {
                                    t.remove(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
                                }
                            }
                        }
                    }
                    (
                        ChunkResidency::ActiveSim | ChunkResidency::LoadedDormant,
                        ChunkResidency::ProxyOnly,
                    ) => {
                        // Demote back to far HLOD proxy
                        self.unload_chunk(coord);
                        let bp = self.blueprints[&coord].clone();
                        self.ensure_chunk(coord, ChunkResidency::ProxyOnly).residency =
                            ChunkResidency::ProxyOnly;
                        for mut d in bp.proxy_entities {
                            d.tags.insert(EntityTags::HLOD_PROXY | EntityTags::SPATIALLY_LOADED);
                            self.spawn(d)?;
                        }
                        stats.chunks_unloaded_this_frame += 1;
                    }
                    _ => {}
                }
            }
        }

        // Gather stats
        for chunk in self.chunks.values() {
            match chunk.residency {
                ChunkResidency::ActiveSim => stats.active_chunks += 1,
                ChunkResidency::LoadedDormant => stats.dormant_chunks += 1,
                ChunkResidency::ProxyOnly => stats.proxy_chunks += 1,
                ChunkResidency::Unloaded => {}
            }
            for &bid in &chunk.blocks {
                stats.total_entities += block_soa::block_count(self.arena.block_bytes(bid)) as u32;
            }
        }
        for &bid in &self.persistent.blocks {
            stats.total_entities += block_soa::block_count(self.arena.block_bytes(bid)) as u32;
        }
        stats.unloaded_blueprints = self
            .blueprints
            .len()
            .saturating_sub(self.chunks.len()) as u32;
        stats.migrations_this_frame = self.last_streaming_stats.migrations_this_frame;
        self.last_streaming_stats = stats;
        Ok(stats)
    }

    /// Iterate all live entities across Persistent Layer and all resident Spatial Chunks.
    pub fn for_each_entity(
        &self,
        mut f: impl FnMut(IVec3, DVec3, ChunkResidency, EntityRowData),
    ) {
        for &bid in &self.persistent.blocks {
            let bytes = self.arena.block_bytes(bid);
            let n = block_soa::block_count(bytes);
            for row in 0..n {
                f(
                    IVec3::ZERO,
                    DVec3::ZERO,
                    ChunkResidency::ActiveSim,
                    block_soa::read_row(bytes, row),
                );
            }
        }
        for (&coord, chunk) in &self.chunks {
            let origin = self.chunk_origin(coord);
            for &bid in &chunk.blocks {
                let bytes = self.arena.block_bytes(bid);
                let n = block_soa::block_count(bytes);
                for row in 0..n {
                    f(coord, origin, chunk.residency, block_soa::read_row(bytes, row));
                }
            }
        }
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
    ) -> (ChunkResidency, u32, u32, Vec<(EntityRowData, DVec3, String)>) {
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
                    let wpos = origin + row.transform.pos().as_dvec3();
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

        assert_eq!(world.locations[hero.index as usize].chunk_coord, IVec3::new(0, 0, 0));

        // Move hero + torch across the chunk boundary beyond migration hysteresis into chunk (1,0)
        let cross_x = f64::from(world.config.chunk_size_m + world.config.migration_hysteresis_m + 2.0);
        world.set_world_transform(hero, DVec3::new(cross_x, 0.0, 10.0), Quat::IDENTITY, None);
        world.set_world_transform(torch, DVec3::new(cross_x + 0.5, 1.5, 10.0), Quat::IDENTITY, None);

        let reqs = world.collect_migrations();
        assert_eq!(reqs.len(), 2);
        let moved = world.flush_migrations(&reqs).unwrap();
        assert_eq!(moved, 2);

        // Handles remain 100% valid, positions accurate, SceneGraph intact!
        assert_eq!(world.locations[hero.index as usize].chunk_coord, IVec3::new(1, 0, 0));
        assert_eq!(world.locations[torch.index as usize].chunk_coord, IVec3::new(1, 0, 0));
        assert!((world.world_position(hero).unwrap().x - cross_x).abs() < 1e-4);
        assert_eq!(world.scene_graph.parent(torch), Some(hero));

        // Unloading both chunks returns ALL 64 KiB blocks back to arena free-list!
        world.unload_chunk(IVec3::new(0, 0, 0));
        world.unload_chunk(IVec3::new(1, 0, 0));
        assert_eq!(world.arena.free_blocks_count(), initial_free);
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
            if row.tags.contains(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE) {
                found_active = true;
            }
        });
        assert!(found_active);

        // 4. Camera moves far beyond proxy_radius_m -> Unloaded, blocks returned
        let far_x = center.x - f64::from(cfg.proxy_radius_m + cfg.ring_hysteresis_m + 200.0);
        let s3 = world.update_streaming(DVec3::new(far_x, 0.0, 0.0)).unwrap();
        assert_eq!(s3.active_chunks, 0);
        assert_eq!(s3.dormant_chunks, 0);
        assert_eq!(s3.proxy_chunks, 0);
    }
}
