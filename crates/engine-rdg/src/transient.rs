//! Backend-agnostic RDG transient lifetime intervals, 1D interval heap packing,
//! UE-style `PlacedResourceCache` with 16-frame GC latency, and 2D Gantt bar descriptors.
//!
//! Zero Vulkan / `engine-rhi-vulkan` dependencies — concrete Vulkan pool binding lives in
//! `gpu_scene::transient_pools`.

use crate::RdgAliasRegion;
use engine_rhi::{BufferUsage, Format, ImageUsage};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// Queue usage bitmask for multi-pipe (`Graphics` + `AsyncCompute` + `Transfer`) aliasing safety.
pub const QUEUE_MASK_GRAPHICS: u8 = 1 << 0;
pub const QUEUE_MASK_ASYNC_COMPUTE: u8 = 1 << 1;
pub const QUEUE_MASK_TRANSFER: u8 = 1 << 2;

/// Align `val` upward to the next multiple of `align` (backend-agnostic helper).
#[inline]
pub const fn align_up_u64(val: u64, align: u64) -> u64 {
    let a = if align == 0 { 1 } else { align };
    val.div_ceil(a) * a
}

/// Inclusive pass/system-order lifetime interval of a transient resource, extended with
/// dual-pipe `(graphics, async_compute)` queue intervals so cross-queue overlap never aliases unsafely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransientInterval {
    pub first_use: usize,
    pub last_use: usize,
    pub external_output: bool,
    pub queue_mask: u8,
    /// Optional inclusive `(first_async, last_async)` execution window on AsyncCompute / Transfer.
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

    /// Merge another interval into the conservative union covering both.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        let first_use = if self.first_use < other.first_use {
            self.first_use
        } else {
            other.first_use
        };
        let last_use = if self.last_use > other.last_use {
            self.last_use
        } else {
            other.last_use
        };
        let async_range = match (self.async_range, other.async_range) {
            (Some((a0, a1)), Some((b0, b1))) => {
                Some((if a0 < b0 { a0 } else { b0 }, if a1 > b1 { a1 } else { b1 }))
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        Self {
            first_use,
            last_use,
            external_output: self.external_output || other.external_output,
            queue_mask: self.queue_mask | other.queue_mask,
            async_range,
        }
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

/// Declarative specification of a single-frame transient GPU buffer managed by `TransientBufferPool`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TransientBufferDesc {
    pub name: &'static str,
    pub size: u64,
    pub usage: BufferUsage,
}

/// Computed logical & Pass-level lifetimes for transient images/buffers in a compiled render graph.
#[derive(Clone, Debug, Default)]
pub struct TransientLifetimePlan {
    pub topology_hash: u64,
    pub product_intervals: HashMap<&'static str, (usize, usize)>,
    /// Products touched by AsyncCompute systems so dual-pipe intervals protect concurrent execution.
    pub async_products: HashSet<&'static str>,
    /// Optional Pass-level exact intervals refined from the compiled `GpuPlan`.
    pub pass_image_intervals: HashMap<&'static str, TransientInterval>,
    pub custom_images: Vec<TransientImageDesc>,
    /// When true (`--rdg-extend-lifetimes`), forces every transient interval to `[0, usize::MAX]`.
    pub extend_lifetimes: bool,
}

impl TransientLifetimePlan {
    /// Compute the lifetime interval for a named transient image.
    /// Prefers exact Pass-level intervals when available (unless `extend_lifetimes` is set),
    /// otherwise falls back to the conservative union of system-level `products` (with dual-pipe
    /// AsyncCompute widening when any product is touched by AsyncCompute).
    pub fn interval_for_image(
        &self,
        name: &'static str,
        products: &[&'static str],
        external_output: bool,
    ) -> Option<TransientInterval> {
        if self.extend_lifetimes {
            return Some(TransientInterval::new(0, usize::MAX, true));
        }
        if let Some(&pass_iv) = self.pass_image_intervals.get(name) {
            return Some(TransientInterval {
                external_output: pass_iv.external_output || external_output,
                ..pass_iv
            });
        }
        self.interval_for(products, external_output)
    }

    /// Compute the conservative union lifetime across all `products` mapped to an image.
    pub fn interval_for(
        &self,
        products: &[&'static str],
        external_output: bool,
    ) -> Option<TransientInterval> {
        if self.extend_lifetimes {
            return Some(TransientInterval::new(0, usize::MAX, true));
        }
        let mut first = usize::MAX;
        let mut last = 0usize;
        let mut found = false;
        let mut touches_async = false;
        for &p in products {
            if let Some(&(a, b)) = self.product_intervals.get(p) {
                first = first.min(a);
                last = last.max(b);
                found = true;
                if self.async_products.contains(p) {
                    touches_async = true;
                }
            }
        }
        found.then(|| {
            let iv = TransientInterval::new(first, last, external_output);
            if touches_async {
                iv.with_async_range(first, last)
            } else {
                iv
            }
        })
    }
}

/// 2D Transient Memory Aliasing Gantt Bar (`Pass Index` horizontal × `Heap Byte Offset` vertical)
/// exported to `FrameTimelineHistory`, Studio UI, and `--system-graphs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RdgGanttBar {
    pub name: String,
    pub is_buffer: bool,
    pub heap_id: u32,
    pub byte_start: u64,
    pub byte_end: u64,
    pub first_use: u32,
    pub last_use: u32,
    pub async_start: Option<u32>,
    pub async_end: Option<u32>,
    pub external_output: bool,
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
/// Automatically partitions resources into the minimum number of Vulkan-compatible
/// `memory_type_bits` heaps, then packs every resource at the lowest aligned byte offset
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
        bucket.indices.sort_unstable_by(|&a, &b| {
            specs[b]
                .size
                .cmp(&specs[a].size)
                .then(
                    specs[a]
                        .interval
                        .effective_first()
                        .cmp(&specs[b].interval.effective_first()),
                )
                .then(a.cmp(&b))
        });

        let mut placed: Vec<(u64, u64, TransientInterval)> =
            Vec::with_capacity(bucket.indices.len());
        let mut heap_end = 0u64;

        for &idx in &bucket.indices {
            let spec = specs[idx];
            let align = spec.alignment.max(1);
            let size = spec.size.max(1);
            unaliased_bytes += size;

            let mut conflicts: Vec<(u64, u64)> = placed
                .iter()
                .filter(|(_, _, iv)| iv.conflicts_with(spec.interval))
                .map(|&(s, e, _)| (s, e))
                .collect();
            conflicts.sort_unstable_by_key(|&(s, _)| s);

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

/// UE `TRHITransientResourceCache`-style Placed Resource hash cache with configurable
/// garbage-collection latency (default 16 cycles) and hit/miss counters.
///
/// Stores a per-key bucket `Vec<(V, u64)>` because multiple disjoint-lifetime aliased
/// resources legitimately share the exact same `(extent, format, usage, heap_id, byte_start)`
/// key — `release` MUST NEVER overwrite/drop an existing live GPU resource in-place!
pub struct PlacedResourceCache<K: Eq + Hash, V> {
    entries: HashMap<K, Vec<(V, u64)>>,
    count: usize,
    gc_latency: u64,
    max_entries: usize,
    pub hits: u32,
    pub misses: u32,
}

impl<K: Eq + Hash, V> Default for PlacedResourceCache<K, V> {
    fn default() -> Self {
        Self::new(64, 16)
    }
}

impl<K: Eq + Hash, V> PlacedResourceCache<K, V> {
    pub fn new(max_entries: usize, gc_latency: u64) -> Self {
        Self {
            entries: HashMap::new(),
            count: 0,
            gc_latency: gc_latency.max(1),
            max_entries: max_entries.max(1),
            hits: 0,
            misses: 0,
        }
    }

    /// Acquire a cached placed resource matching `key`.
    pub fn acquire(&mut self, key: &K) -> Option<V> {
        let remove_key;
        let result = if let Some(bucket) = self.entries.get_mut(key) {
            let val = bucket.pop().map(|(v, _)| v);
            remove_key = bucket.is_empty();
            val
        } else {
            remove_key = false;
            None
        };
        if remove_key {
            self.entries.remove(key);
        }
        if let Some(val) = result {
            self.count -= 1;
            self.hits += 1;
            Some(val)
        } else {
            self.misses += 1;
            None
        }
    }

    /// Return a placed resource to the cache for future reuse without ever dropping
    /// another aliased resource that shares the same placement key.
    pub fn release(&mut self, key: K, value: V, epoch: u64) {
        self.entries.entry(key).or_default().push((value, epoch));
        self.count += 1;
    }

    /// Evict entries older than `gc_latency` epochs (or oldest entries past `max_entries`),
    /// returning evicted values so the caller can retire them through the deferred deletion queue.
    pub fn collect_garbage(&mut self, current_epoch: u64) -> Vec<V> {
        let mut evicted = Vec::new();
        let gc_latency = self.gc_latency;
        self.entries.retain(|_, bucket| {
            let mut i = 0;
            while i < bucket.len() {
                if current_epoch.saturating_sub(bucket[i].1) > gc_latency {
                    let (v, _) = bucket.swap_remove(i);
                    evicted.push(v);
                    self.count -= 1;
                } else {
                    i += 1;
                }
            }
            !bucket.is_empty()
        });
        while self.count > self.max_entries {
            let Some(min_epoch) = self
                .entries
                .values()
                .flat_map(|b| b.iter().map(|(_, e)| *e))
                .min()
            else {
                break;
            };
            let mut removed_one = false;
            self.entries.retain(|_, bucket| {
                if !removed_one
                    && let Some(pos) = bucket.iter().position(|(_, e)| *e == min_epoch)
                {
                    let (v, _) = bucket.swap_remove(pos);
                    evicted.push(v);
                    self.count -= 1;
                    removed_one = true;
                }
                !bucket.is_empty()
            });
            if !removed_one {
                break;
            }
        }
        evicted
    }

    /// Immediately evict all cached entries matching `pred` (e.g. when a physical heap is replaced)
    /// so dead physical heaps are never pinned inside the Placed Resource cache.
    pub fn evict_where(&mut self, mut pred: impl FnMut(&K) -> bool) -> Vec<V> {
        let mut evicted = Vec::new();
        let mut keep = HashMap::with_capacity(self.entries.len());
        for (k, bucket) in self.entries.drain() {
            if pred(&k) {
                self.count -= bucket.len();
                evicted.extend(bucket.into_iter().map(|(v, _)| v));
            } else {
                keep.insert(k, bucket);
            }
        }
        self.entries = keep;
        evicted
    }

    pub fn drain_all(&mut self) -> Vec<V> {
        self.count = 0;
        self.entries
            .drain()
            .flat_map(|(_, bucket)| bucket.into_iter().map(|(v, _)| v))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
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
            IntervalPackSpec {
                size: 90_000,
                alignment: 65536,
                memory_type_bits: 0b0010,
                interval: TransientInterval::new(11, 14, false),
            },
        ];
        let res = pack_transient_intervals(&specs);
        assert_eq!(res.heap_sizes.len(), 1);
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
            IntervalPackSpec {
                size: 65536,
                alignment: 4096,
                memory_type_bits: 1,
                interval: TransientInterval::dual_pipe(1, 3, 2, 8, false),
            },
            IntervalPackSpec {
                size: 65536,
                alignment: 4096,
                memory_type_bits: 1,
                interval: TransientInterval::new(5, 7, false),
            },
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

    #[test]
    fn placed_resource_cache_reuses_and_gcs_after_latency() {
        let mut cache = PlacedResourceCache::<u32, &'static str>::new(4, 16);
        assert_eq!(cache.acquire(&1), None);
        assert_eq!(cache.misses, 1);
        cache.release(1, "img_a", 1);
        cache.release(1, "img_b", 1);
        assert_eq!(cache.len(), 2, "duplicate placement keys must never overwrite/drop live entries");
        let first = cache.acquire(&1).unwrap();
        let second = cache.acquire(&1).unwrap();
        assert_ne!(first, second);
        assert_eq!(cache.hits, 2);
        cache.release(1, "img_a", 2);
        assert!(cache.collect_garbage(18).is_empty());
        let evicted = cache.collect_garbage(19);
        assert_eq!(evicted, vec!["img_a"]);
    }
}
