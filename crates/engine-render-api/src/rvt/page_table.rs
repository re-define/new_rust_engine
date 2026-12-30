//! Render-thread `RuntimeVirtualTexture` CPU page table, LRU tile allocator,
//! dirty-rect invalidation, and starvation-free bake job scheduler.

use super::abi::{
    RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES, RvtBakeJob, RvtConfig, RvtDirtyRect, RvtPageKey, RvtStats,
};
use crate::paging::PageLru;
use crate::vt::pack_svt_page_entry;
use std::collections::{HashMap, hash_map::Entry};

/// Page-table entry flag (bit 21, unused by RVT which never performs SVT refinement fade):
/// set iff the resident physical tile was baked with at least one overlapping height/AO-modifying
/// stamp (`SnowFootprint`, `TrackGroove`, or `HeightSculpt`), enabling unstamped tiles (~90–95%)
/// to fast-return on height detail, displacement delta, and foliage trample queries.
pub const RVT_PAGE_FLAG_HAS_HEIGHT_DETAIL: u32 = 1 << 21;

#[derive(Clone, Copy, Debug)]
struct ResidentRvtTile {
    physical_slot: u32,
    /// Frame when this tile transitioned clean -> dirty (`None` = clean).
    /// Preserved across repeated invalidations for starvation-free round-robin aging
    /// during continuous weather/season transitions.
    dirty_frame: Option<u64>,
    last_frame: Option<u64>,
    /// True iff this tile's physical `HeightDisp` atlas contents include a height/AO stamp.
    has_height_detail: bool,
}

/// Runtime Virtual Texture page table, physical tile allocator, dirty-rect invalidator, and baker queue.
pub struct RuntimeVirtualTexture {
    pub rvt_id: u16,
    pub config: RvtConfig,
    mip_count: u8,
    mip_offsets: Vec<usize>,
    /// Linear page table matching `pack_svt_page_entry(phys_tx, phys_ty, resident_mip)` with ancestor fallbacks.
    page_table: Vec<u32>,
    page_table_dirty: bool,
    free_slots: Vec<u32>,
    resident: HashMap<RvtPageKey, ResidentRvtTile>,
    pinned_root: RvtPageKey,
    pub(super) lru: PageLru,
    pending_requests: HashMap<RvtPageKey, (u32, bool)>,
    stats: RvtStats,
}

impl RuntimeVirtualTexture {
    pub fn new(rvt_id: u16, config: RvtConfig) -> Self {
        let mip_count = config.mip_count();
        let mut mip_offsets = Vec::with_capacity(mip_count as usize);
        let mut total_entries = 0usize;
        for m in 0..mip_count {
            mip_offsets.push(total_entries);
            let dim = config.tiles_at_mip(m) as usize;
            total_entries += dim * dim;
        }
        let capacity = config.physical_capacity();
        let mut free_slots: Vec<u32> = (0..capacity).rev().collect();
        let pinned_root = RvtPageKey::new(rvt_id, mip_count - 1, 0, 0);
        let root_slot = free_slots.pop().expect("RVT capacity >= 1");

        let mut rvt = Self {
            rvt_id,
            config,
            mip_count,
            mip_offsets,
            page_table: vec![0u32; total_entries],
            page_table_dirty: true,
            free_slots,
            resident: HashMap::new(),
            pinned_root,
            lru: PageLru::default(),
            pending_requests: HashMap::new(),
            stats: RvtStats {
                physical_capacity: capacity,
                ..Default::default()
            },
        };
        // Pin root tile in physical slot 0 and queue initial root bake.
        rvt.resident.insert(
            pinned_root,
            ResidentRvtTile {
                physical_slot: root_slot,
                dirty_frame: Some(0),
                last_frame: None,
                has_height_detail: false,
            },
        );
        rvt.pending_requests.insert(pinned_root, (u32::MAX, true));
        rvt.rebuild_page_table();
        rvt.stats.pages_resident = 1;
        rvt.stats.pages_dirty_pending = 1;
        rvt
    }

