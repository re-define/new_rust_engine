//! Spatial migration. Leaving an authored cell promotes component rows once;
//! subsequent migrations only relocate the spatial row.
use super::*;

mod dirty;
mod exchange;
mod slots;
use dirty::DirtyRows;

pub(super) enum Recovery {
    NoSpace,
    Archived,
    Defer,
}

#[derive(Default)]
struct RuntimeTails {
    source: Option<BlockId>,
    destination: Option<BlockId>,
}

// Open runtime tails only. The exact coordinate check makes collisions
// misses. No slot survives a migration batch or a multi-cell exchange.
const TAIL_SLOTS: usize = 32;

#[derive(Default)]
struct BatchTails([Option<(IVec3, BlockId)>; TAIL_SLOTS]);

impl BatchTails {
    fn slot(coord: IVec3) -> usize {
        let key = coord.x ^ coord.y.wrapping_mul(7) ^ coord.z.wrapping_mul(13);
        key as usize % TAIL_SLOTS
    }

    fn get(&self, coord: IVec3) -> Option<BlockId> {
        self.0[Self::slot(coord)]
            .filter(|(c, _)| *c == coord)
            .map(|(_, id)| id)
    }

    fn put(&mut self, coord: IVec3, block: Option<BlockId>) {
        self.0[Self::slot(coord)] = block.map(|id| (coord, id));
    }
}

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
    pub(super) migration_dirty: DirtyRows,
    requests: Vec<MigrationRequest>,
    vacant: slots::Vacancies,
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
            migration_dirty: DirtyRows::default(),
            requests: Vec::new(),
            persistent_positions: HashMap::new(),
            vacant: slots::Vacancies::default(),
        })
    }
    pub(super) fn take_chunk(&mut self, coord: IVec3) -> SpatialChunk {
        let chunk = self.chunks.remove(&coord).unwrap();
        self.counts
            .transition(chunk.residency, ChunkResidency::Unloaded);
        chunk
    }

    pub(super) fn retire_chunk(&mut self, mut chunk: SpatialChunk) {
        if chunk.blocks.is_empty() {
            self.vacant.release(chunk);
        } else {
            // A blueprint replacement must not free a live runtime owner's slot.
            chunk.residency = ChunkResidency::Unloaded;
            self.chunks.insert(chunk.coord, chunk);
        }
    }

    pub(super) fn set_residency(
        &mut self,
        coord: IVec3,
        desired: ChunkResidency,
    ) -> (ChunkResidency, &mut SpatialChunk) {
        let chunk = self
            .chunks
            .entry(coord)
            .or_insert_with(|| self.vacant.acquire(coord, ChunkResidency::Unloaded));
        let prev = std::mem::replace(&mut chunk.residency, desired);
        self.counts.transition(prev, desired);
        (prev, chunk)
    }
}

impl SpatialChunk {
    pub(super) fn runtime_tail(&self, arena: &WorldMemoryArena) -> Option<BlockId> {
        self.blocks
            .iter()
            .rev()
            .copied()
            .find(|&bid| arena.header(bid).archetype_id == 0)
    }
}

impl MigrationRequest {
    fn valid_destination(&self) -> bool {
        EntityLocation::supports_chunk(self.to_chunk) && self.new_local_pos.is_finite()
    }
}

