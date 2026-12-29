use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ptr::NonNull;

/// Fixed 64 KiB pre-allocated block size for chunk SoA storage.
pub const CHUNK_BLOCK_BYTES: usize = 64 * 1024;
/// Byte size of the cache-line-aligned `BlockHeader` at offset 0 of every block.
pub const CHUNK_BLOCK_HEADER_BYTES: usize = 64;
/// Usable SoA payload bytes after the 64-byte `BlockHeader`.
pub const CHUNK_BLOCK_PAYLOAD_BYTES: usize = CHUNK_BLOCK_BYTES - CHUNK_BLOCK_HEADER_BYTES;
/// Cache-line alignment for block base pointers and headers.
pub const CHUNK_BLOCK_ALIGN: usize = 64;

/// Compact handle indexing a 64 KiB block inside `WorldMemoryArena`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Pod, Zeroable)]
#[repr(transparent)]
pub struct BlockId(pub u32);

impl BlockId {
    pub const INVALID: Self = Self(u32::MAX);
}

/// Cache-line aligned metadata placed at offset 0 of every 64 KiB block.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C, align(64))]
pub struct BlockHeader {
    pub block_id: BlockId,
    pub chunk_slot: u32,
    pub archetype_id: u32,
    pub count: u16,
    pub capacity: u16,
    pub version: u64,
    pub _reserved: [u64; 5],
}

const _: () = {
    assert!(size_of::<BlockHeader>() == CHUNK_BLOCK_HEADER_BYTES);
    assert!(align_of::<BlockHeader>() == CHUNK_BLOCK_ALIGN);
    assert!(CHUNK_BLOCK_BYTES.is_multiple_of(CHUNK_BLOCK_ALIGN));
};

/// Pre-allocated contiguous arena partitioned into uniform 64 KiB SoA blocks.
/// Chunks borrow blocks in O(1) and return them wholesale on unload with zero
/// OS heap allocations or external fragmentation during gameplay streaming.
pub struct WorldMemoryArena {
    base: NonNull<u8>,
    layout: Layout,
    total_blocks: u32,
    free_list: Vec<BlockId>,
    allocated_bitmap: Vec<u64>,
}

// SAFETY: `WorldMemoryArena` exclusively owns its allocation; access is governed by `&self`/`&mut self`.
unsafe impl Send for WorldMemoryArena {}
unsafe impl Sync for WorldMemoryArena {}

impl WorldMemoryArena {
    /// Allocate a contiguous `total_blocks * 64 KiB` region aligned to 64 bytes.
    pub fn new(total_blocks: u32) -> Result<Self> {
        ensure!(
            total_blocks > 0,
            "WorldMemoryArena requires at least 1 block"
        );
        let total_bytes = (total_blocks as usize)
            .checked_mul(CHUNK_BLOCK_BYTES)
            .ok_or_else(|| anyhow::anyhow!("WorldMemoryArena size overflow"))?;
        let layout = Layout::from_size_align(total_bytes, CHUNK_BLOCK_ALIGN)?;
        // SAFETY: `total_bytes > 0` and alignment is a power of two.
        let raw = unsafe { alloc_zeroed(layout) };
        let base = NonNull::new(raw).ok_or_else(|| {
            anyhow::anyhow!("Failed to pre-allocate {total_bytes} bytes for WorldMemoryArena")
        })?;

        let free_list = (0..total_blocks).rev().map(BlockId).collect();
        let bitmap_words = (total_blocks as usize).div_ceil(64);

        Ok(Self {
            base,
            layout,
            total_blocks,
            free_list,
            allocated_bitmap: vec![0u64; bitmap_words],
        })
    }

    /// Convenience constructor sized in MiB (e.g. `with_megabytes(64)` -> 1024 × 64 KiB blocks).
    pub fn with_megabytes(mib: u32) -> Result<Self> {
        const BLOCKS_PER_MIB: u32 = ((1 << 20) / CHUNK_BLOCK_BYTES) as u32;
        let blocks = mib
            .max(1)
            .checked_mul(BLOCKS_PER_MIB)
            .ok_or_else(|| anyhow::anyhow!("WorldMemoryArena block count overflow: {mib} MiB"))?;
        Self::new(blocks)
    }

    #[inline]
    pub fn total_blocks(&self) -> u32 {
        self.total_blocks
    }

