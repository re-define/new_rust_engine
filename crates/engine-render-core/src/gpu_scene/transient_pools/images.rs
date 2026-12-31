use super::{CachedMemReq, HeapReconcile, make_gantt_bar, reconcile_heaps};
use crate::blackboard::RenderImageResource;
use crate::rdg::transient::{
    IntervalPackSpec, PlacedResourceCache, RdgGanttBar, TransientImageDesc, TransientInterval,
    TransientLifetimePlan, pack_transient_intervals,
};
use crate::rdg::{ObservedPassLifetimes, RdgAliasRegion};
use anyhow::Result;
use engine_rhi::{Format, ImageLayout, ImageUsage, ImageViewHandle, RhiImageBinding};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuImage, TransientImage, TransientMemoryHeap,
    VulkanDevice,
};
use std::collections::HashMap;
use std::sync::Arc;

#[cfg(test)]
mod tests;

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
struct ImageReqKey {
    extent: [u32; 2],
    format: Format,
    usage: ImageUsage,
    mip_levels: u32,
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
    fn has_slots(&self) -> bool {
        self.sampled_slot != u32::MAX || !self.mip_sampled_slots.is_empty()
    }

    fn views(&self) -> &[ImageViewHandle] {
        if self.key.per_mip_views {
            &self.mip_views
        } else {
            std::slice::from_ref(&self.image.view)
        }
    }

    fn adopt_slots(&mut self, bindings: &[RhiImageBinding]) {
        debug_assert!(
            self.views()
                .iter()
                .copied()
                .eq(bindings.iter().map(|b| b.view))
        );
        if self.key.per_mip_views {
            self.mip_sampled_slots
                .extend(bindings.iter().map(|b| b.sampled_slot));
            self.mip_storage_slots
                .extend(bindings.iter().map(|b| b.storage_slot));
        } else {
            self.sampled_slot = bindings[0].sampled_slot;
            self.storage_slot = bindings[0].storage_slot;
        }
    }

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

/// Inputs for repacking [`TransientTargetPool`] in place.
pub struct TransientTargetRepack<'a> {
    pub device: &'a Arc<VulkanDevice>,
    pub bindless: &'a BindlessHeap,
    pub deletions: &'a DeferredDeletionQueue,
    pub input_extent: [u32; 2],
    pub display_extent: [u32; 2],
    pub descs: &'a [TransientImageDesc],
    pub plan: Option<&'a TransientLifetimePlan>,
    pub retire_tl: u64,
}

