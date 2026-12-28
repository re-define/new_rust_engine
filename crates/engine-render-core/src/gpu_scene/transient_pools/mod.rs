//! Vulkan physical backing for RDG dynamic transient image & buffer aliasing pools,
//! featuring persistent pooled `TransientMemoryHeap`s, UE `TRHITransientResourceCache`-style
//! Placed Resource caching (16-frame GC), Pass-level interval refinement, and 2D Gantt bars.

mod buffers;
mod images;

pub use buffers::TransientBufferPool;
pub use images::{AllocatedTransient, TransientTargetPool};

/// Separate heap ID namespace for aliased transient buffers so image heaps (`0..`)
/// and buffer heaps (`1024..`) never collide in `ResourceFrame::alias_heaps`.
pub const BUFFER_HEAP_ID_BASE: u32 = 1024;

/// Cached Vulkan memory requirements `(size, alignment, memory_type_bits)` avoiding temporary
/// `VkImage`/`VkBuffer` handle creation/destruction on steady-state repacks.
#[derive(Clone, Copy, Debug)]
pub(super) struct CachedMemReq {
    pub(super) size: u64,
    pub(super) alignment: u64,
    pub(super) memory_type_bits: u32,
}