    #[inline]
    fn pack_key_u32(&self, key: RvtPageKey) -> u32 {
        let offset = self.page_index(key.mip, key.tx, key.ty).unwrap_or(0) as u32;
        offset + 1
    }

    #[inline]
    fn unpack_key_u32(&self, raw: u32) -> Option<RvtPageKey> {
        let idx = raw.checked_sub(1)? as usize;
        for m in (0..self.mip_count).rev() {
            let base = self.mip_offsets[m as usize];
            if idx >= base {
                let rel = idx - base;
                let dim = self.config.tiles_at_mip(m) as usize;
                let ty = (rel / dim) as u16;
                let tx = (rel % dim) as u16;
                return Some(RvtPageKey::new(self.rvt_id, m, tx, ty));
            }
        }
        None
    }

    #[inline]
    fn world_rect_uv(&self, min_xz: [f64; 2], max_xz: [f64; 2]) -> ([f64; 2], [f64; 2]) {
        let origin = self.config.world_origin_xz;
        let span = f64::from(self.config.world_size_m).max(1e-3);
        let uv = |world: [f64; 2]| {
            [
                ((world[0] - origin[0]) / span).clamp(0.0, 0.999999),
                ((world[1] - origin[1]) / span).clamp(0.0, 0.999999),
            ]
        };
        (uv(min_xz), uv(max_xz))
    }

    #[inline]
    fn mip_tile_bounds(&self, mip: u8, uv_min: [f64; 2], uv_max: [f64; 2]) -> ([u16; 2], [u16; 2]) {
        let dim = self.config.tiles_at_mip(mip);
        let max_tile = i64::from(dim - 1);
        let axis = |u: f64| ((u * f64::from(dim)).floor() as i64).clamp(0, max_tile) as u16;
        (
            [axis(uv_min[0]), axis(uv_max[0])],
            [axis(uv_min[1]), axis(uv_max[1])],
        )
    }

    #[inline]
    pub fn page_index(&self, mip: u8, tx: u16, ty: u16) -> Option<usize> {
        if mip >= self.mip_count {
            return None;
        }
        let dim = self.config.tiles_at_mip(mip) as usize;
        let x = tx as usize;
        let y = ty as usize;
        if x >= dim || y >= dim {
            return None;
        }
        Some(self.mip_offsets[mip as usize] + y * dim + x)
    }

    #[inline]
    pub fn resolve_page_entry(&self, mip: u8, tx: u16, ty: u16) -> u32 {
        self.page_index(mip, tx, ty)
            .map_or(0, |i| self.page_table[i])
    }

    #[inline]
    pub fn page_table_slice(&self) -> &[u32] {
        &self.page_table
    }

    #[inline]
    pub fn take_page_table_dirty(&mut self) -> bool {
        std::mem::take(&mut self.page_table_dirty)
    }

    #[inline]
    pub fn mark_page_table_dirty(&mut self) {
        self.page_table_dirty = true;
    }

    #[inline]
    pub fn stats(&self) -> RvtStats {
        self.stats
    }

    /// Record a GPU feedback demand for `key` (or mark LRU touch if already resident & clean).
    pub fn request_page(&mut self, key: RvtPageKey, weight: u32, frame: u64) {
        if key.rvt_id != self.rvt_id || self.page_index(key.mip, key.tx, key.ty).is_none() {
            return;
        }
        let is_dirty = if let Some(tile) = self.resident.get_mut(&key) {
            let dirty = tile.dirty_frame.is_some();
            if key != self.pinned_root {
                let prev = tile.last_frame;
                tile.last_frame = Some(frame);
                let raw = self.pack_key_u32(key);
                self.lru.touch(raw, u32::from(key.mip), prev, frame);
            }
            if !dirty {
                return;
            }
            true
        } else {
            false
        };
        self.pending_requests
            .entry(key)
            .and_modify(|(w, d)| {
                *w = (*w).saturating_add(weight.max(1));
                *d |= is_dirty;
            })
            .or_insert((weight.max(1), is_dirty));
    }

