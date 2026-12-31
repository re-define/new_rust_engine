//! Per-resource hazard histories for image subresources and byte ranges.

use crate::{RdgBufferRange, RdgUsage};
use engine_core::system_graph::{AccessHistory, Dependencies};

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
        // Passes visit each slot in declaration order. A repeated access by
        // this pass can only be at the end of either active list.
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
            if self.writers.last() != Some(&pass) {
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
            if self.writers.last() != Some(&pass) && self.readers.last() != Some(&pass) {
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
pub(super) struct RangedBufferHistory<'a> {
    whole: AccessHistory,
    keep_prefix: bool,
    ranged: bool,
    records: Vec<(usize, &'a RdgBufferRange)>,
    writes_end: usize,
    non_atomic_end: usize,
}

impl<'a> RangedBufferHistory<'a> {
    /// Only a buffer with a partial or commutative access will ever consult
    /// its range log. Such buffers must retain the preceding whole accesses.
    pub(super) fn for_graph(count: usize, ranges: &'a [RdgBufferRange]) -> Vec<Self> {
        let mut histories: Vec<Self> = (0..count).map(|_| Self::default()).collect();
        for &range in ranges {
            if !range.is_whole() || range.usage.is_atomic_overlap() {
                histories[range.id.0 as usize].keep_prefix = true;
            }
        }
        histories
    }

    pub(super) fn access(
        &mut self,
        deps: &mut Dependencies,
        pass: usize,
        range: &'a RdgBufferRange,
    ) {
        let is_atomic_overlap = range.usage.is_atomic_overlap();
        let is_write = range.usage.is_write();
        if !self.ranged && !is_atomic_overlap && range.is_whole() {
            self.whole.access(deps, pass, is_write);
            if !self.keep_prefix {
                return;
            }
        } else {
            self.ranged = true;
            // Readers can skip a trailing run of readers. Commutative updates
            // can skip a trailing run of atomics, but must still see earlier reads.
            let end = if is_atomic_overlap {
                self.non_atomic_end
            } else if !is_write {
                self.writes_end
            } else {
                self.records.len()
            };
            for &(prev_pass, prev) in &self.records[..end] {
                if prev_pass != pass
                    && (prev.usage.is_write() || is_write)
                    && !(prev.usage.is_atomic_overlap() && is_atomic_overlap)
                    && prev.overlaps(*range)
                {
                    deps.add(prev_pass, pass);
                }
            }
        }
        self.records.push((pass, range));
        if is_write {
            self.writes_end = self.records.len();
        }
        if !is_atomic_overlap {
            self.non_atomic_end = self.records.len();
        }
    }
}
