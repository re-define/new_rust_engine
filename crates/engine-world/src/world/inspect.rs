//! Block/entity traversal and World Partition diagnostic inspection on `World`.

use super::{AUTHORED, ChunkResidency, EntityRowData, SHARED, World, block_soa};
use engine_core::BlockId;
use glam::{DVec3, IVec3};

impl World {
    /// Traversal in render order without decoding untouched SoA rows.
    pub fn for_each_block(&self, mut visit: impl FnMut(BlockId, DVec3, ChunkResidency, bool)) {
        for &bid in &self.spatial.persistent.blocks {
            visit(bid, DVec3::ZERO, ChunkResidency::Activated, false);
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
                        ChunkResidency::Activated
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
                let base = if loc.is_persistent() {
                    self.spatial.persistent_positions[&row.id] - row.transform.pos().as_dvec3()
                } else {
                    origin
                };
                f(loc.chunk_coord(), base, residency, row);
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
        out.sort_unstable_by_key(|(c, _, _, _)| (c.y, c.z, c.x));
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
