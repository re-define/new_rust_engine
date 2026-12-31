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
) -> Result<()> {
    let heap_count = packed.heap_sizes.len();
    let mut requirements = vec![(1u64, u32::MAX); heap_count];
    for (placement, spec) in packed.placements.iter().zip(specs) {
        let (alignment, types) = &mut requirements[placement.heap_id as usize];
        *alignment = (*alignment).max(spec.alignment);
        *types &= spec.memory_type_bits;
    }
    // Keep all old heaps and their placement caches alive until the last
    // fallible allocation succeeds. An unchanged pack needs no Arc clones.
    let mut replacements = Vec::new();
    for (hi, (alignment, types)) in requirements.into_iter().enumerate() {
        let needed = packed.heap_sizes[hi].max(4096);
        if heaps.get(hi).is_some_and(|heap| {
            heap.linear == ctx.linear
                && heap.size_bytes >= needed
                && heap.supports_binding(alignment, types)
        }) {
            continue;
        }
        let fresh = TransientMemoryHeap::allocate_raw(
            ctx.device,
            &format!("{}_{hi}", ctx.name_prefix),
            needed,
            alignment,
            types,
            ctx.linear,
        )?;
        replacements.push((hi, fresh));
    }
    let mut retire = |heap: Arc<TransientMemoryHeap>| {
        on_evict_heap(heap.allocation_id());
        ctx.deletions.push(ctx.retire_tl, heap);
    };
    for (hi, fresh) in replacements {
        if let Some(current) = heaps.get_mut(hi) {
            retire(std::mem::replace(current, fresh));
        } else {
            debug_assert_eq!(hi, heaps.len());
            heaps.push(fresh);
        }
    }
    for old in heaps.drain(heap_count..) {
        retire(old);
    }
    Ok(())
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