    /// Proactively request all pages overlapping a world XZ circle at `min_mip..mip_count`
    /// (mirrors UE6 `FRuntimeVirtualTextureSceneProxy::RequestPreload`).
    pub fn request_preload(&mut self, center_xz: [f64; 2], radius_m: f64, min_mip: u8, frame: u64) {
        let (uv_min, uv_max) = self.world_rect_uv(
            [center_xz[0] - radius_m, center_xz[1] - radius_m],
            [center_xz[0] + radius_m, center_xz[1] + radius_m],
        );
        for mip in min_mip..self.mip_count {
            let ([tx0, tx1], [ty0, ty1]) = self.mip_tile_bounds(mip, uv_min, uv_max);
            let weight = 64u32.saturating_add(u32::from(mip) * 16);
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    self.request_page(RvtPageKey::new(self.rvt_id, mip, tx, ty), weight, frame);
                }
            }
        }
    }

    /// Mark every resident page dirty for zero-flicker in-place re-baking (`DirtyPagesKeptMapped`).
    /// Preserves existing `dirty_frame` timestamps so continuous per-frame weather/season shifts
    /// rotate across all resident tiles without starving fine foreground mips.
    pub fn invalidate_all(&mut self, frame: u64) -> usize {
        for (&key, tile) in &mut self.resident {
            tile.dirty_frame.get_or_insert(frame);
            let prio = if key == self.pinned_root {
                u32::MAX
            } else {
                u32::MAX / 4 + u32::from(key.mip) * 64
            };
            self.pending_requests.entry(key).or_insert((prio, true));
        }
        let count = self.resident.len();
        self.stats.dirty_invalidations_total += count as u64;
        self.stats.pages_dirty_pending = count as u32;
        count
    }

    /// Invalidate all resident pages across all mip levels overlapping `rect` (e.g. terrain/decal/footprint edit).
    /// Recently used pages stay mapped (`RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES`) and re-bake in place;
    /// stale unviewed pages are evicted cleanly to free physical cache slots (UE6 `FlushCache` rule).
    pub fn invalidate_world_rect(&mut self, rect: RvtDirtyRect, frame: u64) -> usize {
        let min_xz = [
            rect.min_world_xz[0].min(rect.max_world_xz[0]),
            rect.min_world_xz[1].min(rect.max_world_xz[1]),
        ];
        let max_xz = [
            rect.min_world_xz[0].max(rect.max_world_xz[0]),
            rect.min_world_xz[1].max(rect.max_world_xz[1]),
        ];
        let origin = self.config.world_origin_xz;
        let span = f64::from(self.config.world_size_m).max(1e-3);
        if max_xz[0] < origin[0]
            || min_xz[0] > origin[0] + span
            || max_xz[1] < origin[1]
            || min_xz[1] > origin[1] + span
        {
            return 0;
        }
        let (uv_min, uv_max) = self.world_rect_uv(min_xz, max_xz);

        let mut invalidated = 0usize;
        let mut evicted_any = false;
        for mip in 0..self.mip_count {
            let ([tx0, tx1], [ty0, ty1]) = self.mip_tile_bounds(mip, uv_min, uv_max);
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    let key = RvtPageKey::new(self.rvt_id, mip, tx, ty);
                    let Entry::Occupied(mut entry) = self.resident.entry(key) else {
                        continue;
                    };
                    let tile = entry.get_mut();
                    let keep_mapped = key == self.pinned_root
                        || tile.last_frame.is_none_or(|lf| {
                            frame.saturating_sub(lf) <= RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES
                        });
                    if keep_mapped {
                        if tile.dirty_frame.is_none() {
                            tile.dirty_frame = Some(frame);
                            self.stats.pages_dirty_pending += 1;
                        }
                        self.pending_requests.insert(key, (u32::MAX / 2, true));
                    } else {
                        let evicted = entry.remove();
                        if let Some(lf) = evicted.last_frame {
                            let raw = self.pack_key_u32(key);
                            self.lru.remove(raw, u32::from(key.mip), lf);
                        }
                        if evicted.dirty_frame.is_some() {
                            self.stats.pages_dirty_pending -= 1;
                        }
                        self.pending_requests.remove(&key);
                        self.free_slots.push(evicted.physical_slot);
                        evicted_any = true;
                    }
                    invalidated += 1;
                }
            }
        }
        if evicted_any {
            self.rebuild_page_table();
            self.stats.pages_resident = self.resident.len() as u32;
        }
        self.stats.dirty_invalidations_total += invalidated as u64;
        debug_assert_eq!(
            self.stats.pages_dirty_pending as usize,
            self.resident
                .values()
                .filter(|t| t.dirty_frame.is_some())
                .count()
        );
        invalidated
    }

    fn allocate_physical_slot(
        &mut self,
        key: RvtPageKey,
        completed_timeline: u64,
    ) -> Option<(u32, Option<u64>)> {
        if let Some(existing) = self.resident.get(&key) {
            return Some((existing.physical_slot, existing.last_frame));
        }
        if let Some(free) = self.free_slots.pop() {
            return Some((free, None));
        }
        let evict_raw = self.lru.take_oldest(completed_timeline, |_| true)?;
        let evict_key = self.unpack_key_u32(evict_raw)?;
        let evicted = self.resident.remove(&evict_key)?;
        if evicted.dirty_frame.is_some() {
            self.stats.pages_dirty_pending -= 1;
        }
        self.stats.pages_evicted_this_frame += 1;
        Some((evicted.physical_slot, None))
    }

    /// Select up to `config.max_bakes_per_frame` highest-priority pages (dirty rebakes & coarser
    /// mips prioritized first), allocate/evict physical slots via LRU, and return bake jobs.
    pub fn begin_frame_bakes(&mut self, frame: u64, completed_timeline: u64) -> Vec<RvtBakeJob> {
        self.stats.pages_baked_this_frame = 0;
        self.stats.pages_evicted_this_frame = 0;
        if self.pending_requests.is_empty() {
            return Vec::new();
        }
        let mut ranked: Vec<(RvtPageKey, u32, bool, u64)> = self
            .pending_requests
            .iter()
            .map(|(&k, &(w, dirty))| {
                let df = self
                    .resident
                    .get(&k)
                    .and_then(|t| t.dirty_frame)
                    .unwrap_or(u64::MAX);
                (k, w, dirty, df)
            })
            .collect();
        // Priority: dirty rebakes first, oldest dirty frame first (starvation-free aging!),
        // then coarser mip first (faster ancestor fill), then demand weight.
        ranked.sort_unstable_by(|a, b| {
            b.2.cmp(&a.2)
                .then(a.3.cmp(&b.3))
                .then(b.0.mip.cmp(&a.0.mip))
                .then(b.1.cmp(&a.1))
                .then(a.0.cmp(&b.0))
        });

        let base_budget = self.config.max_bakes_per_frame.max(1);
        let budget = if self.stats.pages_dirty_pending as usize > base_budget {
            (base_budget * 2).min(32)
        } else {
            base_budget
        };
        let mut jobs = Vec::with_capacity(budget.min(ranked.len()));
        let tpr = self.config.physical_tiles_per_row.max(1);

        for (key, weight, dirty_rebake, _) in ranked.into_iter().take(budget) {
            let Some((slot, prev_frame)) = self.allocate_physical_slot(key, completed_timeline)
            else {
                continue;
            };

            self.pending_requests.remove(&key);
            let prev_height_detail = self.resident.get(&key).is_some_and(|t| t.has_height_detail);
            if let Some(prev) = self.resident.insert(
                key,
                ResidentRvtTile {
                    physical_slot: slot,
                    dirty_frame: None,
                    last_frame: (key != self.pinned_root).then_some(frame),
                    has_height_detail: prev_height_detail,
                },
            ) && prev.dirty_frame.is_some()
            {
                self.stats.pages_dirty_pending -= 1;
            }
            if key != self.pinned_root {
                let raw = self.pack_key_u32(key);
                self.lru.touch(raw, u32::from(key.mip), prev_frame, frame);
            }

            let phys_tx = (slot % tpr) as u16;
            let phys_ty = (slot / tpr) as u16;
            let (world_min_xz, world_max_xz) = key.world_bounds(&self.config);
            let (bordered_min_xz, bordered_max_xz) = key.bordered_world_bounds(&self.config);
            jobs.push(RvtBakeJob {
                key,
                physical_slot: slot,
                phys_tx,
                phys_ty,
                world_min_xz,
                world_max_xz,
                bordered_min_xz,
                bordered_max_xz,
                priority: weight,
                dirty_rebake,
            });
        }

        if !jobs.is_empty() {
            self.rebuild_page_table();
        }
        self.stats.pages_baked_this_frame = jobs.len() as u32;
        self.stats.pages_resident = self.resident.len() as u32;
        debug_assert_eq!(
            self.stats.pages_dirty_pending as usize,
            self.resident
                .values()
                .filter(|t| t.dirty_frame.is_some())
                .count()
        );
        jobs
    }

    /// Update `has_height_detail` strictly for tiles actually scheduled for GPU bake/rebake
    /// this frame, rebuilding the dense page table once if any tile's bit-21 flag changed.
    pub fn update_baked_height_details(&mut self, updates: &[(RvtPageKey, bool)]) {
        let mut changed = false;
        for &(key, has_height_detail) in updates {
            if let Some(tile) = self.resident.get_mut(&key)
                && tile.has_height_detail != has_height_detail
            {
                tile.has_height_detail = has_height_detail;
                changed = true;
            }
        }
        if changed {
            self.rebuild_page_table();
        }
    }

    /// Rebuild the dense mip-chain page table with exact ancestor fallback propagation
    /// so every unbaked high-res page resolves seamlessly to its finest resident ancestor.
    fn rebuild_page_table(&mut self) {
        let tpr = self.config.physical_tiles_per_row.max(1);
        for mip in (0..self.mip_count).rev() {
            let dim = self.config.tiles_at_mip(mip);
            let base = self.mip_offsets[mip as usize];
            let parent_base = if mip + 1 < self.mip_count {
                Some((
                    self.mip_offsets[(mip + 1) as usize],
                    self.config.tiles_at_mip(mip + 1) as usize,
                ))
            } else {
                None
            };
            for ty in 0..dim {
                for tx in 0..dim {
                    let key = RvtPageKey::new(self.rvt_id, mip, tx as u16, ty as u16);
                    let entry = if let Some(tile) = self.resident.get(&key) {
                        let ptx = tile.physical_slot % tpr;
                        let pty = tile.physical_slot / tpr;
                        let mut packed = pack_svt_page_entry(ptx, pty, u32::from(mip));
                        if tile.has_height_detail {
                            packed |= RVT_PAGE_FLAG_HAS_HEIGHT_DETAIL;
                        }
                        packed
                    } else if let Some((pbase, pdim)) = parent_base {
                        self.page_table[pbase + ((ty as usize) >> 1) * pdim + ((tx as usize) >> 1)]
                    } else {
                        0
                    };
                    self.page_table[base + (ty as usize) * (dim as usize) + (tx as usize)] = entry;
                }
            }
        }
        self.page_table_dirty = true;
    }
}
