//! Spatial migration. Leaving an authored cell promotes component rows once;
//! subsequent migrations only relocate the spatial row.
use super::*;

// Include runtime-only chunks. The streaming index covers authored cells only.
#[derive(Default)]
pub(super) struct ResidentCounts {
    pub(super) activated: u32,
    pub(super) loaded: u32,
}

impl ResidentCounts {
    fn transition(&mut self, prev: ChunkResidency, next: ChunkResidency) {
        use ChunkResidency::{Activated, Loaded};
        self.activated =
            self.activated - u32::from(prev == Activated) + u32::from(next == Activated);
        self.loaded = self.loaded - u32::from(prev == Loaded) + u32::from(next == Loaded);
    }
}

pub(super) struct SpatialStore {
    pub(super) arena: WorldMemoryArena,
    pub(super) chunks: HashMap<IVec3, SpatialChunk>,
    pub(super) counts: ResidentCounts,
    pub(super) persistent: SpatialChunk,
    pub(super) persistent_positions: HashMap<EntityId, DVec3>,
    pub(super) migration_dirty: HashSet<EntityId>,
    next_chunk_slot: u32,
}
impl SpatialStore {
    pub(super) fn new(arena_mib: u32) -> Result<Self> {
        Ok(Self {
            arena: WorldMemoryArena::with_megabytes(arena_mib)?,
            chunks: HashMap::new(),
            counts: ResidentCounts::default(),
            persistent: SpatialChunk::new(
                IVec3::ZERO,
                PERSISTENT_CHUNK_SLOT,
                ChunkResidency::Activated,
            ),
            migration_dirty: HashSet::new(),
            persistent_positions: HashMap::new(),
            next_chunk_slot: 1,
        })
    }
    pub(super) fn take_chunk(&mut self, coord: IVec3) -> SpatialChunk {
        let chunk = self.chunks.remove(&coord).unwrap();
        self.counts
            .transition(chunk.residency, ChunkResidency::Unloaded);
        chunk
    }

    pub(super) fn set_residency(
        &mut self,
        coord: IVec3,
        desired: ChunkResidency,
    ) -> (ChunkResidency, &mut SpatialChunk) {
        let chunk = self.chunks.entry(coord).or_insert_with(|| {
            let slot = self.next_chunk_slot;
            self.next_chunk_slot += 1;
            SpatialChunk::new(coord, slot, ChunkResidency::Unloaded)
        });
        let prev = std::mem::replace(&mut chunk.residency, desired);
        self.counts.transition(prev, desired);
        (prev, chunk)
    }
}