    #[inline]
    pub fn free_blocks_count(&self) -> u32 {
        self.free_list.len() as u32
    }

    #[inline]
    pub fn used_blocks_count(&self) -> u32 {
        self.total_blocks - self.free_blocks_count()
    }

    #[inline]
    const fn bitmap_slot(id: BlockId) -> (usize, u64) {
        let idx = id.0 as usize;
        (idx / 64, 1u64 << (idx % 64))
    }

    #[inline]
    pub fn is_allocated(&self, id: BlockId) -> bool {
        if id.0 >= self.total_blocks {
            return false;
        }
        let (word, bit) = Self::bitmap_slot(id);
        (self.allocated_bitmap[word] & bit) != 0
    }

    /// O(1) borrow a pre-allocated 64 KiB block with an initialized header and bumped `version`.
    pub fn alloc_block(
        &mut self,
        chunk_slot: u32,
        archetype_id: u32,
        capacity: u16,
    ) -> Option<BlockId> {
        let id = self.free_list.pop()?;
        let (word, bit) = Self::bitmap_slot(id);
        assert!(
            (self.allocated_bitmap[word] & bit) == 0,
            "WorldMemoryArena internal error: free_list contained already-allocated BlockId {}",
            id.0
        );
        self.allocated_bitmap[word] |= bit;
        let header = self.header_mut(id);
        *header = BlockHeader {
            block_id: id,
            chunk_slot,
            archetype_id,
            count: 0,
            capacity,
            version: header.version.wrapping_add(1),
            _reserved: [0; 5],
        };
        Some(id)
    }

    /// O(1) return a single block to the free-list without touching the OS heap.
    ///
    /// Panics if `id` is out of bounds or was already freed (double-free guard).
    pub fn free_block(&mut self, id: BlockId) {
        assert!(
            id.0 < self.total_blocks,
            "BlockId {} out of bounds ({})",
            id.0,
            self.total_blocks
        );
        let (word, bit) = Self::bitmap_slot(id);
        assert!(
            (self.allocated_bitmap[word] & bit) != 0,
            "WorldMemoryArena double-free detected for BlockId {}",
            id.0
        );
        let header = self.header_mut(id);
        header.count = 0;
        header.version = header.version.wrapping_add(1);
        self.allocated_bitmap[word] &= !bit;
        self.free_list.push(id);
    }

    /// O(k) wholesale return of all blocks owned by an unloaded spatial chunk.
    pub fn free_blocks(&mut self, ids: &[BlockId]) {
        for &id in ids {
            self.free_block(id);
        }
    }

    #[inline]
    fn block_ptr(&self, id: BlockId) -> *mut u8 {
        assert!(
            id.0 < self.total_blocks,
            "BlockId {} out of bounds ({})",
            id.0,
            self.total_blocks
        );
        // SAFETY: `id.0 < self.total_blocks`, offset fits within allocated region.
        unsafe { self.base.as_ptr().add((id.0 as usize) * CHUNK_BLOCK_BYTES) }
    }

    #[inline]
    pub fn header(&self, id: BlockId) -> &BlockHeader {
        debug_assert!(
            self.is_allocated(id),
            "reading unallocated BlockId {}",
            id.0
        );
        // SAFETY: Every block is 64-byte aligned and begins with `BlockHeader`.
        unsafe { &*(self.block_ptr(id) as *const BlockHeader) }
    }

    #[inline]
    pub fn header_mut(&mut self, id: BlockId) -> &mut BlockHeader {
        debug_assert!(
            self.is_allocated(id),
            "mutating unallocated BlockId {}",
            id.0
        );
        // SAFETY: Exclusive borrow of arena; block is 64-byte aligned.
        unsafe { &mut *(self.block_ptr(id) as *mut BlockHeader) }
    }

    /// Read-only access to the 64 KiB - 64 B SoA payload region (excluding `BlockHeader`).
    #[inline]
    pub fn block_payload(&self, id: BlockId) -> &[u8; CHUNK_BLOCK_PAYLOAD_BYTES] {
        self.block_bytes(id).last_chunk().unwrap()
    }

