//! Dynamic RDG transient image declaration and automatic 1D lifetime-interval heap aliasing.
//!
//! Replaces hardcoded `RdgTransientHeap_A/B/C/D` groupings and manual `with_target_reuse`
//! ordering hints with an automatic interval bin-packer driven directly by the compiled
//! `RenderSystemGraph` producer/consumer order. Any built-in feature or external plugin
//! can extend target lifetimes or declare new transient images without touching core code.

use crate::blackboard::RenderImageResource;
use crate::rdg::RdgAliasRegion;
use anyhow::Result;
use engine_rhi::{Format, ImageLayout, ImageUsage, ImageViewHandle};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuImage, TransientImage, VulkanDevice, align_up_u64,
};
use std::collections::HashMap;
use std::sync::Arc;

/// Queue usage bitmask for dual-pipe (`Graphics` + `AsyncCompute`) transient aliasing safety.
pub const QUEUE_MASK_GRAPHICS: u8 = 1 << 0;
pub const QUEUE_MASK_ASYNC_COMPUTE: u8 = 1 << 1;

/// Inclusive system-order lifetime interval of a transient resource, extended with dual-pipe
/// `(graphics, async_compute)` queue intervals so cross-queue overlap never aliases unsafely.
///
/// If `external_output` is true, the image must remain intact until end-of-frame
/// (present/readback), so its effective end is unbounded (`usize::MAX`): earlier
/// finished targets may still alias with it, while no later target may overwrite it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransientInterval {
    pub first_use: usize,
    pub last_use: usize,
    pub external_output: bool,
    pub queue_mask: u8,
    /// Optional inclusive `(first_async, last_async)` execution window on the AsyncCompute pipe.
    pub async_range: Option<(usize, usize)>,
}

impl TransientInterval {
    #[inline]
    pub const fn new(first_use: usize, last_use: usize, external_output: bool) -> Self {
        Self {
            first_use,
            last_use,
            external_output,
            queue_mask: QUEUE_MASK_GRAPHICS,
            async_range: None,
        }
    }

    /// Construct a dual-pipe transient interval spanning both Graphics and AsyncCompute passes.
    #[inline]
    pub const fn dual_pipe(
        first_use: usize,
        last_use: usize,
        async_first: usize,
        async_last: usize,
        external_output: bool,
    ) -> Self {
        Self {
            first_use,
            last_use,
            external_output,
            queue_mask: QUEUE_MASK_GRAPHICS | QUEUE_MASK_ASYNC_COMPUTE,
            async_range: Some((async_first, async_last)),
        }
    }

    /// Attach or widen an AsyncCompute execution window on this interval.
    #[inline]
    pub const fn with_async_range(mut self, async_first: usize, async_last: usize) -> Self {
        self.queue_mask |= QUEUE_MASK_ASYNC_COMPUTE;
        self.async_range = Some(match self.async_range {
            Some((a, b)) => (
                if async_first < a { async_first } else { a },
                if async_last > b { async_last } else { b },
            ),
            None => (async_first, async_last),
        });
        self
    }

    #[inline]
    pub const fn effective_first(self) -> usize {
        match self.async_range {
            Some((af, _)) if af < self.first_use => af,
            _ => self.first_use,
        }
    }

    #[inline]
    pub const fn effective_last(self) -> usize {
        if self.external_output {
            usize::MAX
        } else {
            match self.async_range {
                Some((_, al)) if al > self.last_use => al,
                _ => self.last_use,
            }
        }
    }

    #[inline]
    pub const fn touches_async_compute(self) -> bool {
        (self.queue_mask & QUEUE_MASK_ASYNC_COMPUTE) != 0 || self.async_range.is_some()
    }

