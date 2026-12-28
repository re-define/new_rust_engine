use super::{BUFFER_HEAP_ID_BASE, CachedMemReq};
use crate::rdg::transient::{
    IntervalPackSpec, PlacedResourceCache, RdgGanttBar, TransientBufferDesc, TransientInterval,
    pack_transient_intervals,
};
use crate::rdg::{GpuSystemGraph, ObservedPassLifetimes, RdgAliasRegion};
use crate::signals::ComputeBuffer;
use anyhow::Result;
use engine_rhi::{BufferUsage, MemoryLocation};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MemoryClass, TransientBuffer, TransientMemoryHeap,
    VulkanDevice,
};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PlacedBufferKey {
    size: u64,
    usage: BufferUsage,
    heap_alloc_id: u64,
    byte_start: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct BufferReqKey {
    size: u64,
    usage: BufferUsage,
}

/// Pass-granularity dynamically aliased transient GPU buffer pool backed by persistent
/// linear `TransientMemoryHeap`s and a 16-frame GC `PlacedResourceCache`.
///
/// Frame 0 discovers single-frame scratch buffers + their exact Pass-level intervals;
/// Frame 1+ packs all non-overlapping transient buffers onto shared linear heaps with
/// exact RDG aliasing barriers and `ResourceValidation` verification!
pub struct TransientBufferPool {
    specs: Vec<TransientBufferDesc>,
    spec_index: HashMap<&'static str, usize>,
    packed: HashMap<&'static str, (GpuBuffer, RdgAliasRegion, PlacedBufferKey)>,
    standalone: HashMap<&'static str, GpuBuffer>,
    retired_standalone: Vec<GpuBuffer>,
    heaps: Vec<Arc<TransientMemoryHeap>>,
    cache: PlacedResourceCache<PlacedBufferKey, GpuBuffer>,
    mem_req_cache: HashMap<BufferReqKey, CachedMemReq>,
    observed_intervals: HashMap<&'static str, TransientInterval>,
    packed_intervals: HashMap<&'static str, TransientInterval>,
    last_config_hash: u64,
    last_extend: bool,
    needs_repack: bool,
    epoch: u64,
    pub physical_bytes: u64,
    pub saved_bytes: u64,
    pub gantt: Vec<RdgGanttBar>,
}

impl Default for TransientBufferPool {
    fn default() -> Self {
        Self {
            specs: Vec::new(),
            spec_index: HashMap::new(),
            packed: HashMap::new(),
            standalone: HashMap::new(),
            retired_standalone: Vec::new(),
            heaps: Vec::new(),
            cache: PlacedResourceCache::new(64, 16),
            mem_req_cache: HashMap::new(),
            observed_intervals: HashMap::new(),
            packed_intervals: HashMap::new(),
            last_config_hash: 0,
            last_extend: false,
            needs_repack: false,
            epoch: 0,
            physical_bytes: 0,
            saved_bytes: 0,
            gantt: Vec::new(),
        }
    }
}

impl TransientBufferPool {
    /// Acquire a single-frame transient GPU buffer during `RenderSystem::record`.
    pub fn acquire(
        &mut self,
        device: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        size: u64,
        usage: BufferUsage,
    ) -> Result<ComputeBuffer> {
        let size = size.max(16);
        // Always include `TRANSFER_DST` so `r.RDG.ClobberResources` (`vkCmdFillBuffer`) is spec-legal.
        let usage = usage | BufferUsage::SHADER_DEVICE_ADDRESS | BufferUsage::TRANSFER_DST;
        if let Some((buf, region, _)) = self.packed.get(name)
            && buf.size == size
            && buf.usage.contains(usage)
        {
            let id = rdg.register_aliased_buffer(buf.handle, *region, name);
            return Ok(ComputeBuffer {
                id,
                address: buf.device_address,
                fresh: false,
            });
        }

        let desc = TransientBufferDesc { name, size, usage };
        if let Some(&idx) = self.spec_index.get(name) {
            if self.specs[idx] != desc {
                self.specs[idx] = desc;
                self.needs_repack = true;
            }
        } else {
            let idx = self.specs.len();
            self.specs.push(desc);
            self.spec_index.insert(name, idx);
            self.needs_repack = true;
        }

        let need_new = self
            .standalone
            .get(name)
            .is_none_or(|b| b.size != size || !b.usage.contains(usage));
        if need_new {
            let buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Transient,
                name,
                size,
                usage,
                MemoryLocation::GpuOnly,
            )?;
            if let Some(old) = self.standalone.insert(name, buf) {
                self.retired_standalone.push(old);
            }
        }
        let buf = self.standalone.get(name).unwrap();
        let id = rdg.track_buffer(buf.handle);
        rdg.name_buffer(buf.handle, name);
        Ok(ComputeBuffer {
            id,
            address: buf.device_address,
            fresh: need_new,
        })
    }

    /// Record exact Pass-level intervals observed from the just-compiled `GpuPlan` and repack
    /// the shared linear transient heap whenever intervals widen, new buffers appear, or config changes.
    pub fn observe_and_repack(
        &mut self,
        device: &Arc<VulkanDevice>,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
        config_hash: u64,
        extend_lifetimes: bool,
        observed: &ObservedPassLifetimes,
    ) -> Result<()> {
        for old_buf in self.retired_standalone.drain(..) {
            deletions.push(retire_tl, old_buf);
        }
        if self.specs.is_empty() {
            return Ok(());
        }
        let mode_changed =
            self.last_config_hash != config_hash || self.last_extend != extend_lifetimes;
        if mode_changed {
            self.observed_intervals.clear();
            self.last_config_hash = config_hash;
            self.last_extend = extend_lifetimes;
            self.needs_repack = true;
        }

        for desc in &self.specs {
            if let Some(&obs) = observed.buffer_intervals.get(desc.name) {
                let merged = match self.observed_intervals.get(desc.name).copied() {
                    Some(prev) => prev.union(obs),
                    None => obs,
                };
                if self.observed_intervals.get(desc.name).copied() != Some(merged) {
                    self.observed_intervals.insert(desc.name, merged);
                    let widened = self.packed_intervals.get(desc.name).is_none_or(|p| {
                        merged.effective_first() < p.effective_first()
                            || merged.effective_last() > p.effective_last()
                    });
                    if widened {
                        self.needs_repack = true;
                    }
                }
            }
        }

        if !self.needs_repack || self.observed_intervals.is_empty() {
            return Ok(());
        }
        self.repack(device, deletions, retire_tl, extend_lifetimes)
    }

    fn repack(
        &mut self,
        device: &Arc<VulkanDevice>,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
        extend_lifetimes: bool,
    ) -> Result<()> {
        self.epoch += 1;
        let epoch = self.epoch;

        for (_, (buf, _, key)) in self.packed.drain() {
            self.cache.release(key, buf, epoch);
        }
        for (_, old_buf) in self.standalone.drain() {
            deletions.push(retire_tl, old_buf);
        }

        let active_specs: Vec<TransientBufferDesc> = self
            .specs
            .iter()
            .copied()
            .filter(|s| self.observed_intervals.contains_key(s.name))
            .collect();
        if active_specs.is_empty() {
            for old_heap in self.heaps.drain(..) {
                let old_id = old_heap.allocation_id();
                for stale in self.cache.evict_where(|k| k.heap_alloc_id == old_id) {
                    deletions.push(retire_tl, stale);
                }
                deletions.push(retire_tl, old_heap);
            }
            self.needs_repack = false;
            self.physical_bytes = 0;
            self.saved_bytes = 0;
            self.gantt.clear();
            return Ok(());
        }

        let mut unbound: Vec<Option<TransientBuffer<'_>>> = Vec::with_capacity(active_specs.len());
        let mut pack_specs: Vec<IntervalPackSpec> = Vec::with_capacity(active_specs.len());
        let mut intervals: Vec<TransientInterval> = Vec::with_capacity(active_specs.len());
        for desc in &active_specs {
            let req_key = BufferReqKey {
                size: desc.size,
                usage: desc.usage,
            };
            let (req, pending_buf) = if let Some(&cached) = self.mem_req_cache.get(&req_key) {
                (cached, None)
            } else {
                let tb = TransientBuffer::new(device, desc.name, desc.size, desc.usage)?;
                let req = CachedMemReq {
                    size: tb.size_bytes(),
                    alignment: tb.alignment_bytes(),
                    memory_type_bits: tb.memory_type_bits(),
                };
                self.mem_req_cache.insert(req_key, req);
                (req, Some(tb))
            };
            let iv = if extend_lifetimes {
                TransientInterval::new(0, usize::MAX, true)
            } else {
                self.observed_intervals[desc.name]
            };
            pack_specs.push(IntervalPackSpec {
                size: req.size,
                alignment: req.alignment,
                memory_type_bits: req.memory_type_bits,
                interval: iv,
            });
            intervals.push(iv);
            unbound.push(pending_buf);
        }

        let packed = pack_transient_intervals(&pack_specs);
        let heap_count = packed.heap_sizes.len();
        let mut bucket_align = vec![1u64; heap_count];
        let mut bucket_bits = vec![u32::MAX; heap_count];
        for (idx, p) in packed.placements.iter().enumerate() {
            let hi = p.heap_id as usize;
            bucket_align[hi] = bucket_align[hi].max(pack_specs[idx].alignment.max(1));
            bucket_bits[hi] &= pack_specs[idx].memory_type_bits;
        }

        let mut selected_heaps: Vec<Arc<TransientMemoryHeap>> = Vec::with_capacity(heap_count);
        for hi in 0..heap_count {
            let needed = packed.heap_sizes[hi].max(4096);
            let req_bits = bucket_bits[hi];
            let existing = self
                .heaps
                .get(hi)
                .filter(|h| {
                    h.linear && h.size_bytes >= needed && (h.memory_type_bits & req_bits) != 0
                })
                .cloned();
            let heap = if let Some(h) = existing {
                h
            } else {
                let name = format!("RdgTransientBufferHeap_{hi}");
                let fresh = TransientMemoryHeap::allocate_raw(
                    device,
                    &name,
                    needed,
                    bucket_align[hi],
                    req_bits,
                    true,
                )?;
                if hi < self.heaps.len() {
                    let old_heap = std::mem::replace(&mut self.heaps[hi], Arc::clone(&fresh));
                    let old_id = old_heap.allocation_id();
                    for stale in self.cache.evict_where(|k| k.heap_alloc_id == old_id) {
                        deletions.push(retire_tl, stale);
                    }
                    deletions.push(retire_tl, old_heap);
                } else {
                    self.heaps.push(Arc::clone(&fresh));
                }
                fresh
            };
            selected_heaps.push(heap);
        }
        if self.heaps.len() > heap_count {
            for old_heap in self.heaps.drain(heap_count..) {
                let old_id = old_heap.allocation_id();
                for stale in self.cache.evict_where(|k| k.heap_alloc_id == old_id) {
                    deletions.push(retire_tl, stale);
                }
                deletions.push(retire_tl, old_heap);
            }
        }

        self.packed_intervals.clear();
        let mut gantt = Vec::with_capacity(active_specs.len());
        for (idx, desc) in active_specs.iter().enumerate() {
            let p = packed.placements[idx];
            let heap = &selected_heaps[p.heap_id as usize];
            let region = RdgAliasRegion {
                heap_id: BUFFER_HEAP_ID_BASE + p.heap_id,
                byte_start: p.byte_start,
                byte_end: p.byte_end,
            };
            let key = PlacedBufferKey {
                size: desc.size,
                usage: desc.usage,
                heap_alloc_id: heap.allocation_id(),
                byte_start: p.byte_start,
            };
            let buf = if let Some(cached) = self.cache.acquire(&key) {
                cached
            } else {
                let pending = match unbound[idx].take() {
                    Some(tb) => tb,
                    None => TransientBuffer::new(device, desc.name, desc.size, desc.usage)?,
                };
                pending
                    .at_offset(p.byte_start)
                    .bind_into_heap(Arc::clone(heap))?
            };
            self.packed.insert(desc.name, (buf, region, key));
            self.packed_intervals.insert(desc.name, intervals[idx]);
            let iv = intervals[idx];
            gantt.push(RdgGanttBar {
                name: desc.name.to_string(),
                is_buffer: true,
                heap_id: region.heap_id,
                byte_start: region.byte_start,
                byte_end: region.byte_end,
                first_use: iv.first_use.min(u32::MAX as usize) as u32,
                last_use: iv.last_use.min(u32::MAX as usize) as u32,
                async_start: iv.async_range.map(|(a, _)| a.min(u32::MAX as usize) as u32),
                async_end: iv.async_range.map(|(_, b)| b.min(u32::MAX as usize) as u32),
                external_output: iv.external_output,
            });
        }

        for evicted in self.cache.collect_garbage(epoch) {
            deletions.push(retire_tl, evicted);
        }

        self.physical_bytes = selected_heaps.iter().map(|h| h.size_bytes).sum();
        self.saved_bytes = packed.unaliased_bytes.saturating_sub(self.physical_bytes);
        self.gantt = gantt;
        self.needs_repack = false;
        Ok(())
    }

    pub fn cache_stats(&self) -> (u32, u32) {
        (self.cache.hits, self.cache.misses)
    }
}
