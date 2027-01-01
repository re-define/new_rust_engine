//! Incremental assembly of an unpublished authored cell. Reserved rows have
//! no published handles, ECS columns, hierarchy, residency events, or render batches
//! until the entire cell finishes staging and atomically publishes.

use super::*;
use std::sync::Weak;

pub(super) struct Build {
    receipt: engine_jobs::io::IoReceipt,
    pub change: Transition,
    /// Logical decoded payload stays charged until publication or cancellation.
    pub payload_bytes: u64,
    total: CellCounts,
    count: CellCounts,
    delta: Option<Weak<crate::ChunkDelta>>,
    rows: SourceRows,
    blocks: Vec<BlockId>,
    // Only the part that must reuse an existing layer's blocks needs a temporary arena.
    extra: Option<WorldMemoryArena>,
    extra_blocks: Vec<BlockId>,
    staged: usize,
    components: crate::ecs::StagedColumns,
    foliage: u32,
    fast_geo: Option<std::sync::Arc<crate::FastGeoPage>>,
}

fn allocate(arena: &mut WorldMemoryArena) -> BlockId {
    arena
        .alloc_block(0, AUTHORED, BLOCK_ENTITY_CAPACITY as u16)
        .expect("checked arena capacity")
}

impl Build {
    pub(super) fn requested_frame(&self) -> u64 {
        self.receipt.frame
    }

    pub(super) fn row_count(&self) -> usize {
        self.count.total()
    }

    pub fn new(
        w: &mut World,
        change: Transition,
        mut rows: CellRows,
        count: CellCounts,
        payload_bytes: u64,
        receipt: engine_jobs::io::IoReceipt,
    ) -> Result<Self> {
        let fast_geo = rows.fast_geo.take();
        let total = rows.counts();
        let rows = SourceRows::new(rows, change.coord, w.persistence.chunk_delta(change.coord))?;
        let pages = count.blocks();
        let direct = pages.min(w.spatial.arena.free_blocks_count() as usize);
        let mut extra = if direct < pages {
            Some(WorldMemoryArena::new((pages - direct) as u32)?)
        } else {
            None
        };
        let extra_blocks = extra
            .iter_mut()
            .flat_map(|arena| (direct..pages).map(move |_| allocate(arena)))
            .collect();
        let blocks = (0..direct)
            .map(|_| allocate(&mut w.spatial.arena))
            .collect();
        Ok(Self {
            receipt,
            payload_bytes,
            change,
            total,
            count,
            delta: w.persistence.watch_delta(change.coord),
            rows,
            blocks,
            extra,
            extra_blocks,
            staged: 0,
            components: Default::default(),
            foliage: 0,
            fast_geo,
        })
    }

    pub(super) fn can_resume(&self, w: &World) -> bool {
        // Equal counts don't prove the same slots survived, or that the saved
        // transforms of already staged rows are still current.
        let coord = self.change.coord;
        let unchanged = match (&self.delta, w.persistence.watch_delta(coord)) {
            (None, None) => true,
            (Some(before), Some(now)) => Weak::ptr_eq(before, &now),
            _ => false,
        };
        unchanged && w.spawn_count(coord, self.total) == self.count
    }

    pub fn cancel(self, w: &mut World) {
        self.receipt
            .finish("CellDiscard", w.partition.stream_queue.frame);
        self.components.cancel(&mut w.components);
        // Every reservation belongs to one unpublished block, including
        // spill blocks. Neither cancellation nor publication needs a second
        // per-entity list of handles and source slots.
        let mut release = |arena: &WorldMemoryArena, blocks: &[BlockId]| {
            for &block in blocks {
                for &id in block_soa::ids(arena.block_bytes(block)) {
                    w.registry.cancel_reserved(id);
                }
            }
        };
        release(&w.spatial.arena, &self.blocks);
        if let Some(extra) = &self.extra {
            release(extra, &self.extra_blocks);
        }
        w.spatial.arena.free_blocks(&self.blocks);
    }

