//! Vulkan physical backing for RDG dynamic transient image & buffer aliasing pools,
//! featuring persistent pooled `TransientMemoryHeap`s, UE `TRHITransientResourceCache`-style
//! Placed Resource caching (16-frame GC), Pass-level interval refinement, and 2D Gantt bars.

use crate::blackboard::RenderImageResource;
use crate::rdg::transient::{
    IntervalPackSpec, PlacedResourceCache, RdgGanttBar, TransientBufferDesc, TransientImageDesc,
    TransientInterval, TransientLifetimePlan, pack_transient_intervals,
};
use crate::rdg::{GpuSystemGraph, ObservedPassLifetimes, RdgAliasRegion};
use crate::signals::ComputeBuffer;
use anyhow::Result;
use engine_rhi::{BufferUsage, Format, ImageLayout, ImageUsage, ImageViewHandle, MemoryLocation};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, MemoryClass, TransientBuffer,
    TransientImage, TransientMemoryHeap, VulkanDevice,
};
use std::collections::HashMap;
use std::sync::Arc;

/// Separate heap ID namespace for aliased transient buffers so image heaps (`0..`)
/// and buffer heaps (`1024..`) never collide in `ResourceFrame::alias_heaps`.
pub const BUFFER_HEAP_ID_BASE: u32 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PlacedImageKey {
    extent: [u32; 2],
    format: Format,
    usage: ImageUsage,
    mip_levels: u32,
    per_mip_views: bool,
    heap_alloc_id: u64,
    byte_start: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PlacedBufferKey {
    size: u64,
    usage: BufferUsage,
    heap_alloc_id: u64,
    byte_start: u64,
}

/// One allocated transient target inside `TransientTargetPool`.
pub struct AllocatedTransient {
    pub name: &'static str,
    pub image: GpuImage,
    pub mip_views: Vec<ImageViewHandle>,
    pub sampled_slot: u32,
    pub storage_slot: u32,
    pub mip_sampled_slots: Vec<u32>,
    pub mip_storage_slots: Vec<u32>,
    pub region: RdgAliasRegion,
    key: PlacedImageKey,
}

impl AllocatedTransient {
    pub fn as_rdg_resource(&self) -> RenderImageResource {
        let sampled = if !self.mip_sampled_slots.is_empty() {
            self.mip_sampled_slots[0]
        } else {
            self.sampled_slot
        };
        let storage = if !self.mip_storage_slots.is_empty() {
            self.mip_storage_slots[0]
        } else {
            self.storage_slot
        };
        RenderImageResource {
            image: self.image.handle,
            view: self.image.view,
            format: self.image.format,
            aspect: self.image.aspect,
            extent: self.image.extent,
            mip_levels: self.image.mip_levels,
            array_layers: 1,
            sampled_slot: sampled,
            storage_slot: storage,
        }
    }

    fn retire_slots(&self, bindless: &BindlessHeap, retire_tl: u64) {
        if self.sampled_slot != u32::MAX {
            bindless.retire_sampled_image(self.sampled_slot, retire_tl);
        }
        if self.storage_slot != u32::MAX {
            bindless.retire_storage_image(self.storage_slot, retire_tl);
        }
        for &s in &self.mip_sampled_slots {
            bindless.retire_sampled_image(s, retire_tl);
        }
        for &u in &self.mip_storage_slots {
            bindless.retire_storage_image(u, retire_tl);
        }
    }
}

impl Drop for AllocatedTransient {
    fn drop(&mut self) {
        for &view in &self.mip_views {
            if view != ImageViewHandle::null() {
                unsafe { self.image.destroy_mip_view(view) };
            }
        }
    }
}

/// Cached Vulkan memory requirements `(size, alignment, memory_type_bits)` avoiding temporary
/// `VkImage`/`VkBuffer` handle creation/destruction on steady-state repacks.
#[derive(Clone, Copy, Debug)]
struct CachedMemReq {
    size: u64,
    alignment: u64,
    memory_type_bits: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ImageReqKey {
    extent: [u32; 2],
    format: Format,
    usage: ImageUsage,
    mip_levels: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct BufferReqKey {
    size: u64,
    usage: BufferUsage,
}

/// Dynamically packed pool of aliased transient images backed by persistent pooled
/// `TransientMemoryHeap`s, a 16-frame GC `PlacedResourceCache`, and Pass-level observed
/// lifetime interval refinement.
pub struct TransientTargetPool {
    pub topology_hash: u64,
    pub items: Vec<AllocatedTransient>,
    heaps: Vec<Arc<TransientMemoryHeap>>,
    cache: PlacedResourceCache<PlacedImageKey, AllocatedTransient>,
    mem_req_cache: HashMap<ImageReqKey, CachedMemReq>,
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

impl TransientTargetPool {
    pub fn allocate(
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        input_extent: [u32; 2],
        display_extent: [u32; 2],
        descs: &[TransientImageDesc],
        plan: Option<&TransientLifetimePlan>,
    ) -> Result<Self> {
        let mut pool = Self {
            topology_hash: 0,
            items: Vec::new(),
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
        };
        let dummy_del = DeferredDeletionQueue::default();
        pool.repack(
            device,
            bindless,
            &dummy_del,
            input_extent,
            display_extent,
            descs,
            plan,
            0,
        )?;
        Ok(pool)
    }

    /// Clear cached Pass-level observed intervals when the logical system topology changes.
    pub fn reset_observed_intervals(&mut self) {
        self.observed_intervals.clear();
        self.packed_intervals.clear();
        self.last_config_hash = 0;
        self.needs_repack = false;
    }

    /// Refine transient image heap packing using exact Pass-level intervals observed from
    /// the compiled `GpuPlan` (monotonically unioned per config hash to guard intermittent passes).
    #[allow(clippy::too_many_arguments)]
    pub fn observe_and_repack(
        &mut self,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        input_extent: [u32; 2],
        display_extent: [u32; 2],
        descs: &[TransientImageDesc],
        base_plan: &TransientLifetimePlan,
        retire_tl: u64,
        config_hash: u64,
        observed: &ObservedPassLifetimes,
    ) -> Result<()> {
        let extend_lifetimes = base_plan.extend_lifetimes;
        let mode_changed =
            self.last_config_hash != config_hash || self.last_extend != extend_lifetimes;
        if mode_changed {
            self.observed_intervals.clear();
            self.last_config_hash = config_hash;
            self.last_extend = extend_lifetimes;
            self.needs_repack = true;
        }
        if extend_lifetimes {
            self.needs_repack = false;
            return Ok(());
        }
        for desc in descs {
            if let Some(&obs) = observed.image_intervals.get(desc.name) {
                let obs = TransientInterval {
                    external_output: obs.external_output || desc.external_output,
                    ..obs
                };
                let merged = match self.observed_intervals.get(desc.name).copied() {
                    Some(prev) => prev.union(obs),
                    None => obs,
                };
                if self.observed_intervals.get(desc.name).copied() != Some(merged) {
                    self.observed_intervals.insert(desc.name, merged);
                    if self.packed_intervals.get(desc.name).copied() != Some(merged) {
                        self.needs_repack = true;
                    }
                }
            }
        }
        if !self.needs_repack || self.observed_intervals.is_empty() {
            return Ok(());
        }
        let mut refined = base_plan.clone();
        refined.pass_image_intervals = self.observed_intervals.clone();
        self.repack(
            device,
            bindless,
            deletions,
            input_extent,
            display_extent,
            descs,
            Some(&refined),
            retire_tl,
        )?;
        self.needs_repack = false;
        Ok(())
    }

    /// Repack transient images in place using persistent pooled physical heaps and
    /// `PlacedResourceCache` (avoids reallocating `VkDeviceMemory` or `VkImage` on hit!).
    #[allow(clippy::too_many_arguments)]
    pub fn repack(
        &mut self,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        input_extent: [u32; 2],
        display_extent: [u32; 2],
        descs: &[TransientImageDesc],
        plan: Option<&TransientLifetimePlan>,
        retire_tl: u64,
    ) -> Result<()> {
        self.epoch += 1;
        let epoch = self.epoch;
        // Return current active items into the Placed Resource cache so identical placements reuse instantly!
        for item in self.items.drain(..) {
            let key = item.key;
            self.cache.release(key, item, epoch);
        }

        // 1. Resolve Vulkan memory requirements (hitting `mem_req_cache` on steady-state repacks
        //    so zero temporary `VkImage` handles are created/destroyed when placements hit cache!).
        let mut unbound: Vec<Option<TransientImage<'_>>> = Vec::with_capacity(descs.len());
        let mut specs: Vec<IntervalPackSpec> = Vec::with_capacity(descs.len());
        let mut resolved_meta: Vec<([u32; 2], u32, ImageUsage)> = Vec::with_capacity(descs.len());
        let fallback_last = descs.len().max(1);
        for desc in descs {
            let ext = desc.extent.resolve(input_extent, display_extent);
            let mips = desc.resolved_mips(ext);
            let usage = desc.usage | ImageUsage::TRANSFER_DST;
            let req_key = ImageReqKey {
                extent: ext,
                format: desc.format,
                usage,
                mip_levels: mips,
            };
            let (req, pending_img) = if let Some(&cached) = self.mem_req_cache.get(&req_key) {
                (cached, None)
            } else {
                let img = TransientImage::color_2d(device, desc.name, ext, desc.format, usage, mips)?;
                let req = CachedMemReq {
                    size: img.size_bytes(),
                    alignment: img.alignment_bytes(),
                    memory_type_bits: img.memory_type_bits(),
                };
                self.mem_req_cache.insert(req_key, req);
                (req, Some(img))
            };
            let interval = plan
                .and_then(|p| p.interval_for_image(desc.name, desc.products, desc.external_output))
                .unwrap_or(TransientInterval::new(
                    0,
                    fallback_last,
                    desc.external_output,
                ));
            specs.push(IntervalPackSpec {
                size: req.size,
                alignment: req.alignment,
                memory_type_bits: req.memory_type_bits,
                interval,
            });
            resolved_meta.push((ext, mips, usage));
            unbound.push(pending_img);
        }

        // 2. Pack all images automatically via 1D dual-pipe interval bin-packing.
        let packed = pack_transient_intervals(&specs);
        let heap_count = packed.heap_sizes.len();

        // 3. Match or grow persistent pooled physical heaps for each packed bucket.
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
            let existing = self
                .heaps
                .get(hi)
                .filter(|h| {
                    !h.linear && h.size_bytes >= needed && (h.memory_type_bits & req_bits) != 0
                })
                .cloned();
            let heap = if let Some(h) = existing {
                h
            } else {
                let name = format!("RdgTransientImageHeap_{hi}");
                let fresh = TransientMemoryHeap::allocate_raw(
                    device,
                    &name,
                    needed,
                    bucket_align[hi],
                    req_bits,
                    false,
                )?;
                if hi < self.heaps.len() {
                    let old_heap = std::mem::replace(&mut self.heaps[hi], Arc::clone(&fresh));
                    let old_id = old_heap.allocation_id();
                    for stale in self.cache.evict_where(|k| k.heap_alloc_id == old_id) {
                        stale.retire_slots(bindless, retire_tl);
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
        // Reclaim surplus physical heaps when peak transient bucket count shrinks.
        if self.heaps.len() > heap_count {
            for old_heap in self.heaps.drain(heap_count..) {
                let old_id = old_heap.allocation_id();
                for stale in self.cache.evict_where(|k| k.heap_alloc_id == old_id) {
                    stale.retire_slots(bindless, retire_tl);
                    deletions.push(retire_tl, stale);
                }
                deletions.push(retire_tl, old_heap);
            }
        }

        // 4. Acquire cached Placed images or bind newly placed `TransientImage`s into the pooled heaps.
        let ro = ImageLayout::ShaderReadOnlyOptimal;
        let mut items = Vec::with_capacity(descs.len());
        let mut gantt = Vec::with_capacity(descs.len());
        for (idx, desc) in descs.iter().enumerate() {
            let p = packed.placements[idx];
            let heap = &selected_heaps[p.heap_id as usize];
            let (ext, mips, usage) = resolved_meta[idx];
            let key = PlacedImageKey {
                extent: ext,
                format: desc.format,
                usage,
                mip_levels: mips,
                per_mip_views: desc.per_mip_views,
                heap_alloc_id: heap.allocation_id(),
                byte_start: p.byte_start,
            };
            let item = if let Some(mut cached) = self.cache.acquire(&key) {
                cached.name = desc.name;
                cached.region = p.as_rdg_region();
                cached
            } else {
                let pending = match unbound[idx].take() {
                    Some(img) => img,
                    None => {
                        TransientImage::color_2d(device, desc.name, ext, desc.format, usage, mips)?
                    }
                };
                let img = pending
                    .at_offset(p.byte_start)
                    .bind_into_heap(Arc::clone(heap))?;
                let mut mip_views = Vec::new();
                let mut mip_sampled_slots = Vec::new();
                let mut mip_storage_slots = Vec::new();
                let (sampled_slot, storage_slot) = if desc.per_mip_views {
                    for lvl in 0..img.mip_levels {
                        let view = img.create_mip_view(lvl).inspect_err(|_| {
                            for &v in &mip_views {
                                unsafe { img.destroy_mip_view(v) };
                            }
                        })?;
                        mip_sampled_slots.push(bindless.register_sampled_image(view, ro));
                        mip_storage_slots.push(bindless.register_storage_image(view));
                        mip_views.push(view);
                    }
                    (u32::MAX, u32::MAX)
                } else {
                    (
                        bindless.register_sampled_image(img.view, ro),
                        bindless.register_storage_image(img.view),
                    )
                };
                AllocatedTransient {
                    name: desc.name,
                    image: img,
                    mip_views,
                    sampled_slot,
                    storage_slot,
                    mip_sampled_slots,
                    mip_storage_slots,
                    region: p.as_rdg_region(),
                    key,
                }
            };
            let iv = specs[idx].interval;
            gantt.push(RdgGanttBar {
                name: desc.name.to_string(),
                is_buffer: false,
                heap_id: p.heap_id,
                byte_start: p.byte_start,
                byte_end: p.byte_end,
                first_use: iv.first_use.min(u32::MAX as usize) as u32,
                last_use: iv.last_use.min(u32::MAX as usize) as u32,
                async_start: iv.async_range.map(|(a, _)| a.min(u32::MAX as usize) as u32),
                async_end: iv.async_range.map(|(_, b)| b.min(u32::MAX as usize) as u32),
                external_output: iv.external_output,
            });
            items.push(item);
        }

        // 5. Garbage-collect stale cached images past the 16-cycle latency window.
        for evicted in self.cache.collect_garbage(epoch) {
            evicted.retire_slots(bindless, retire_tl);
            deletions.push(retire_tl, evicted);
        }

        self.topology_hash = plan.map_or(0, |p| p.topology_hash);
        self.packed_intervals.clear();
        for (desc, spec) in descs.iter().zip(&specs) {
            self.packed_intervals.insert(desc.name, spec.interval);
        }
        self.items = items;
        self.physical_bytes = selected_heaps.iter().map(|h| h.size_bytes).sum();
        self.saved_bytes = packed.unaliased_bytes.saturating_sub(self.physical_bytes);
        self.gantt = gantt;
        Ok(())
    }

    pub fn cache_stats(&self) -> (u32, u32) {
        (self.cache.hits, self.cache.misses)
    }

    #[inline]
    pub fn get(&self, index: usize) -> &AllocatedTransient {
        &self.items[index]
    }

    /// Safely retire ALL active and cached bindless slots + GPU images on resize/shutdown.
    pub fn retire(
        mut self,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
    ) {
        for item in &self.items {
            item.retire_slots(bindless, retire_tl);
        }
        for cached in self.cache.drain_all() {
            cached.retire_slots(bindless, retire_tl);
            deletions.push(retire_tl, cached);
        }
        deletions.push(retire_tl, self);
    }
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
    /// - Steady state: returns the aliased `GpuBuffer` packed on the shared linear heap and
    ///   registers its exact `RdgAliasRegion` into RDG.
    /// - Discovery frame (new buffer or size change): allocates a standalone buffer and flags
    ///   `needs_repack` so the next frame aliases it at exact Pass granularity.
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

        // Register or update spec for next-frame Pass-level aliasing pack.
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

        // Reuse or allocate a standalone buffer for this discovery frame.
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
                    // Trigger repack if newly observed lifetime exceeds currently packed interval.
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

        if !self.needs_repack {
            return Ok(());
        }
        // Only pack once we have observed lifetimes for at least 2 transient buffers (otherwise wait 1 frame).
        if self.observed_intervals.is_empty() {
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

        // Return current placed buffers to the 16-frame cache and retire standalone discovery buffers.
        for (_, (buf, _, key)) in self.packed.drain() {
            self.cache.release(key, buf, epoch);
        }
        for (_, old_buf) in self.standalone.drain() {
            deletions.push(retire_tl, old_buf);
        }

        // Only pack specs that actually appeared in the current configuration's observed intervals.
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
        // Reclaim surplus physical linear heaps when active buffer count shrinks.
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
