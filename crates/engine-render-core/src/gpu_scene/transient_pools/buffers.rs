use super::{BUFFER_HEAP_ID_BASE, CachedMemReq, HeapReconcile, make_gantt_bar, reconcile_heaps};
use crate::rdg::transient::{
    IntervalPackSpec, PackedPlacement, PlacedResourceCache, RdgGanttBar, TransientBufferDesc,
    TransientInterval, pack_transient_intervals,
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

#[cfg(test)]
mod tests;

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

struct ResolvedBufferSpecs {
    unbound: Vec<Option<TransientBuffer<'static>>>,
    pack_specs: Vec<IntervalPackSpec>,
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

    /// Apply the last frame's observations before any packet acquires these buffers.
    pub(crate) fn prepare(
        &mut self,
        device: &Arc<VulkanDevice>,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
        config_hash: u64,
        extend_lifetimes: bool,
    ) -> Result<()> {
        for old_buf in self.retired_standalone.drain(..) {
            deletions.push(retire_tl, old_buf);
        }
        if self.last_config_hash != config_hash {
            self.observed_intervals.clear();
            self.last_config_hash = config_hash;
            self.needs_repack |= !self.packed.is_empty();
        }
        if self.needs_repack {
            self.repack(device, deletions, retire_tl, extend_lifetimes)?;
        }
        Ok(())
    }

    pub(crate) fn observe(&mut self, observed: &ObservedPassLifetimes) {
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
    }

    fn release_packed(&mut self, deletions: &DeferredDeletionQueue, retire_tl: u64) {
        for (_, (buf, region, key)) in self.packed.drain() {
            let index = (region.heap_id - BUFFER_HEAP_ID_BASE) as usize;
            if self
                .heaps
                .get(index)
                .is_some_and(|h| h.allocation_id() == key.heap_alloc_id)
            {
                self.cache.release(key, buf, self.epoch);
            } else {
                deletions.push(retire_tl, buf);
            }
        }
        self.packed_intervals.clear();
        self.saved_bytes = 0;
        self.gantt.clear();
    }

    fn resolve_specs(
        &mut self,
        device: &Arc<VulkanDevice>,
        active_specs: &[TransientBufferDesc],
        extend_lifetimes: bool,
    ) -> Result<ResolvedBufferSpecs> {
        let mut unbound = Vec::with_capacity(active_specs.len());
        let mut pack_specs = Vec::with_capacity(active_specs.len());
        for desc in active_specs {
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
            unbound.push(pending_buf);
        }
        Ok(ResolvedBufferSpecs {
            unbound,
            pack_specs,
        })
    }

    fn repack(
        &mut self,
        device: &Arc<VulkanDevice>,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
        extend_lifetimes: bool,
    ) -> Result<()> {
        let active_specs: Vec<TransientBufferDesc> = self
            .specs
            .iter()
            .copied()
            .filter(|s| self.observed_intervals.contains_key(s.name))
            .collect();
        let resolved = self.resolve_specs(device, &active_specs, extend_lifetimes)?;
        let packed = pack_transient_intervals(&resolved.pack_specs);
        let cache = &mut self.cache;
        reconcile_heaps(
            &mut self.heaps,
            &resolved.pack_specs,
            &packed,
            HeapReconcile {
                device,
                deletions,
                retire_tl,
                linear: true,
                name_prefix: "RdgTransientBufferHeap",
            },
            |old_id| {
                for stale in cache.evict_where(|k| k.heap_alloc_id == old_id) {
                    deletions.push(retire_tl, stale);
                }
            },
        )?;

        self.epoch += 1;
        self.release_packed(deletions, retire_tl);
        for (_, old_buf) in self.standalone.drain() {
            deletions.push(retire_tl, old_buf);
        }
        self.physical_bytes = self.heaps.iter().map(|h| h.size_bytes).sum();
        let result = self.bind_buffers(device, &active_specs, resolved, &packed.placements);
        if result.is_err() {
            // Cache hits in a partial batch can still belong to in-flight packets.
            self.release_packed(deletions, retire_tl);
        }
        for evicted in self.cache.collect_garbage(self.epoch) {
            deletions.push(retire_tl, evicted);
        }
        result?;
        self.saved_bytes = packed.unaliased_bytes.saturating_sub(self.physical_bytes);
        self.needs_repack = false;
        Ok(())
    }

    fn bind_buffers(
        &mut self,
        device: &Arc<VulkanDevice>,
        active_specs: &[TransientBufferDesc],
        mut resolved: ResolvedBufferSpecs,
        placements: &[PackedPlacement],
    ) -> Result<()> {
        self.packed.reserve(active_specs.len());
        self.gantt.reserve(active_specs.len());
        for (idx, desc) in active_specs.iter().enumerate() {
            let p = placements[idx];
            let heap = &self.heaps[p.heap_id as usize];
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
                let pending = match resolved.unbound[idx].take() {
                    Some(tb) => tb,
                    None => TransientBuffer::new(device, desc.name, desc.size, desc.usage)?,
                };
                pending
                    .at_offset(p.byte_start)
                    .bind_into_heap(Arc::clone(heap))?
            };
            self.packed.insert(desc.name, (buf, region, key));
            self.packed_intervals
                .insert(desc.name, resolved.pack_specs[idx].interval);
            self.gantt.push(make_gantt_bar(
                desc.name,
                true,
                region.heap_id,
                region.byte_start,
                region.byte_end,
                resolved.pack_specs[idx].interval,
            ));
        }

        Ok(())
    }

    pub fn cache_stats(&self) -> (u32, u32) {
        (self.cache.hits, self.cache.misses)
    }
}
