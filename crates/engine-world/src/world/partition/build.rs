//! Incremental assembly of an unpublished authored cell. Reserved rows have
//! no published handles, ECS columns, hierarchy, residency events, or render batches
//! until the entire cell finishes staging and atomically publishes.

use super::*;
use std::sync::Weak;

pub(super) struct Build {
    receipt: engine_jobs::io::IoReceipt,
    pub change: Transition,
    total: CellCounts,
    count: CellCounts,
    delta: Option<Weak<crate::ChunkDelta>>,
    rows: SourceRows,
    blocks: Vec<BlockId>,
    // Only the part that must reuse an existing layer's blocks needs a temporary arena.
    extra: Option<WorldMemoryArena>,
    extra_blocks: Vec<BlockId>,
    ids: Vec<(EntityId, u32, u8)>,
    components: crate::ecs::Components,
    foliage: u32,
    fast_geo: Option<std::sync::Arc<crate::FastGeoPage>>,
}

fn allocate(arena: &mut WorldMemoryArena) -> BlockId {
    arena
        .alloc_block(0, AUTHORED, BLOCK_ENTITY_CAPACITY as u16)
        .expect("checked arena capacity")
}

impl Build {
    pub fn new(
        w: &mut World,
        change: Transition,
        mut rows: CellRows,
        count: CellCounts,
        receipt: engine_jobs::io::IoReceipt,
    ) -> Result<Self> {
        let fast_geo = rows.fast_geo.take();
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
        let total = rows.counts();
        Ok(Self {
            receipt,
            change,
            total,
            count,
            delta: w.persistence.watch_delta(change.coord),
            rows: SourceRows::new(rows, w.persistence.chunk_delta(change.coord)),
            blocks,
            extra,
            extra_blocks,
            ids: Vec::with_capacity(count.total()),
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
        for (id, _, _) in self.ids {
            let loc = &mut w.registry.locations[id.index as usize];
            loc.table = 0;
            loc.page = 0;
            loc.table_row = 0;
            w.registry.cancel_reserved(id);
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
        while self.rows.remaining() > 0 {
            if let Some(start) = budget
                && (stats.committed_entities as usize >= cfg.max_spawns_per_frame
                    || (stats.committed_entities > 0
                        && self.rows.remaining().is_multiple_of(32)
                        && start.elapsed().as_secs_f32() * 1000. >= cfg.commit_budget_ms))
            {
                return false;
            }
            let (slot, mut desc) = self.rows.next().unwrap();
            if !w.prepare_row(self.change.coord, slot, &mut desc) {
                continue;
            }
            if desc.light.is_some() {
                desc.tags.insert(EntityTags::LIGHT);
            }
            let id = w.registry.reserve();
            let (page, _) = self.count.location(self.ids.len());
            let bytes = if page < self.blocks.len() {
                w.spatial.arena.block_bytes_mut(self.blocks[page])
            } else {
                self.extra
                    .as_mut()
                    .unwrap()
                    .block_bytes_mut(self.extra_blocks[page - self.blocks.len()])
            };
            block_soa::push_row(bytes, World::make_row(id, &desc, origin)).expect("reserved row");
            self.ids.push((id, slot.1 as u32, slot.0 as u8));
            let loc = &mut w.registry.locations[id.index as usize];
            loc.set_authored(true);
            loc.set_chunk_coord(self.change.coord);
            loc.set_activity(SystemActivity::NONE);
            self.components
                .spawn_columns(&mut w.registry, id, &mut desc);
            self.foliage += u32::from(is_foliage_entity(desc.tags));
            stats.committed_entities += 1;
            stats.staged_entities += 1;
        }
        debug_assert_eq!(self.count.total(), self.ids.len());
        w.has_room(self.change.coord, self.extra_blocks.len())
    }

    pub fn publish(mut self, w: &mut World) {
        let coord = self.change.coord;
        let desired = self.change.desired;
        w.retire_blocks(coord, Retire::Authored);
        let fast_geo = self.fast_geo.take();
        let slot = {
            let (_, chunk) = w.spatial.set_residency(coord, desired);
            chunk.staged_fast_geo = fast_geo.clone();
            chunk.slot_id
        };
        if desired == ChunkResidency::Activated
            && let Some(page) = fast_geo
        {
            w.mount_fast_geo_page(page);
        }
        let arena = &mut w.spatial.arena;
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
        }
        for (i, (id, source_row, source_layer)) in self.ids.into_iter().enumerate() {
            let loc = &mut w.registry.locations[id.index as usize];
            debug_assert!(!loc.is_alive() && loc.generation == id.generation);
            loc.set_alive(true);
            loc.set_authored(true);
            loc.set_activity(SystemActivity::NONE);
            loc.set_persistent(false);
            loc.set_chunk_coord(coord);
            let (page, row) = self.count.location(i);
            loc.block_id = self.blocks[page];
            loc.row_index = row as u16;
            loc.set_source(source_row, source_layer);
        }
        w.spatial
            .chunks
            .get_mut(&coord)
            .unwrap()
            .blocks
            .extend(self.blocks);
        w.components
            .publish_columns(self.components, &mut w.registry);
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