impl World {
    pub(super) fn insert_into_chunk_blocks(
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

    pub(super) fn insert_spatial_row(
        &mut self,
        coord: IVec3,
        row: EntityRowData,
        owner: u32,
    ) -> Result<(BlockId, u16)> {
        use std::collections::hash_map::Entry;
        match self.spatial.chunks.entry(coord) {
            Entry::Occupied(mut entry) => {
                Self::insert_into_chunk_blocks(&mut self.spatial.arena, entry.get_mut(), row, owner)
            }
            Entry::Vacant(entry) => {
                let initial = if self.partition.blueprints.contains_key(&coord) {
                    ChunkResidency::Unloaded
                } else {
                    ChunkResidency::Activated
                };
                let mut chunk = SpatialChunk::new(coord, self.spatial.next_chunk_slot, initial);
                // Do not publish a phantom cell when the arena is exhausted.
                let location = Self::insert_into_chunk_blocks(
                    &mut self.spatial.arena,
                    &mut chunk,
                    row,
                    owner,
                )?;
                self.spatial.next_chunk_slot += 1;
                self.spatial
                    .counts
                    .transition(ChunkResidency::Unloaded, initial);
                entry.insert(chunk);
                Ok(location)
            }
        }
    }

    pub(super) fn release_empty_block(&mut self, loc: EntityLocation) {
        if self.spatial.arena.header(loc.block_id).count != 0 {
            return;
        }
        if loc.is_persistent() {
            self.spatial
                .persistent
                .blocks
                .retain(|id| *id != loc.block_id);
        } else if let Some(chunk) = self.spatial.chunks.get_mut(&loc.chunk_coord()) {
            chunk.blocks.retain(|id| *id != loc.block_id);
            if chunk.blocks.is_empty()
                && (chunk.residency == ChunkResidency::Unloaded
                    || !self.partition.blueprints.contains_key(&loc.chunk_coord()))
            {
                self.spatial.take_chunk(loc.chunk_coord());
            }
        }
        self.spatial.arena.free_block(loc.block_id);
    }

    /// Only transforms written since the previous migration barrier can have crossed a boundary.
    pub fn collect_migrations(&self) -> Vec<MigrationRequest> {
        let mut requests = Vec::new();
        let size = self.config.chunk_size_m;
        let h = self.config.migration_hysteresis_m;
        for &entity in &self.spatial.migration_dirty {
            let Some(&loc) = self.registry.location(entity) else {
                continue;
            };
            let row = block_soa::read_row(
                self.spatial.arena.block_bytes(loc.block_id),
                loc.row_index as usize,
            );
            if !row.tags.contains(EntityTags::MOVABLE) {
                continue;
            }
            let p = row.transform.pos();
            if p.x >= -h
                && p.x < size + h
                && p.z >= -h
                && p.z < size + h
                && self
                    .config
                    .chunk_height_m
                    .is_none_or(|height| p.y >= -h && p.y < height + h)
            {
                continue;
            }
            let from_chunk = loc.chunk_coord();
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
        self.spatial.migration_dirty.clear();
        Ok(moved)
    }

    /// Execute deferred cross-chunk migrations atomically in a GT sync point:
    /// 1) Read source SoA row, 2) Write into destination chunk's 64 KiB block with updated local pos,
    /// 3) Update `EntityLocationTable`, 4) Swap-remove source block (zero holes!),
    /// 5) Return empty source blocks if needed. All external `EntityId` handles stay 100% valid.
    pub fn flush_migrations(&mut self, requests: &[MigrationRequest]) -> Result<u32> {
        let mut migrated = 0u32;
        for req in requests {
            let Some(&src_loc) = self.registry.location(req.entity) else {
                continue;
            };
            if src_loc.is_persistent() || src_loc.chunk_coord() != req.from_chunk {
                continue;
            }

            let mut row = block_soa::read_row(
                self.spatial.arena.block_bytes(src_loc.block_id),
                src_loc.row_index as usize,
            );
            row.transform.position = req.new_local_pos.to_array();

            let (dst_bid, dst_row) = self.insert_spatial_row(req.to_chunk, row, 0)?;

            if src_loc.is_authored() {
                // Clear `authored` BEFORE `insert_component` so the one promotion transition
                // relocates the optional ECS columns out of the source cell's page.
                self.registry.locations[req.entity.index as usize].set_authored(false);
                let slot = (
                    Layer::from_source(src_loc.source_layer()),
                    src_loc.source_row() as usize,
                );
                self.partition
                    .promoted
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
                self.spatial.arena.block_bytes_mut(src_loc.block_id),
                src_loc.row_index as usize,
            );
            if let Some(tail_id) = moved_tail {
                self.registry.locations[tail_id.index as usize].row_index = src_loc.row_index;
            }

            self.release_empty_block(src_loc);
            // Update migrated entity's indirection entry
            let loc = &mut self.registry.locations[req.entity.index as usize];
            loc.set_chunk_coord(req.to_chunk);
            loc.block_id = dst_bid;
            loc.row_index = dst_row;
            migrated += 1;
        }
        self.last_streaming_stats.migrations_this_frame = migrated;
        Ok(migrated)
    }
}
