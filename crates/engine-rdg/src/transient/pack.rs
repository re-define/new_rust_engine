//! Pure, backend-agnostic 1D lifetime-interval heap bin-packer for transient images and buffers.

use super::TransientInterval;
use crate::RdgAliasRegion;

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
/// Automatically partitions resources into the minimum number of compatible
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
    let mut conflicts: Vec<(u64, u64)> = Vec::new();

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

            conflicts.clear();
            conflicts.extend(
                placed
                    .iter()
                    .filter(|(_, _, iv)| iv.conflicts_with(spec.interval))
                    .map(|&(s, e, _)| (s, e)),
            );
            conflicts.sort_unstable_by_key(|&(s, _)| s);

            let mut candidate = 0u64;
            for &(c_start, c_end) in &conflicts {
                let start = candidate.next_multiple_of(align);
                let end = start + size;
                if end <= c_start {
                    break;
                }
                if start < c_end {
                    candidate = candidate.max(c_end);
                }
            }
            let start = candidate.next_multiple_of(align);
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
