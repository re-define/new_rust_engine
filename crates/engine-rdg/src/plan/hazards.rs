//! Flat subresource slot indexing and per-resource hazard histories (image subresource
//! slots with `ComputeStorageOverlap` waves, and byte-range buffer hazard tracking with
//! commutative atomic overlap).

use crate::{ImageStateTrack, RdgBufferId, RdgBufferRange, RdgImageAccess, RdgImageId, RdgUsage};
use engine_core::system_graph::{AccessHistory, Dependencies};

pub(super) struct Slots {
    /// Prefix sum of `array_layers * mip_levels` per image.
    image_offsets: Vec<usize>,
    image_mips: Vec<usize>,
}

impl Slots {
    pub(super) fn new(images: &[ImageStateTrack]) -> Self {
        let mut image_offsets = Vec::with_capacity(images.len() + 1);
        let mut image_mips = Vec::with_capacity(images.len());
        image_offsets.push(0);
        for image in images {
            let mips = image.mip_count();
            let layers = image.layer_count();
            image_mips.push(mips);
            image_offsets.push(image_offsets.last().unwrap() + mips * layers);
        }
        Self {
            image_offsets,
            image_mips,
        }
    }

    pub(super) fn total_image_slots(&self) -> usize {
        *self.image_offsets.last().unwrap()
    }

    pub(super) fn image(&self, id: RdgImageId) -> std::ops::Range<usize> {
        let i = id.0 as usize;
        self.image_offsets[i]..self.image_offsets[i + 1]
    }

    pub(super) fn image_slots(
        &self,
        images: &[ImageStateTrack],
        a: RdgImageAccess,
    ) -> impl Iterator<Item = usize> + use<> {
        let i = a.id.0 as usize;
        let base = self.image_offsets[i];
        let stride = self.image_mips[i];
        let (mb, me) = a.resolved_mip_range(stride as u32);
        let (lb, le) = a.resolved_layer_range(images[i].layer_count() as u32);
        (lb..le).flat_map(move |layer| {
            let row = base + (layer as usize) * stride;
            (mb..me).map(move |mip| row + mip as usize)
        })
    }

    pub(super) fn buffer(&self, id: RdgBufferId) -> usize {
        self.total_image_slots() + id.0 as usize
    }
}

/// Subresource image hazard tracker supporting disjoint-pixel `ComputeStorageOverlap` waves
/// (e.g., 7 material shading bins writing disjoint pixels of `GBuf`) without false WAW edges,
/// while preserving exact RAW/WAR/WAW serialization against non-overlap accesses.
#[derive(Default)]
pub(super) struct ImageSlotHistory {
    writers: Vec<usize>,
    readers: Vec<usize>,
    overlap_deps: Vec<usize>,
    in_overlap: bool,
}

impl ImageSlotHistory {
    pub(super) fn access(&mut self, deps: &mut Dependencies, pass: usize, usage: RdgUsage) {
        let is_overlap = usage == RdgUsage::ComputeStorageOverlap;
        let is_write = usage.is_write();
        if is_overlap {
            if !self.in_overlap {
                self.overlap_deps.clear();
                self.overlap_deps.append(&mut self.writers);
                self.overlap_deps.append(&mut self.readers);
                self.in_overlap = true;
            }
            for &prev in &self.overlap_deps {
                if prev != pass {
                    deps.add(prev, pass);
                }
            }
            if !self.writers.contains(&pass) {
                self.writers.push(pass);
            }
        } else if is_write {
            self.in_overlap = false;
            self.overlap_deps.clear();
            for prev in self.writers.drain(..) {
                if prev != pass {
                    deps.add(prev, pass);
                }
            }
            for reader in self.readers.drain(..) {
                if reader != pass {
                    deps.add(reader, pass);
                }
            }
            self.writers.push(pass);
        } else {
            self.in_overlap = false;
            self.overlap_deps.clear();
            for &prev in &self.writers {
                if prev != pass {
                    deps.add(prev, pass);
                }
            }
            if !self.writers.contains(&pass) && !self.readers.contains(&pass) {
                self.readers.push(pass);
            }
        }
    }
}

/// Range-aware buffer hazard history so disjoint byte-ranges `[0..A)` and `[A..B)`
/// never create false WAW/WAR edges while still tracking exact RAW/WAW/WAR on overlaps.
/// Commutative `ComputeAtomicOverlap` / `GraphicsAtomicOverlap` writers overlap freely with
/// each other and synchronize against non-overlap readers/writers before and after.
#[derive(Default)]
pub(super) struct RangedBufferHistory {
    whole: AccessHistory,
    has_partial: bool,
    has_atomic_overlap: bool,
    /// `(pass_idx, range)` used when a buffer sees partial byte-range or atomic-overlap accesses.
    records: Vec<(usize, RdgBufferRange)>,
}

impl RangedBufferHistory {
    pub(super) fn access(&mut self, deps: &mut Dependencies, pass: usize, range: RdgBufferRange) {
        let is_atomic_overlap = range.usage.is_atomic_overlap();
        let is_write = range.usage.is_write();
        if !self.has_partial && !self.has_atomic_overlap && !is_atomic_overlap && range.is_whole() {
            self.whole.access(deps, pass, is_write);
            self.records.push((pass, range));
            return;
        }
        if !range.is_whole() {
            self.has_partial = true;
        }
        if is_atomic_overlap {
            self.has_atomic_overlap = true;
        }
        // Pairwise check against prior overlapping accesses on this buffer (bounded per-frame list).
        for &(prev_pass, prev) in &self.records {
            if prev_pass == pass || !prev.overlaps(range) {
                continue;
            }
            if prev.usage.is_atomic_overlap() && is_atomic_overlap {
                // Commutative device-scope atomics (e.g. feedback counters) do not serialize each other.
                continue;
            }
            if prev.usage.is_write() || is_write {
                deps.add(prev_pass, pass);
            }
        }
        self.records.push((pass, range));
    }
}