struct ResolvedImageSpecs {
    unbound: Vec<Option<TransientImage<'static>>>,
    specs: Vec<IntervalPackSpec>,
    meta: Vec<([u32; 2], u32, ImageUsage)>,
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
    pub(in crate::gpu_scene) observed_intervals: HashMap<&'static str, TransientInterval>,
    packed_intervals: HashMap<&'static str, TransientInterval>,
    last_config_hash: u64,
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
        attachments: &mut Vec<RhiImageBinding>,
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
            needs_repack: false,
            epoch: 0,
            physical_bytes: 0,
            saved_bytes: 0,
            gantt: Vec::new(),
        };
        let dummy_del = DeferredDeletionQueue::default();
        pool.repack_with_attachments(
            TransientTargetRepack {
                device,
                bindless,
                deletions: &dummy_del,
                input_extent,
                display_extent,
                descs,
                plan,
                retire_tl: 0,
            },
            attachments,
        )?;
        Ok(pool)
    }

    /// A configuration switch must discard the *previous* refinement before recording
    /// any new passes. A different topology also changes the logical descriptor set.
    pub(in crate::gpu_scene) fn prepare_plan(
        &mut self,
        base: &TransientLifetimePlan,
        config_hash: u64,
    ) -> bool {
        if self.last_config_hash != config_hash {
            self.needs_repack |=
                self.topology_hash != base.topology_hash || !self.observed_intervals.is_empty();
            self.observed_intervals.clear();
            self.last_config_hash = config_hash;
        }
        self.needs_repack
    }

    /// Collect observations only. The packet still references the current descriptors
    /// through readback, parallel recording and queue submission.
    pub(crate) fn observe(&mut self, observed: &ObservedPassLifetimes) {
        for item in &self.items {
            let name = item.name;
            let Some(&pass) = observed.image_intervals.get(name) else {
                continue;
            };
            let packed = self.packed_intervals[name];
            let current = TransientInterval {
                external_output: pass.external_output || packed.external_output,
                ..pass
            };
            let merged = self
                .observed_intervals
                .get(name)
                .map_or(current, |prev| prev.union(current));
            if self.observed_intervals.get(name).copied() != Some(merged) {
                self.observed_intervals.insert(name, merged);
                self.needs_repack |= packed != merged;
            }
        }
    }

    fn resolve_specs(&mut self, req: &TransientTargetRepack<'_>) -> Result<ResolvedImageSpecs> {
        let mut unbound = Vec::with_capacity(req.descs.len());
        let mut specs = Vec::with_capacity(req.descs.len());
        let mut meta = Vec::with_capacity(req.descs.len());
        let fallback_last = req.descs.len().max(1);
        for desc in req.descs {
            let ext = desc.extent.resolve(req.input_extent, req.display_extent);
            let mips = desc.resolved_mips(ext);
            let usage = desc.usage | ImageUsage::TRANSFER_DST;
            let req_key = ImageReqKey {
                extent: ext,
                format: desc.format,
                usage,
                mip_levels: mips,
            };
            let (mem_req, pending_img) = if let Some(&cached) = self.mem_req_cache.get(&req_key) {
                (cached, None)
            } else {
                let img =
                    TransientImage::color_2d(req.device, desc.name, ext, desc.format, usage, mips)?;
                let mem_req = CachedMemReq {
                    size: img.size_bytes(),
                    alignment: img.alignment_bytes(),
                    memory_type_bits: img.memory_type_bits(),
                };
                self.mem_req_cache.insert(req_key, mem_req);
                (mem_req, Some(img))
            };
            let interval = req
                .plan
                .and_then(|p| p.interval_for_image(desc.name, desc.products, desc.external_output))
                .unwrap_or(TransientInterval::new(
                    0,
                    fallback_last,
                    desc.external_output,
                ));
            specs.push(IntervalPackSpec {
                size: mem_req.size,
                alignment: mem_req.alignment,
                memory_type_bits: mem_req.memory_type_bits,
                interval,
            });
            meta.push((ext, mips, usage));
            unbound.push(pending_img);
        }
        Ok(ResolvedImageSpecs {
            unbound,
            specs,
            meta,
        })
    }

    fn bind_placed_image(
        device: &Arc<VulkanDevice>,
        desc: &TransientImageDesc,
        pending: Option<TransientImage<'static>>,
        heap: &Arc<TransientMemoryHeap>,
        placement: crate::rdg::transient::PackedPlacement,
        key: PlacedImageKey,
    ) -> Result<AllocatedTransient> {
        let pending = match pending {
            Some(img) => img,
            None => TransientImage::color_2d(
                device,
                desc.name,
                key.extent,
                key.format,
                key.usage,
                key.mip_levels,
            )?,
        };
        let img = pending
            .at_offset(placement.byte_start)
            .bind_into_heap(Arc::clone(heap))?;
        let mut item = AllocatedTransient {
            name: desc.name,
            image: img,
            mip_views: Vec::new(),
            sampled_slot: u32::MAX,
            storage_slot: u32::MAX,
            mip_sampled_slots: Vec::new(),
            mip_storage_slots: Vec::new(),
            region: placement.as_rdg_region(),
            key,
        };
        if desc.per_mip_views {
            item.mip_views.reserve(item.image.mip_levels as usize);
            for lvl in 0..item.image.mip_levels {
                item.mip_views.push(item.image.create_mip_view(lvl)?);
            }
        }
        Ok(item)
    }

    /// Previous placements can be in flight. Newly bound, unpublished images
    /// own their views via Drop and are safe to discard on a later failure.
    fn release_items(&mut self, req: &TransientTargetRepack<'_>) {
        for item in self.items.drain(..) {
            if !item.has_slots() {
                continue;
            }
            if self
                .heaps
                .get(item.region.heap_id as usize)
                .is_some_and(|h| h.allocation_id() == item.key.heap_alloc_id)
            {
                self.cache.release(item.key, item, self.epoch);
            } else {
                item.retire_slots(req.bindless, req.retire_tl);
                req.deletions.push(req.retire_tl, item);
            }
        }
    }

    /// Repack transient images in place using persistent pooled physical heaps and
    /// `PlacedResourceCache` (avoids reallocating `VkDeviceMemory` or `VkImage` on hit!).
    pub fn repack(&mut self, req: TransientTargetRepack<'_>) -> Result<()> {
        self.repack_with_attachments(req, &mut Vec::new())
    }

    // New viewports publish the guides, persistent targets and initial
    // transient views in one batch. Steady repacks only request cache misses.
    fn publish_images(
        &mut self,
        heap: &BindlessHeap,
        bindings: &mut Vec<RhiImageBinding>,
    ) -> Result<()> {
        let prefix = bindings.len();
        let ro = ImageLayout::ShaderReadOnlyOptimal;
        for item in self.items.iter().filter(|item| !item.has_slots()) {
            bindings.extend(
                item.views()
                    .iter()
                    .map(|&view| RhiImageBinding::paired(view, ro)),
            );
        }
        let result = heap.register_images(bindings);
        if result.is_ok() {
            let mut slots = &bindings[prefix..];
            for item in self.items.iter_mut().filter(|item| !item.has_slots()) {
                let (current, rest) = slots.split_at(item.views().len());
                item.adopt_slots(current);
                slots = rest;
            }
            debug_assert!(slots.is_empty());
        }
        bindings.truncate(prefix);
        result
    }

    fn repack_with_attachments(
        &mut self,
        req: TransientTargetRepack<'_>,
        attachments: &mut Vec<RhiImageBinding>,
    ) -> Result<()> {
        // Keep the current bindings intact until every required heap is available.
        self.needs_repack = true;
        let mut resolved = self.resolve_specs(&req)?;
        let packed = pack_transient_intervals(&resolved.specs);
        let cache = &mut self.cache;
        reconcile_heaps(
            &mut self.heaps,
            &resolved.specs,
            &packed,
            HeapReconcile {
                device: req.device,
                deletions: req.deletions,
                retire_tl: req.retire_tl,
                linear: false,
                name_prefix: "RdgTransientImageHeap",
            },
            |old_id| {
                for stale in cache.evict_where(|k| k.heap_alloc_id == old_id) {
                    stale.retire_slots(req.bindless, req.retire_tl);
                    req.deletions.push(req.retire_tl, stale);
                }
            },
        )?;

        self.epoch += 1;
        self.release_items(&req);
        self.items.reserve(req.descs.len());
        self.packed_intervals.clear();
        self.gantt.clear();
        self.physical_bytes = self.heaps.iter().map(|h| h.size_bytes).sum();
        self.saved_bytes = 0;
        for (idx, desc) in req.descs.iter().enumerate() {
            let p = packed.placements[idx];
            let heap = &self.heaps[p.heap_id as usize];
            let (ext, mips, usage) = resolved.meta[idx];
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
                Self::bind_placed_image(
                    req.device,
                    desc,
                    resolved.unbound[idx].take(),
                    heap,
                    p,
                    key,
                )
                .inspect_err(|_| self.release_items(&req))?
            };
            self.items.push(item);
        }

        for evicted in self.cache.collect_garbage(self.epoch) {
            evicted.retire_slots(req.bindless, req.retire_tl);
            req.deletions.push(req.retire_tl, evicted);
        }

        self.publish_images(req.bindless, attachments)
            .inspect_err(|_| self.release_items(&req))?;
        self.topology_hash = req.plan.map_or(0, |p| p.topology_hash);
        self.gantt.reserve(self.items.len());
        for (item, spec) in self.items.iter().zip(&resolved.specs) {
            self.packed_intervals.insert(item.name, spec.interval);
            self.gantt.push(make_gantt_bar(
                item.name,
                false,
                item.region.heap_id,
                item.region.byte_start,
                item.region.byte_end,
                spec.interval,
            ));
        }
        self.needs_repack = false;
        self.saved_bytes = packed.unaliased_bytes.saturating_sub(self.physical_bytes);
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
        self.retire_slots(bindless, deletions, retire_tl);
        deletions.push(retire_tl, self);
    }

    pub(in crate::gpu_scene) fn retire_slots(
        &mut self,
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
    }
}