    /// True iff two transient intervals cannot safely overlap in physical GPU memory across
    /// either the primary graphics timeline or any dual-pipe AsyncCompute execution window.
    #[inline]
    pub const fn conflicts_with(self, other: Self) -> bool {
        let a_start = self.effective_first();
        let a_end = self.effective_last();
        let b_start = other.effective_first();
        let b_end = other.effective_last();
        if a_start <= b_end && b_start <= a_end {
            return true;
        }
        if let (Some((af, al)), Some((bf, bl))) = (self.async_range, other.async_range)
            && af <= bl
            && bf <= al
        {
            return true;
        }
        false
    }
}

/// Resolution policy for a declaratively requested RDG transient image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransientExtent {
    /// Internal render extent (`width x height`).
    FullInput,
    /// Half internal render extent (`(width/2).max(8) x (height/2).max(8)`).
    HalfInput,
    /// Display/output extent after reconstruction.
    Display,
    /// Half display/output extent (e.g., Bloom mip 0).
    HalfDisplay,
    /// Fixed pixel dimensions independent of viewport scale.
    Fixed([u32; 2]),
}

impl TransientExtent {
    pub fn resolve(self, input: [u32; 2], display: [u32; 2]) -> [u32; 2] {
        match self {
            Self::FullInput => input,
            Self::HalfInput => [(input[0] / 2).max(8), (input[1] / 2).max(8)],
            Self::Display => display,
            Self::HalfDisplay => [(display[0] / 2).max(8), (display[1] / 2).max(8)],
            Self::Fixed(ext) => [ext[0].max(1), ext[1].max(1)],
        }
    }
}

/// Declarative specification of a transient color image managed by `TransientTargetPool`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransientImageDesc {
    pub name: &'static str,
    pub extent: TransientExtent,
    pub format: Format,
    pub usage: ImageUsage,
    /// `0` requests a full mip chain clamped to `max_mips`; otherwise explicit mip count.
    pub mip_levels: u32,
    pub max_mips: u32,
    /// Logical product names whose reads/writes determine this image's lifetime interval.
    pub products: &'static [&'static str],
    /// Whether this image is exported at end-of-frame (present/readback).
    pub external_output: bool,
    /// Whether to allocate per-mip single-level views + bindless slots (e.g., Bloom pyramid).
    pub per_mip_views: bool,
}

impl TransientImageDesc {
    pub fn color_2d(
        name: &'static str,
        extent: TransientExtent,
        format: Format,
        usage: ImageUsage,
        products: &'static [&'static str],
    ) -> Self {
        Self {
            name,
            extent,
            format,
            usage,
            mip_levels: 1,
            max_mips: 1,
            products,
            external_output: false,
            per_mip_views: false,
        }
    }

    pub fn resolved_mips(&self, resolved_extent: [u32; 2]) -> u32 {
        if self.mip_levels > 0 {
            self.mip_levels
        } else {
            let max_dim = resolved_extent[0].max(resolved_extent[1]).max(1);
            (max_dim.ilog2() + 1).min(self.max_mips.max(1))
        }
    }
}

/// Computed logical lifetimes for all products in a compiled `RenderSystemGraph`,
/// plus any custom plugin-declared transient images.
#[derive(Clone, Debug, Default)]
pub struct TransientLifetimePlan {
    pub topology_hash: u64,
    pub product_intervals: HashMap<&'static str, (usize, usize)>,
    pub custom_images: Vec<TransientImageDesc>,
}