    pub fn step(
        &mut self,
        w: &mut World,
        stats: &mut StreamingStats,
        budget: Option<std::time::Instant>,
    ) -> bool {
        let origin = w.chunk_origin(self.change.coord);
        let cfg = w.config;
        let delta = w.persistence.chunk_delta(self.change.coord);
        while self.rows.remaining() > 0 {
            if let Some(start) = budget
                && (stats.committed_entities as usize >= cfg.max_spawns_per_frame
                    || (stats.committed_entities > 0
                        && self.rows.remaining().is_multiple_of(32)
                        && start.elapsed().as_secs_f32() * 1000. >= cfg.commit_budget_ms))
            {
                return false;
            }
            let (slot, mut desc) = self.rows.next(delta).unwrap();
            if !w.prepare_row(self.change.coord, slot, delta, &mut desc) {
                continue;
            }
            if desc.light.is_some() {
                desc.tags.insert(EntityTags::LIGHT);
            }
            let id = w.registry.reserve();
            let (page, row) = self.count.location(self.staged);
            // Fill inert locations inside the per-frame budget. A generation
            // lookup still fails until the whole layer is installed.
            let loc = &mut w.registry.locations[id.index as usize];
            loc.set_authored(true);
            loc.set_activity(SystemActivity::NONE);
            loc.set_persistent(false);
            loc.set_chunk_coord(self.change.coord);
            loc.row_index = row as u16;
            loc.set_source(slot.1 as u32, slot.0 as u8);
            let bytes = if page < self.blocks.len() {
                loc.block_id = self.blocks[page];
                w.spatial.arena.block_bytes_mut(self.blocks[page])
            } else {
                self.extra
                    .as_mut()
                    .unwrap()
                    .block_bytes_mut(self.extra_blocks[page - self.blocks.len()])
            };
            block_soa::push_row(bytes, World::make_row(id, &desc, origin)).expect("reserved row");
            self.staged += 1;
            self.components
                .push(&mut w.components, self.change.coord, id, &mut desc);
            self.foliage += u32::from(is_foliage_entity(desc.tags));
            stats.committed_entities += 1;
            stats.staged_entities += 1;
        }
        debug_assert_eq!(self.count.total(), self.staged);
        w.has_room(self.change.coord, self.extra_blocks.len())
    }

    pub fn publish(mut self, w: &mut World) {
        let coord = self.change.coord;
        let desired = self.change.desired;
        let fast_geo = self.fast_geo.take();
        let slot = w.begin_cell_publish(coord, desired, fast_geo);
        let arena = &mut w.spatial.arena;
        let direct = self.blocks.len();
        if let Some(extra) = self.extra {
            for source in self.extra_blocks {
                let dest = allocate(arena);
                arena
                    .block_payload_mut(dest)
                    .copy_from_slice(extra.block_payload(source));
                arena.header_mut(dest).count = extra.header(source).count;
                self.blocks.push(dest);
            }
        }
        for (page, &block) in self.blocks.iter().enumerate() {
            let header = arena.header_mut(block);
            header.chunk_slot = slot;
            if page >= self.count.detail.div_ceil(BLOCK_ENTITY_CAPACITY) {
                header.archetype_id = SHARED;
            }
            for &id in block_soa::ids(arena.block_bytes(block)) {
                let loc = &mut w.registry.locations[id.index as usize];
                debug_assert!(!loc.is_alive() && loc.generation == id.generation);
                if page >= direct {
                    loc.block_id = block;
                }
                loc.set_alive(true);
            }
        }
        w.spatial
            .chunks
            .get_mut(&coord)
            .unwrap()
            .blocks
            .extend(self.blocks);
        self.components.publish(&mut w.components, &mut w.registry);
        if desired == ChunkResidency::Activated {
            w.notify_residency(coord, true);
        }
        w.activity.active_foliage_count += self.foliage;
        w.activity.entity_count += self.count.total() as u32;
        self.receipt
            .finish("CellPublished", w.partition.stream_queue.frame);
    }
}

#[cfg(test)]
mod tests;
