use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ptr::NonNull;

/// Fixed 64 KiB pre-allocated block size for chunk SoA storage.
pub const CHUNK_BLOCK_BYTES: usize = 64 * 1024;
/// Cache-line alignment for block base pointers and headers.
pub const CHUNK_BLOCK_ALIGN: usize = 64;

/// Compact handle indexing a 64 KiB block inside `WorldMemoryArena`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Pod, Zeroable)]
#[repr(transparent)]
pub struct BlockId(pub u32);

impl BlockId {
    pub const INVALID: Self = Self(u32::MAX);

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != u32::MAX
    }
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
    pub next_block: u32,
    pub _pad0: u32,
    pub version: u64,
    pub _reserved: [u64; 4],
}

const _: () = assert!(std::mem::size_of::<BlockHeader>() == 64);

/// Pre-allocated contiguous arena partitioned into uniform 64 KiB SoA blocks.
/// Chunks borrow blocks in O(1) and return them wholesale on unload with zero
/// OS heap allocations or external fragmentation during gameplay streaming.
pub struct WorldMemoryArena {
    base: NonNull<u8>,
    layout: Layout,
    total_blocks: u32,
    free_list: Vec<BlockId>,
}

// SAFETY: `WorldMemoryArena` exclusively owns its allocation; access is governed by `&self`/`&mut self`.
unsafe impl Send for WorldMemoryArena {}
unsafe impl Sync for WorldMemoryArena {}

impl WorldMemoryArena {
    /// Allocate a contiguous `total_blocks * 64 KiB` region aligned to 64 bytes.
    pub fn new(total_blocks: u32) -> Result<Self> {
        ensure!(total_blocks > 0, "WorldMemoryArena requires at least 1 block");
        let total_bytes = (total_blocks as usize)
            .checked_mul(CHUNK_BLOCK_BYTES)
            .ok_or_else(|| anyhow::anyhow!("WorldMemoryArena size overflow"))?;
        let layout = Layout::from_size_align(total_bytes, CHUNK_BLOCK_ALIGN)?;
        // SAFETY: `total_bytes > 0` and alignment is a power of two.
        let raw = unsafe { alloc_zeroed(layout) };
        let base = NonNull::new(raw)
            .ok_or_else(|| anyhow::anyhow!("Failed to pre-allocate {total_bytes} bytes for WorldMemoryArena"))?;

        let mut free_list = Vec::with_capacity(total_blocks as usize);
        for i in (0..total_blocks).rev() {
            free_list.push(BlockId(i));
        }

        Ok(Self {
            base,
            layout,
            total_blocks,
            free_list,
        })
    }