impl TransientLifetimePlan {
    /// Compute the conservative union lifetime across all `products` mapped to an image.
    /// Returns `None` if no product is referenced by the graph (unused target).
    pub fn interval_for(
        &self,
        products: &[&'static str],
        external_output: bool,
    ) -> Option<TransientInterval> {
        let mut first = usize::MAX;
        let mut last = 0usize;
        let mut found = false;
        for &p in products {
            if let Some(&(a, b)) = self.product_intervals.get(p) {
                first = first.min(a);
                last = last.max(b);
                found = true;
            }
        }
        found.then_some(TransientInterval::new(first, last, external_output))
    }
}

/// Pure, backend-agnostic input to the 1D interval heap packer.
#[derive(Clone, Copy, Debug)]
pub struct IntervalPackSpec {
    pub size: u64,
    pub alignment: u64,
    pub memory_type_bits: u32,
    pub interval: TransientInterval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackedPlacement {
    pub heap_id: u32,
    pub byte_start: u64,
    pub byte_end: u64,
}

impl PackedPlacement {
    #[inline]
    pub const fn as_rdg_region(self) -> RdgAliasRegion {
        RdgAliasRegion {
            heap_id: self.heap_id,
            byte_start: self.byte_start,
            byte_end: self.byte_end,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PackResult {
    pub placements: Vec<PackedPlacement>,
    pub heap_sizes: Vec<u64>,
    pub unaliased_bytes: u64,
    pub physical_bytes: u64,
}

impl PackResult {
    pub fn saved_bytes(&self) -> u64 {
        self.unaliased_bytes.saturating_sub(self.physical_bytes)
    }
}

/// Greedy descending-size first-fit 1D lifetime-interval bin-packer.
///
/// Automatically partitions images into the minimum number of Vulkan-compatible
/// `memory_type_bits` heaps, then packs every image at the lowest aligned byte offset
/// disjoint from all lifetime-conflicting neighbors in its heap.
pub fn pack_transient_intervals(specs: &[IntervalPackSpec]) -> PackResult {
    struct Bucket {
        mem_bits: u32,
        indices: Vec<usize>,
    }
    let mut buckets: Vec<Bucket> = Vec::new();
    for (idx, spec) in specs.iter().enumerate() {
        let bits = if spec.memory_type_bits == 0 {
            u32::MAX
        } else {
            spec.memory_type_bits
        };
        if let Some(bucket) = buckets.iter_mut().find(|b| (b.mem_bits & bits) != 0) {
            bucket.mem_bits &= bits;
            bucket.indices.push(idx);
        } else {
            buckets.push(Bucket {
                mem_bits: bits,
                indices: vec![idx],
            });
        }
    }

    let mut placements = vec![
        PackedPlacement {
            heap_id: 0,
            byte_start: 0,
            byte_end: 0,
        };
        specs.len()
    ];
    let mut heap_sizes = Vec::with_capacity(buckets.len());
    let mut unaliased_bytes = 0u64;
    let mut physical_bytes = 0u64;

    for (heap_idx, bucket) in buckets.iter_mut().enumerate() {
        // Place largest allocations first to minimize fragmentation; break ties deterministically.
        bucket.indices.sort_unstable_by(|&a, &b| {
            specs[b]
                .size
                .cmp(&specs[a].size)
                .then(
                    specs[a]
                        .interval
                        .first_use
                        .cmp(&specs[b].interval.first_use),
                )
                .then(a.cmp(&b))
        });

        // Placed items inside this heap: (byte_start, byte_end, interval).
        let mut placed: Vec<(u64, u64, TransientInterval)> =
            Vec::with_capacity(bucket.indices.len());
        let mut heap_end = 0u64;

        for &idx in &bucket.indices {
            let spec = specs[idx];
            let align = spec.alignment.max(1);
            let size = spec.size.max(1);
            unaliased_bytes += size;

            // Collect all conflicting placed byte ranges, sorted by byte_start.
            let mut conflicts: Vec<(u64, u64)> = placed
                .iter()
                .filter(|(_, _, iv)| iv.conflicts_with(spec.interval))
                .map(|&(s, e, _)| (s, e))
                .collect();
            conflicts.sort_unstable_by_key(|&(s, _)| s);

            // First-fit scan across sorted conflict intervals.
            let mut candidate = 0u64;
            for (c_start, c_end) in conflicts {
                let start = align_up_u64(candidate, align);
                let end = start + size;
                if end <= c_start {
                    break;
                }
                if start < c_end {
                    candidate = candidate.max(c_end);
                }
            }
            let start = align_up_u64(candidate, align);
            let end = start + size;
            placed.push((start, end, spec.interval));
            heap_end = heap_end.max(end);
            placements[idx] = PackedPlacement {
                heap_id: heap_idx as u32,
                byte_start: start,
                byte_end: end,
            };
        }

        heap_sizes.push(heap_end);
        physical_bytes += heap_end;
    }

    PackResult {
        placements,
        heap_sizes,
        unaliased_bytes,
        physical_bytes,
    }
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
            sampled_slot: sampled,
            storage_slot: storage,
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

/// Dynamically packed pool of aliased transient images for one render extent + graph topology.
pub struct TransientTargetPool {
    pub topology_hash: u64,
    pub items: Vec<AllocatedTransient>,
    pub name_to_index: HashMap<&'static str, usize>,
    pub physical_bytes: u64,
    pub unaliased_bytes: u64,
    pub saved_bytes: u64,
    pub heap_count: usize,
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
        // 1. Create all unbound ALIAS VkImages and query exact Vulkan memory requirements.
        let mut unbound: Vec<TransientImage<'_>> = Vec::with_capacity(descs.len());
        let mut specs: Vec<IntervalPackSpec> = Vec::with_capacity(descs.len());
        let fallback_last = descs.len().max(1);
        for desc in descs {
            let ext = desc.extent.resolve(input_extent, display_extent);
            let mips = desc.resolved_mips(ext);
            let img =
                TransientImage::color_2d(device, desc.name, ext, desc.format, desc.usage, mips)?;
            // If no compiled lifetime plan was supplied (e.g., standalone test), conservatively
            // mark all images mutually overlapping so aliasing never causes hazards.
            let interval = plan
                .and_then(|p| p.interval_for(desc.products, desc.external_output))
                .unwrap_or(TransientInterval::new(
                    0,
                    fallback_last,
                    desc.external_output,
                ));
            specs.push(IntervalPackSpec {
                size: img.size_bytes(),
                alignment: img.alignment_bytes(),
                memory_type_bits: img.memory_type_bits(),
                interval,
            });
            unbound.push(img);
        }

        // 2. Pack all images automatically via 1D interval bin-packing.
        let packed = pack_transient_intervals(&specs);
        let heap_count = packed.heap_sizes.len();

        // 3. Group unbound TransientImages by heap_id and bind each heap via TransientImage::bind_vec.
        let mut per_heap: Vec<Vec<(usize, TransientImage<'_>)>> =
            (0..heap_count).map(|_| Vec::new()).collect();
        for (idx, img) in unbound.into_iter().enumerate() {
            let p = packed.placements[idx];
            per_heap[p.heap_id as usize].push((idx, img.at_offset(p.byte_start)));
        }

        let mut bound_images: Vec<Option<GpuImage>> = (0..descs.len()).map(|_| None).collect();
        let mut actual_physical = 0u64;
        let mut actual_unaliased = 0u64;
        for (heap_idx, group) in per_heap.into_iter().enumerate() {
            if group.is_empty() {
                continue;
            }
            let (indices, images): (Vec<usize>, Vec<TransientImage<'_>>) =
                group.into_iter().unzip();
            let heap_name = format!("RdgDynamicTransientHeap_{heap_idx}");
            let (heap, gpu_images) = TransientImage::bind_vec(&heap_name, images)?;
            actual_physical += heap.size_bytes;
            actual_unaliased += heap.unaliased_total_bytes;
            for (idx, gpu_img) in indices.into_iter().zip(gpu_images) {
                bound_images[idx] = Some(gpu_img);
            }
        }

        // 4. Create optional per-mip views and register bindless slots.
        let ro = ImageLayout::ShaderReadOnlyOptimal;
        let mut items = Vec::with_capacity(descs.len());
        let mut name_to_index = HashMap::with_capacity(descs.len());
        for (idx, desc) in descs.iter().enumerate() {
            let image = bound_images[idx]
                .take()
                .expect("every transient image bound");
            let mut mip_views = Vec::new();
            let mut mip_sampled_slots = Vec::new();
            let mut mip_storage_slots = Vec::new();
            let (sampled_slot, storage_slot) = if desc.per_mip_views {
                for lvl in 0..image.mip_levels {
                    let view = image.create_mip_view(lvl).inspect_err(|_| {
                        for &v in &mip_views {
                            unsafe { image.destroy_mip_view(v) };
                        }
                    })?;
                    mip_sampled_slots.push(bindless.register_sampled_image(view, ro));
                    mip_storage_slots.push(bindless.register_storage_image(view));
                    mip_views.push(view);
                }
                (u32::MAX, u32::MAX)
            } else {
                (
                    bindless.register_sampled_image(image.view, ro),
                    bindless.register_storage_image(image.view),
                )
            };
            name_to_index.insert(desc.name, idx);
            items.push(AllocatedTransient {
                name: desc.name,
                image,
                mip_views,
                sampled_slot,
                storage_slot,
                mip_sampled_slots,
                mip_storage_slots,
                region: packed.placements[idx].as_rdg_region(),
            });
        }

        Ok(Self {
            topology_hash: plan.map_or(0, |p| p.topology_hash),
            items,
            name_to_index,
            physical_bytes: actual_physical,
            unaliased_bytes: actual_unaliased,
            saved_bytes: actual_unaliased.saturating_sub(actual_physical),
            heap_count,
        })
    }

    #[inline]
    pub fn get(&self, index: usize) -> &AllocatedTransient {
        &self.items[index]
    }

    #[inline]
    pub fn by_name(&self, name: &str) -> Option<&AllocatedTransient> {
        self.name_to_index.get(name).map(|&i| &self.items[i])
    }

    /// Safely retire this pool's bindless slots and GPU images once `retire_timeline` completes.
    pub fn retire(
        self,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
    ) {
        for item in &self.items {
            if item.sampled_slot != u32::MAX {
                bindless.retire_sampled_image(item.sampled_slot, retire_tl);
            }
            if item.storage_slot != u32::MAX {
                bindless.retire_storage_image(item.storage_slot, retire_tl);
            }
            for &s in &item.mip_sampled_slots {
                bindless.retire_sampled_image(s, retire_tl);
            }
            for &u in &item.mip_storage_slots {
                bindless.retire_storage_image(u, retire_tl);
            }
        }
        deletions.push(retire_tl, self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disjoint_intervals_reuse_byte_zero() {
        let specs = [
            IntervalPackSpec {
                size: 8 * 1024 * 1024,
                alignment: 65536,
                memory_type_bits: 0b1111,
                interval: TransientInterval::new(1, 5, false),
            },
            IntervalPackSpec {
                size: 8 * 1024 * 1024,
                alignment: 65536,
                memory_type_bits: 0b1111,
                interval: TransientInterval::new(6, 10, false),
            },
            IntervalPackSpec {
                size: 4 * 1024 * 1024,
                alignment: 65536,
                memory_type_bits: 0b1111,
                interval: TransientInterval::new(11, 12, true),
            },
        ];
        let res = pack_transient_intervals(&specs);
        assert_eq!(res.heap_sizes.len(), 1);
        assert_eq!(res.physical_bytes, 8 * 1024 * 1024);
        assert_eq!(res.saved_bytes(), 12 * 1024 * 1024);
        assert_eq!(res.placements[0].byte_start, 0);
        assert_eq!(res.placements[1].byte_start, 0);
        assert_eq!(res.placements[2].byte_start, 0);
    }

    #[test]
    fn overlapping_intervals_receive_disjoint_aligned_offsets() {
        let specs = [
            IntervalPackSpec {
                size: 100_000,
                alignment: 65536,
                memory_type_bits: 0b0010,
                interval: TransientInterval::new(1, 10, false),
            },
            IntervalPackSpec {
                size: 200_000,
                alignment: 65536,
                memory_type_bits: 0b0010,
                interval: TransientInterval::new(5, 15, false),
            },
            // Disjoint from item 0, overlaps item 1 -> can fit into item 0's slot!
            IntervalPackSpec {
                size: 90_000,
                alignment: 65536,
                memory_type_bits: 0b0010,
                interval: TransientInterval::new(11, 14, false),
            },
        ];
        let res = pack_transient_intervals(&specs);
        assert_eq!(res.heap_sizes.len(), 1);
        // Item 1 (largest, 200k) placed at [0, 200_000).
        // Item 0 (100k, overlaps item 1) placed at align_up(200_000, 65536) = 262_144.
        // Item 2 (90k, overlaps item 1, disjoint from item 0) reuses 262_144!
        assert_eq!(res.placements[1].byte_start, 0);
        assert_eq!(res.placements[0].byte_start, 262_144);
        assert_eq!(res.placements[2].byte_start, 262_144);
        assert!(
            !res.placements[0]
                .as_rdg_region()
                .overlaps(res.placements[1].as_rdg_region())
        );
        assert!(
            !res.placements[2]
                .as_rdg_region()
                .overlaps(res.placements[1].as_rdg_region())
        );
    }

    #[test]
    fn external_output_cannot_be_overwritten_by_later_target() {
        let specs = [
            IntervalPackSpec {
                size: 1024,
                alignment: 256,
                memory_type_bits: 1,
                interval: TransientInterval::new(5, 6, true),
            },
            IntervalPackSpec {
                size: 1024,
                alignment: 256,
                memory_type_bits: 1,
                interval: TransientInterval::new(7, 8, false),
            },
        ];
        let res = pack_transient_intervals(&specs);
        assert!(
            !res.placements[0]
                .as_rdg_region()
                .overlaps(res.placements[1].as_rdg_region()),
            "later target must not alias external output"
        );
    }

    #[test]
    fn incompatible_memory_types_split_into_separate_heaps() {
        let specs = [
            IntervalPackSpec {
                size: 4096,
                alignment: 256,
                memory_type_bits: 0b0001,
                interval: TransientInterval::new(0, 1, false),
            },
            IntervalPackSpec {
                size: 4096,
                alignment: 256,
                memory_type_bits: 0b0010,
                interval: TransientInterval::new(2, 3, false),
            },
        ];
        let res = pack_transient_intervals(&specs);
        assert_eq!(res.heap_sizes.len(), 2);
        assert_ne!(res.placements[0].heap_id, res.placements[1].heap_id);
    }

    #[test]
    fn dual_pipe_async_range_blocks_unsafe_overlap_and_allows_post_join_reuse() {
        let specs = [
            // Graphics use [1, 3], async compute continues reading until pass 8.
            IntervalPackSpec {
                size: 65536,
                alignment: 4096,
                memory_type_bits: 1,
                interval: TransientInterval::dual_pipe(1, 3, 2, 8, false),
            },
            // Graphics-only pass [5, 7] overlaps the async compute window [2, 8] -> MUST NOT alias!
            IntervalPackSpec {
                size: 65536,
                alignment: 4096,
                memory_type_bits: 1,
                interval: TransientInterval::new(5, 7, false),
            },
            // Post-join pass [9, 12] starts strictly after async join -> safely aliases byte 0!
            IntervalPackSpec {
                size: 65536,
                alignment: 4096,
                memory_type_bits: 1,
                interval: TransientInterval::new(9, 12, false),
            },
        ];
        let res = pack_transient_intervals(&specs);
        assert!(
            !res.placements[0]
                .as_rdg_region()
                .overlaps(res.placements[1].as_rdg_region()),
            "async compute window must protect against concurrent graphics aliasing"
        );
        assert_eq!(res.placements[2].byte_start, res.placements[0].byte_start);
        assert_eq!(res.physical_bytes, 131_072);
        assert_eq!(res.saved_bytes(), 65_536);
    }
}
