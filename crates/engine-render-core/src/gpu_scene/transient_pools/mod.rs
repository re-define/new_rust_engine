//! Vulkan physical backing for RDG dynamic transient image & buffer aliasing pools,
//! featuring persistent pooled `TransientMemoryHeap`s, UE `TRHITransientResourceCache`-style
//! Placed Resource caching (16-frame GC), Pass-level interval refinement, and 2D Gantt bars.

mod buffers;
mod images;

pub use buffers::TransientBufferPool;
pub use images::{AllocatedTransient, TransientTargetPool, TransientTargetRepack};

use crate::rdg::transient::{IntervalPackSpec, PackResult, RdgGanttBar, TransientInterval};
use anyhow::Result;
use engine_rhi_vulkan::{DeferredDeletionQueue, TransientMemoryHeap, VulkanDevice};
use std::sync::Arc;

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

pub(super) struct HeapReconcile<'a> {
    pub(super) device: &'a Arc<VulkanDevice>,
    pub(super) deletions: &'a DeferredDeletionQueue,
    pub(super) retire_tl: u64,
    pub(super) linear: bool,
    pub(super) name_prefix: &'static str,
}

/// Match, grow, or shrink persistent pooled `TransientMemoryHeap`s for one `pack_transient_intervals` result,
/// invoking `on_evict_heap(old_alloc_id)` before deferring replaced/shrunk heaps for deletion.
pub(super) fn reconcile_heaps(
    heaps: &mut Vec<Arc<TransientMemoryHeap>>,
    specs: &[IntervalPackSpec],
    packed: &PackResult,
    ctx: HeapReconcile<'_>,
    mut on_evict_heap: impl FnMut(u64),
) -> Result<Vec<Arc<TransientMemoryHeap>>> {
    let heap_count = packed.heap_sizes.len();
    let mut bucket_align = vec![1u64; heap_count];
    let mut bucket_bits = vec![u32::MAX; heap_count];
    for (idx, p) in packed.placements.iter().enumerate() {
        let hi = p.heap_id as usize;
        bucket_align[hi] = bucket_align[hi].max(specs[idx].alignment.max(1));
        bucket_bits[hi] &= specs[idx].memory_type_bits;
    }
    let mut selected_heaps: Vec<Arc<TransientMemoryHeap>> = Vec::with_capacity(heap_count);
    for hi in 0..heap_count {
        let needed = packed.heap_sizes[hi].max(4096);
        let req_bits = bucket_bits[hi];
        let existing = heaps
            .get(hi)
            .filter(|h| {
                h.linear == ctx.linear
                    && h.size_bytes >= needed
                    && h.supports_binding(bucket_align[hi], req_bits)
            })
            .cloned();
        let heap = if let Some(h) = existing {
            h
        } else {
            let name = format!("{}_{hi}", ctx.name_prefix);
            let fresh = TransientMemoryHeap::allocate_raw(
                ctx.device,
                &name,
                needed,
                bucket_align[hi],
                req_bits,
                ctx.linear,
            )?;
            if hi < heaps.len() {
                let old_heap = std::mem::replace(&mut heaps[hi], Arc::clone(&fresh));
                on_evict_heap(old_heap.allocation_id());
                ctx.deletions.push(ctx.retire_tl, old_heap);
            } else {
                heaps.push(Arc::clone(&fresh));
            }
            fresh
        };
        selected_heaps.push(heap);
    }
    if heaps.len() > heap_count {
        for old_heap in heaps.drain(heap_count..) {
            on_evict_heap(old_heap.allocation_id());
            ctx.deletions.push(ctx.retire_tl, old_heap);
        }
    }
    Ok(selected_heaps)
}

pub(super) fn make_gantt_bar(
    name: &str,
    is_buffer: bool,
    heap_id: u32,
    byte_start: u64,
    byte_end: u64,
    iv: TransientInterval,
) -> RdgGanttBar {
    RdgGanttBar {
        name: name.to_string(),
        is_buffer,
        heap_id,
        byte_start,
        byte_end,
        first_use: iv.first_use.min(u32::MAX as usize) as u32,
        last_use: iv.last_use.min(u32::MAX as usize) as u32,
        async_start: iv.async_range.map(|(a, _)| a.min(u32::MAX as usize) as u32),
        async_end: iv.async_range.map(|(_, b)| b.min(u32::MAX as usize) as u32),
        external_output: iv.external_output,
    }
}