impl World {
    pub(super) fn insert_into_chunk_blocks(
        arena: &mut WorldMemoryArena,
        chunk: &mut SpatialChunk,
        row: EntityRowData,
        owner: u32,
    ) -> Result<(BlockId, u16)> {
        // Runtime rows fill from the tail on removal. Only the final block
        // of that owner can have spare capacity, even during heavy churn.
        let open = if owner == 0 {
            chunk.runtime_tail(arena).filter(|&bid| {
                let header = arena.header(bid);
                header.count < header.capacity
            })
        } else {
            chunk.blocks.iter().copied().find(|&bid| {
                let header = arena.header(bid);
                header.archetype_id == owner && header.count < header.capacity
            })
        };
        if let Some(bid) = open
            && let Some(ridx) = block_soa::push_row(arena.block_bytes_mut(bid), row)
        {
            return Ok((bid, ridx));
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
                let mut chunk = self.spatial.vacant.acquire(coord, initial);
                // Do not publish a phantom cell when the arena is exhausted.
                let location = match Self::insert_into_chunk_blocks(
                    &mut self.spatial.arena,
                    &mut chunk,
                    row,
                    owner,
                ) {
                    Ok(location) => location,
                    Err(error) => {
                        self.spatial.vacant.release(chunk);
                        return Err(error);
                    }
                };
                self.spatial
                    .counts
                    .transition(ChunkResidency::Unloaded, initial);
                entry.insert(chunk);
                Ok(location)
            }
        }
    }

    /// Fill from the last runtime block of the same chunk. Authored layers
    /// keep their independent block order, source slots and streaming lifetime.
    pub(super) fn remove_spatial_row(&mut self, loc: EntityLocation) {
        self.remove_from_tail(loc, self.removal_tail(&loc));
    }

    fn removal_tail(&self, loc: &EntityLocation) -> BlockId {
        if loc.is_authored() {
            loc.block_id
        } else if loc.is_persistent() {
            *self
                .spatial
                .persistent
                .blocks
                .last()
                .expect("persistent block")
        } else {
            self.spatial.chunks[&loc.chunk_coord()]
                .runtime_tail(&self.spatial.arena)
                .expect("runtime block")
        }
    }

    // Returns whether this exact tail block still belongs to the source.
    fn remove_from_tail(&mut self, loc: EntityLocation, tail: BlockId) -> bool {
        let src = loc.block_id;
        let row = loc.row_index as usize;
        let arena = &mut self.spatial.arena;
        if src == tail {
            if let Some(moved) = block_soa::swap_remove_row(arena.block_bytes_mut(src), row) {
                self.registry.locations[moved.index as usize].row_index = loc.row_index;
            }
        } else {
            let bytes = arena.block_bytes_mut(tail);
            let last = block_soa::block_count(bytes) - 1;
            let moved = block_soa::read_row(bytes, last);
            block_soa::swap_remove_row(bytes, last);
            block_soa::replace_row(arena.block_bytes_mut(src), row, moved);
            let swapped = &mut self.registry.locations[moved.id.index as usize];
            swapped.block_id = src;
            swapped.row_index = loc.row_index;
        }
        if arena.header(tail).count != 0 {
            return true;
        }
        if loc.is_persistent() {
            self.spatial.persistent.blocks.pop();
        } else {
            let coord = loc.chunk_coord();
            let chunk = self.spatial.chunks.get_mut(&coord).expect("spatial owner");
            chunk.blocks.retain(|&bid| bid != tail);
            if chunk.blocks.is_empty()
                && (chunk.residency == ChunkResidency::Unloaded
                    || !self.partition.blueprints.contains_key(&coord))
            {
                let vacant = self.spatial.take_chunk(coord);
                self.spatial.retire_chunk(vacant);
            }
        }
        self.spatial.arena.free_block(tail);
        false
    }

    pub(super) fn crossing(
        &self,
        entity: EntityId,
        loc: &EntityLocation,
    ) -> Option<MigrationRequest> {
        if loc.is_persistent() {
            return None;
        }
        let bytes = self.spatial.arena.block_bytes(loc.block_id);
        let row = loc.row_index as usize;
        if !Self::mobile_tags(block_soa::tags(bytes)[row]) {
            return None;
        }
        let p = block_soa::transforms(bytes)[row].pos();
        let size = self.config.chunk_size_m;
        let h = self.config.migration_hysteresis_m;
        if p.x >= -h
            && p.x < size + h
            && p.z >= -h
            && p.z < size + h
            && self
                .config
                .chunk_height_m
                .is_none_or(|height| p.y >= -h && p.y < height + h)
        {
            return None;
        }
        let from_chunk = loc.chunk_coord();
        let position = self.chunk_origin(from_chunk) + p.as_dvec3();
        let to_chunk = self.chunk_coord_for_pos(position);
        (from_chunk != to_chunk).then(|| MigrationRequest {
            entity,
            from_chunk,
            to_chunk,
            new_local_pos: (position - self.chunk_origin(to_chunk)).as_vec3(),
        })
    }

    fn crossings(&self) -> impl Iterator<Item = MigrationRequest> {
        self.spatial.migration_dirty.indices().filter_map(|index| {
            let loc = &self.registry.locations[index];
            debug_assert!(loc.is_alive());
            self.crossing(EntityId::new(index as u32, loc.generation), loc)
        })
    }

    /// One request per live crossing, in ascending entity index order.
    pub fn collect_migrations(&self) -> Vec<MigrationRequest> {
        self.crossings().collect()
    }

    pub fn migrate_dirty(&mut self) -> Result<u32> {
        self.migrate_with_recovery(&mut |_, _| Ok(Recovery::NoSpace))
    }

    pub(super) fn migrate_with_recovery(
        &mut self,
        on_full: &mut dyn FnMut(&mut World, &MigrationRequest) -> Result<Recovery>,
    ) -> Result<u32> {
        let mut requests = std::mem::take(&mut self.spatial.requests);
        requests.extend(self.crossings());
        let mut deferred = false;
        let result = self.apply_crossings_checked::<false>(&requests, &mut |w, req| {
            let outcome = on_full(w, req)?;
            deferred = matches!(outcome, Recovery::Defer);
            Ok(outcome)
        });
        requests.clear();
        self.spatial.requests = requests;
        if result.is_ok() && !deferred {
            self.spatial.migration_dirty.clear();
        }
        result
    }

    // A sole runtime actor can carry its allocation to a new runtime-only
    // coordinate. No spare block or transient empty cell is required.
    fn rehome_singleton(&mut self, req: &MigrationRequest, loc: &EntityLocation) -> bool {
        if loc.is_authored()
            || self.spatial.arena.header(loc.block_id).count != 1
            || self.partition.blueprints.contains_key(&req.from_chunk)
            || self.partition.blueprints.contains_key(&req.to_chunk)
            || self.spatial.chunks.contains_key(&req.to_chunk)
        {
            return false;
        }
        let source = &self.spatial.chunks[&req.from_chunk];
        if source.blocks.len() != 1 || source.residency != ChunkResidency::Activated {
            return false;
        }
        let mut chunk = self.spatial.chunks.remove(&req.from_chunk).unwrap();
        chunk.coord = req.to_chunk;
        chunk.runtime_hold = Default::default();
        // Ownership, slot and resident counts are unchanged. Bump the block
        // version so readers also see the new origin and corrected local pose.
        let arena = &mut self.spatial.arena;
        let bytes = arena.block_bytes_mut(loc.block_id);
        let mut row = block_soa::read_row(bytes, 0);
        row.transform.position = req.new_local_pos.to_array();
        block_soa::replace_row(bytes, 0, row);
        self.spatial.chunks.insert(req.to_chunk, chunk);
        self.registry.locations[req.entity.index as usize].set_chunk_coord(req.to_chunk);
        true
    }

    /// Caller-held requests may have been invalidated by a second transform
    /// write, a policy change, or a generation rollover. Preserve the newer pose.
    pub fn flush_migrations(&mut self, requests: &[MigrationRequest]) -> Result<u32> {
        self.apply_crossings_checked::<true>(requests, &mut |_, _| Ok(Recovery::NoSpace))
    }

    fn current_crossing(&self, req: &MigrationRequest, from: &EntityLocation) -> bool {
        self.crossing(req.entity, from).is_some_and(|now| {
            now.to_chunk == req.to_chunk && now.new_local_pos == req.new_local_pos
        })
    }

    pub(super) fn promote_in_place(&mut self, id: EntityId) -> Result<()> {
        let loc = *self.location(id).expect("live source");
        debug_assert!(loc.is_authored());
        let row = block_soa::read_row(
            self.spatial.arena.block_bytes(loc.block_id),
            loc.row_index as usize,
        );
        self.move_to_runtime(loc, loc.chunk_coord(), row, RuntimeTails::default())
            .map(|_| ())
    }

    fn move_to_runtime(
        &mut self,
        src_loc: EntityLocation,
        destination: IVec3,
        row: EntityRowData,
        tails: RuntimeTails,
    ) -> Result<RuntimeTails> {
        let entity = row.id;
        let (dst_bid, dst_row) = if let Some(dst) = tails.destination {
            debug_assert_eq!(
                self.spatial.chunks[&destination].runtime_tail(&self.spatial.arena),
                Some(dst)
            );
            let bytes = self.spatial.arena.block_bytes_mut(dst);
            (
                dst,
                block_soa::push_row(bytes, row).expect("open runtime tail"),
            )
        } else {
            self.insert_spatial_row(destination, row, 0)?
        };
        let source = tails.source.unwrap_or_else(|| self.removal_tail(&src_loc));

        if src_loc.is_authored() {
            // Clear `authored` BEFORE `insert_component` so the one promotion transition
            // relocates the optional ECS columns out of the source cell's page.
            self.registry.locations[entity.index as usize].set_authored(false);
            self.bind_promotion(
                entity,
                PromotedActor {
                    source: src_loc.chunk_coord(),
                    slot: (
                        Layer::from_source(src_loc.source_layer()),
                        src_loc.source_row() as usize,
                    ),
                },
            );
        }
        debug_assert_eq!(source, self.removal_tail(&src_loc));
        let retained = self.remove_from_tail(src_loc, source);
        // Update migrated entity's indirection entry
        let loc = &mut self.registry.locations[entity.index as usize];
        loc.set_chunk_coord(destination);
        loc.block_id = dst_bid;
        loc.row_index = dst_row;
        Ok(RuntimeTails {
            source: retained.then_some(source),
            destination: (usize::from(dst_row) + 1 < BLOCK_ENTITY_CAPACITY).then_some(dst_bid),
        })
    }

    fn apply_crossings_checked<const REVALIDATE: bool>(
        &mut self,
        requests: &[MigrationRequest],
        on_full: &mut dyn FnMut(&mut World, &MigrationRequest) -> Result<Recovery>,
    ) -> Result<u32> {
        self.last_streaming_stats.migrations_this_frame = 0;
        if requests.is_empty() {
            return Ok(0);
        }
        let result = self.commit_crossings::<REVALIDATE>(requests, on_full);
        // Earlier moves remain committed even if a later request failed.
        // A retry may have no crossings left to invalidate a stationary view.
        let moved = self.last_streaming_stats.migrations_this_frame;
        if moved != 0 {
            self.partition.bump_structural_epoch();
        }
        result.map(|()| moved)
    }

    fn commit_crossings<const REVALIDATE: bool>(
        &mut self,
        requests: &[MigrationRequest],
        on_full: &mut dyn FnMut(&mut World, &MigrationRequest) -> Result<Recovery>,
    ) -> Result<()> {
        let mut routes = None;
        let mut cache = BatchTails::default();
        for req in requests {
            let Some(&src_loc) = self.registry.location(req.entity) else {
                continue;
            };
            if src_loc.is_persistent() || src_loc.chunk_coord() != req.from_chunk {
                continue;
            }
            if REVALIDATE && !self.current_crossing(req, &src_loc) {
                continue;
            }
            anyhow::ensure!(
                req.valid_destination(),
                "migration outside representable cell range: {:?}",
                req.to_chunk
            );

            let tails = if src_loc.is_authored() {
                RuntimeTails::default()
            } else {
                RuntimeTails {
                    source: cache.get(req.from_chunk),
                    destination: cache.get(req.to_chunk),
                }
            };
            if tails.destination.is_none() {
                if self.rehome_singleton(req, &src_loc) {
                    cache.put(req.from_chunk, None);
                    self.last_streaming_stats.migrations_this_frame += 1;
                    continue;
                }
                if self.spatial.arena.free_blocks_count() == 0 && !src_loc.is_authored() {
                    let moved =
                        exchange::Routes::exchange(&mut routes, self, requests, req, src_loc);
                    if moved != 0 {
                        cache = BatchTails::default();
                        self.last_streaming_stats.migrations_this_frame += moved;
                        continue;
                    }
                }
            }
            let mut row = block_soa::read_row(
                self.spatial.arena.block_bytes(src_loc.block_id),
                src_loc.row_index as usize,
            );
            row.transform.position = req.new_local_pos.to_array();

            match self.move_to_runtime(src_loc, req.to_chunk, row, tails) {
                Ok(next) => {
                    if !src_loc.is_authored() {
                        cache.put(req.from_chunk, next.source);
                    }
                    cache.put(req.to_chunk, next.destination);
                }
                Err(err) => {
                    cache = BatchTails::default();
                    debug_assert_eq!(self.spatial.arena.free_blocks_count(), 0);
                    match on_full(self, req)? {
                        Recovery::NoSpace => return Err(err),
                        Recovery::Archived => {}
                        Recovery::Defer => break,
                    }
                }
            }
            self.last_streaming_stats.migrations_this_frame += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