    /// Mutable access to the SoA payload region (excluding `BlockHeader`) while bumping `version`.
    #[inline]
    pub fn block_payload_mut(&mut self, id: BlockId) -> &mut [u8; CHUNK_BLOCK_PAYLOAD_BYTES] {
        self.block_bytes_mut(id).last_chunk_mut().unwrap()
    }

    #[inline]
    pub fn block_bytes(&self, id: BlockId) -> &[u8; CHUNK_BLOCK_BYTES] {
        debug_assert!(
            self.is_allocated(id),
            "reading unallocated BlockId {}",
            id.0
        );
        // SAFETY: Valid initialized memory of size `CHUNK_BLOCK_BYTES`.
        unsafe { &*(self.block_ptr(id) as *const [u8; CHUNK_BLOCK_BYTES]) }
    }

    #[inline]
    pub fn block_bytes_mut(&mut self, id: BlockId) -> &mut [u8; CHUNK_BLOCK_BYTES] {
        debug_assert!(
            self.is_allocated(id),
            "mutating unallocated BlockId {}",
            id.0
        );
        // Any writer invalidates derived data, including transform/tag-only edits.
        let ptr = self.block_ptr(id);
        // SAFETY: Exclusive borrow of arena; block is 64-byte aligned.
        unsafe {
            let header = &mut *(ptr as *mut BlockHeader);
            header.version = header.version.wrapping_add(1);
            &mut *(ptr as *mut [u8; CHUNK_BLOCK_BYTES])
        }
    }

    /// Only for non-renderable simulation metadata. All edits to row identity,
    /// transforms, visibility, motion or material state must use `block_bytes_mut`.
    #[inline]
    pub fn block_metadata_mut(&mut self, id: BlockId) -> &mut [u8; CHUNK_BLOCK_BYTES] {
        debug_assert!(
            self.is_allocated(id),
            "mutating unallocated BlockId {}",
            id.0
        );
        // SAFETY: Exclusive borrow of arena.
        unsafe { &mut *(self.block_ptr(id) as *mut [u8; CHUNK_BLOCK_BYTES]) }
    }
}

impl Drop for WorldMemoryArena {
    fn drop(&mut self) {
        // SAFETY: `self.base` was allocated with `self.layout`.
        unsafe {
            dealloc(self.base.as_ptr(), self.layout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_rejects_mib_that_would_wrap_to_a_small_pool() {
        assert!(WorldMemoryArena::with_megabytes((1 << 28) + 1).is_err());
    }

    #[test]
    fn arena_exhaust_and_recycle_across_bitmap_words() {
        let mut arena = WorldMemoryArena::new(65).unwrap();
        let ids: Vec<_> = (0..65)
            .map(|_| arena.alloc_block(1, 0, 256).unwrap())
            .collect();
        assert!(arena.alloc_block(1, 0, 256).is_none());
        arena.free_blocks(&ids[63..]);
        assert!(arena.is_allocated(ids[0]));
        assert!(!arena.is_allocated(ids[63]));
        assert!(!arena.is_allocated(ids[64]));
        assert_eq!(arena.alloc_block(2, 0, 256), Some(ids[64]));
        assert_eq!(arena.used_blocks_count(), 64);
    }

    #[test]
    fn arena_payload_preserves_header_and_bumps_version_on_free_realloc() {
        let mut arena = WorldMemoryArena::new(4).unwrap();
        let b0 = arena.alloc_block(7, 2, 128).unwrap();
        assert!(arena.is_allocated(b0));
        let v0 = arena.header(b0).version;
        arena.block_payload_mut(b0)[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        assert_eq!(arena.header(b0).chunk_slot, 7);
        assert_eq!(arena.header(b0).version, v0 + 1);
        assert_eq!(
            u32::from_le_bytes(arena.block_payload(b0)[0..4].try_into().unwrap()),
            0xDEAD_BEEF
        );
        arena.free_block(b0);
        let b0_again = arena.alloc_block(9, 2, 128).unwrap();
        assert_eq!(b0_again, b0);
        assert!(arena.header(b0_again).version > v0 + 1);
    }

    #[test]
    #[should_panic(expected = "double-free")]
    fn arena_panics_on_double_free() {
        let mut arena = WorldMemoryArena::new(2).unwrap();
        let b0 = arena.alloc_block(0, 0, 64).unwrap();
        arena.free_block(b0);
        arena.free_block(b0);
    }
}
