//! Chunk slots name live owners, not historical visits. A recycled physical
//! block has a fresh arena version, so extraction cannot reuse the old pose.
use super::*;

#[derive(Default)]
pub(super) struct Vacancies {
    high: u32,
    ids: Vec<u32>,
    lists: Vec<Vec<BlockId>>,
}

impl Vacancies {
    pub fn acquire(&mut self, coord: IVec3, state: ChunkResidency) -> SpatialChunk {
        let slot = self.ids.pop().unwrap_or_else(|| {
            // Zero belongs to hidden builds. The maximum value marks persistent rows.
            assert!(
                self.high < PERSISTENT_CHUNK_SLOT - 1,
                "too many simultaneous spatial chunks"
            );
            self.high += 1;
            self.high
        });
        let mut chunk = SpatialChunk::new(coord, slot, state);
        if let Some(blocks) = self.lists.pop() {
            chunk.blocks = blocks;
        }
        chunk
    }

    pub fn release(&mut self, chunk: SpatialChunk) {
        debug_assert!(chunk.blocks.is_empty());
        debug_assert!((1..=self.high).contains(&chunk.slot_id));
        if chunk.slot_id == self.high {
            self.high -= 1;
        } else {
            self.ids.push(chunk.slot_id);
        }
        if self.high as usize == self.ids.len() {
            self.high = 0;
            self.ids.clear();
            if self.ids.capacity() > 1024 {
                self.ids.shrink_to(32);
            }
        }
        // Bound spare BlockId storage to 32 small vectors (at most 8 KiB).
        if self.lists.len() < 32 && (1..=64).contains(&chunk.blocks.capacity()) {
            self.lists.push(chunk.blocks);
        }
    }
}