    /// Convenience constructor sized in MiB (e.g. `with_megabytes(64)` -> 1024 × 64 KiB blocks).
    pub fn with_megabytes(mib: u32) -> Result<Self> {
        Self::new(mib.max(1) * 16)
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

    /// O(1) borrow a pre-allocated 64 KiB block with a zeroed header.
    pub fn alloc_block(&mut self, chunk_slot: u32, archetype_id: u32, capacity: u16) -> Option<BlockId> {
        let id = self.free_list.pop()?;
        let header = self.header_mut(id);
        *header = BlockHeader {
            block_id: id,
            chunk_slot,
            archetype_id,
            count: 0,
            capacity,
            next_block: u32::MAX,
            _pad0: 0,
            version: 1,
            _reserved: [0; 4],
        };
        Some(id)
    }

    /// O(1) return a single block to the free-list without touching the OS heap.
    pub fn free_block(&mut self, id: BlockId) {
        debug_assert!(id.0 < self.total_blocks, "BlockId out of bounds");
        let header = self.header_mut(id);
        header.count = 0;
        header.next_block = u32::MAX;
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
        assert!(id.0 < self.total_blocks, "BlockId {} out of bounds ({})", id.0, self.total_blocks);
        // SAFETY: `id.0 < self.total_blocks`, offset fits within allocated region.
        unsafe { self.base.as_ptr().add((id.0 as usize) * CHUNK_BLOCK_BYTES) }
    }

    #[inline]
    pub fn header(&self, id: BlockId) -> &BlockHeader {
        // SAFETY: Every block is 64-byte aligned and begins with `BlockHeader`.
        unsafe { &*(self.block_ptr(id) as *const BlockHeader) }
    }

    #[inline]
    pub fn header_mut(&mut self, id: BlockId) -> &mut BlockHeader {
        // SAFETY: Exclusive borrow of arena; block is 64-byte aligned.
        unsafe { &mut *(self.block_ptr(id) as *mut BlockHeader) }
    }

    #[inline]
    pub fn block_bytes(&self, id: BlockId) -> &[u8; CHUNK_BLOCK_BYTES] {
        // SAFETY: Valid initialized memory of size `CHUNK_BLOCK_BYTES`.
        unsafe { &*(self.block_ptr(id) as *const [u8; CHUNK_BLOCK_BYTES]) }
    }

    #[inline]
    pub fn block_bytes_mut(&mut self, id: BlockId) -> &mut [u8; CHUNK_BLOCK_BYTES] {
        // SAFETY: Exclusive borrow of arena.
        unsafe { &mut *(self.block_ptr(id) as *mut [u8; CHUNK_BLOCK_BYTES]) }
    }

    /// Borrow two distinct 64 KiB blocks mutably at once for zero-allocation
    /// cross-chunk entity migration (`src` -> `dst`).
    pub fn block_bytes_pair_mut(
        &mut self,
        a: BlockId,
        b: BlockId,
    ) -> (&mut [u8; CHUNK_BLOCK_BYTES], &mut [u8; CHUNK_BLOCK_BYTES]) {
        assert_ne!(a, b, "block_bytes_pair_mut requires distinct BlockIds");
        let pa = self.block_ptr(a) as *mut [u8; CHUNK_BLOCK_BYTES];
        let pb = self.block_ptr(b) as *mut [u8; CHUNK_BLOCK_BYTES];
        // SAFETY: `a != b`, so the two 64 KiB regions are completely disjoint.
        unsafe { (&mut *pa, &mut *pb) }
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

/// Linear bump allocator reset in O(1) at frame boundaries for temporary per-frame snapshots.
pub struct FrameArena {
    buf: Vec<u8>,
    cursor: usize,
}

impl FrameArena {
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            buf: vec![0u8; bytes.max(64 * 1024)],
            cursor: 0,
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.cursor = 0;
    }

    #[inline]
    pub fn used_bytes(&self) -> usize {
        self.cursor
    }

    pub fn alloc_slice_copy<T: Pod>(&mut self, src: &[T]) -> Option<&mut [T]> {
        let align = std::mem::align_of::<T>().max(1);
        let bytes = std::mem::size_of_val(src);
        let start = (self.cursor + align - 1) & !(align - 1);
        let end = start.checked_add(bytes)?;
        if end > self.buf.len() {
            return None;
        }
        self.cursor = end;
        let dst = &mut self.buf[start..end];
        dst.copy_from_slice(bytemuck::cast_slice(src));
        Some(bytemuck::cast_slice_mut(dst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_alloc_pair_and_free() {
        let mut arena = WorldMemoryArena::new(8).unwrap();
        assert_eq!(arena.total_blocks(), 8);
        assert_eq!(arena.free_blocks_count(), 8);

        let b0 = arena.alloc_block(1, 0, 256).unwrap();
        let b1 = arena.alloc_block(2, 0, 256).unwrap();
        assert_eq!(arena.used_blocks_count(), 2);

        let (s0, s1) = arena.block_bytes_pair_mut(b0, b1);
        s0[64..68].copy_from_slice(&42u32.to_le_bytes());
        s1[64..68].copy_from_slice(&s0[64..68]);
        assert_eq!(u32::from_le_bytes(arena.block_bytes(b1)[64..68].try_into().unwrap()), 42);

        arena.free_blocks(&[b0, b1]);
        assert_eq!(arena.free_blocks_count(), 8);
    }
}
