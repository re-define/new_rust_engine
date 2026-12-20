//! Runtime Virtual Texturing (RVT) page table, dirty-region invalidation, and frame-budgeted
//! tile baker reusing the engine's `136×136` (`128` inner + `4px` border) physical SVT tile cache.
//!
//! Enables zero-runtime-blending terrain multi-layer splatting, road splines, snow/mud footprints,
//! and world-projected decals by baking world-space virtual pages on demand when requested by
//! GPU feedback or invalidated via `RvtDirtyRect`.

use super::pack_svt_page_entry;
use crate::paging::PageLru;
use engine_assets::{SVT_TILE_BORDER, SVT_TILE_INNER, SVT_TILE_STRIDE};
use std::collections::{HashMap, HashSet};

/// Configuration for one Runtime Virtual Texture surface mapped onto a world-space XZ footprint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RvtConfig {
    /// World-space XZ minimum corner covered by virtual UV `(0, 0)` (meters).
    pub world_origin_xz: [f64; 2],
    /// World-space span covered by virtual UV `[0, 1]^2` (meters).
    pub world_size_m: f32,
    /// Virtual mip-0 pixel resolution along each axis (power of two, e.g. `16384` or `32768`).
    pub virtual_resolution: u32,
    /// Physical cache width/height in `136×136` tiles (e.g. `16` -> 256 physical tiles).
    pub physical_tiles_per_row: u32,
    /// Maximum runtime pages baked per frame to bound GPU compute/raster cost.
    pub max_bakes_per_frame: usize,
}

impl Default for RvtConfig {
    fn default() -> Self {
        Self {
            world_origin_xz: [-1024.0, -1024.0],
            world_size_m: 2048.0,
            virtual_resolution: 16_384,
            physical_tiles_per_row: 16,
            max_bakes_per_frame: 8,
        }
    }
}

impl RvtConfig {
    #[inline]
    pub const fn tile_inner_px(&self) -> u32 {
        SVT_TILE_INNER
    }

    #[inline]
    pub const fn tile_border_px(&self) -> u32 {
        SVT_TILE_BORDER
    }

    #[inline]
    pub const fn tile_stride_px(&self) -> u32 {
        SVT_TILE_STRIDE
    }

    #[inline]
    pub fn mip0_tiles(&self) -> u32 {
        (self.virtual_resolution / SVT_TILE_INNER)
            .max(1)
            .next_power_of_two()
    }

    #[inline]
    pub fn mip_count(&self) -> u8 {
        (self.mip0_tiles().ilog2() + 1) as u8
    }

    #[inline]
    pub fn tiles_at_mip(&self, mip: u8) -> u32 {
        (self.mip0_tiles() >> u32::from(mip)).max(1)
    }

    #[inline]
    pub fn physical_capacity(&self) -> u32 {
        self.physical_tiles_per_row.max(1) * self.physical_tiles_per_row.max(1)
    }
}

/// Unique address of one logical Runtime Virtual Texture page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RvtPageKey {
    pub rvt_id: u16,
    pub mip: u8,
    pub tx: u16,
    pub ty: u16,
}

impl RvtPageKey {
    #[inline]
    pub const fn new(rvt_id: u16, mip: u8, tx: u16, ty: u16) -> Self {
        Self {
            rvt_id,
            mip,
            tx,
            ty,
        }
    }

    #[inline]
    pub fn parent(self, max_mip: u8) -> Option<Self> {
        if self.mip >= max_mip {
            return None;
        }
        Some(Self {
            rvt_id: self.rvt_id,
            mip: self.mip + 1,
            tx: self.tx >> 1,
            ty: self.ty >> 1,
        })
    }

    /// World-space XZ bounding box `(min_xz, max_xz)` covered by the inner `128×128` texels of this page.
    pub fn world_bounds(self, cfg: &RvtConfig) -> ([f64; 2], [f64; 2]) {
        let n = cfg.tiles_at_mip(self.mip) as f64;
        let tile_m = f64::from(cfg.world_size_m) / n;
        let min_x = cfg.world_origin_xz[0] + f64::from(self.tx) * tile_m;
        let min_z = cfg.world_origin_xz[1] + f64::from(self.ty) * tile_m;
        ([min_x, min_z], [min_x + tile_m, min_z + tile_m])
    }
}

/// Axis-aligned world-space XZ invalidation box (terrain sculpt, road edit, footprints, decals).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RvtDirtyRect {
    pub min_world_xz: [f64; 2],
    pub max_world_xz: [f64; 2],
}

impl RvtDirtyRect {
    pub fn from_center_radius(center_xz: [f64; 2], radius_m: f64) -> Self {
        let r = radius_m.abs();
        Self {
            min_world_xz: [center_xz[0] - r, center_xz[1] - r],
            max_world_xz: [center_xz[0] + r, center_xz[1] + r],
        }
    }
}

/// Scheduled GPU bake task emitted by `RuntimeVirtualTexture::begin_frame_bakes`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RvtBakeJob {
    pub key: RvtPageKey,
    pub physical_slot: u32,
    pub phys_tx: u16,
    pub phys_ty: u16,
    pub world_min_xz: [f64; 2],
    pub world_max_xz: [f64; 2],
    pub priority: u32,
    pub dirty_rebake: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RvtStats {
    pub physical_capacity: u32,
    pub pages_resident: u32,
    pub pages_dirty_pending: u32,
    pub pages_baked_this_frame: u32,
    pub pages_evicted_this_frame: u32,
    pub dirty_invalidations_total: u64,
}

#[derive(Clone, Copy, Debug)]
struct ResidentRvtTile {
    physical_slot: u32,
    dirty: bool,
    last_frame: Option<u64>,
}

/// Runtime Virtual Texture page table, physical tile allocator, dirty-rect invalidator, and baker queue.
pub struct RuntimeVirtualTexture {
    pub rvt_id: u16,
    pub config: RvtConfig,
    mip_count: u8,
    mip_offsets: Vec<usize>,
    /// Linear page table matching `pack_svt_page_entry(phys_tx, phys_ty, resident_mip)` with ancestor fallbacks.
    page_table: Vec<u32>,
    free_slots: Vec<u32>,
    resident: HashMap<RvtPageKey, ResidentRvtTile>,
    pinned_root: RvtPageKey,
    lru: PageLru,
    pending_requests: HashMap<RvtPageKey, (u32, bool)>,
    dirty_pages: HashSet<RvtPageKey>,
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
            free_slots,
            resident: HashMap::new(),
            pinned_root,
            lru: PageLru::default(),
            pending_requests: HashMap::new(),
            dirty_pages: HashSet::new(),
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
                dirty: true,
                last_frame: None,
            },
        );
        rvt.dirty_pages.insert(pinned_root);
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
    pub fn stats(&self) -> RvtStats {
        self.stats
    }

    /// Record a GPU feedback demand for `key` (or mark LRU touch if already resident & clean).
    pub fn request_page(&mut self, key: RvtPageKey, weight: u32, frame: u64) {
        if key.rvt_id != self.rvt_id || self.page_index(key.mip, key.tx, key.ty).is_none() {
            return;
        }
        if let Some(tile) = self.resident.get_mut(&key) {
            let dirty = tile.dirty;
            if key != self.pinned_root {
                let prev = tile.last_frame;
                tile.last_frame = Some(frame);
                let raw = self.pack_key_u32(key);
                self.lru.touch(raw, u32::from(key.mip), prev, frame);
            }
            if !dirty {
                return;
            }
        }
        let is_dirty = self.dirty_pages.contains(&key);
        self.pending_requests
            .entry(key)
            .and_modify(|(w, d)| {
                *w = (*w).saturating_add(weight.max(1));
                *d |= is_dirty;
            })
            .or_insert((weight.max(1), is_dirty));
    }

    /// Invalidate all resident pages across all mip levels overlapping `rect` (e.g. terrain/decal edit).
    /// Returns the number of resident pages marked dirty and queued for high-priority re-baking.
    pub fn invalidate_world_rect(&mut self, rect: RvtDirtyRect) -> usize {
        let min_x = rect.min_world_xz[0].min(rect.max_world_xz[0]);
        let max_x = rect.min_world_xz[0].max(rect.max_world_xz[0]);
        let min_z = rect.min_world_xz[1].min(rect.max_world_xz[1]);
        let max_z = rect.min_world_xz[1].max(rect.max_world_xz[1]);
        let origin = self.config.world_origin_xz;
        let span = f64::from(self.config.world_size_m).max(1e-3);

        let u0 = ((min_x - origin[0]) / span).clamp(0.0, 1.0);
        let u1 = ((max_x - origin[0]) / span).clamp(0.0, 1.0);
        let v0 = ((min_z - origin[1]) / span).clamp(0.0, 1.0);
        let v1 = ((max_z - origin[1]) / span).clamp(0.0, 1.0);
        if u1 <= u0 && v1 <= v0 && (max_x < origin[0] || min_x > origin[0] + span) {
            return 0;
        }

        let mut invalidated = 0usize;
        for mip in 0..self.mip_count {
            let dim = self.config.tiles_at_mip(mip);
            let tx0 = ((u0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let tx1 = ((u1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty0 = ((v0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty1 = ((v1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    let key = RvtPageKey::new(self.rvt_id, mip, tx, ty);
                    if let Some(tile) = self.resident.get_mut(&key) {
                        tile.dirty = true;
                        self.dirty_pages.insert(key);
                        self.pending_requests.insert(key, (u32::MAX / 2, true));
                        invalidated += 1;
                    }
                }
            }
        }
        self.stats.dirty_invalidations_total += invalidated as u64;
        self.stats.pages_dirty_pending = self.dirty_pages.len() as u32;
        invalidated
    }

    /// Select up to `config.max_bakes_per_frame` highest-priority pages (dirty rebakes & coarser
    /// mips prioritized first), allocate/evict physical slots via LRU, and return bake jobs.
    pub fn begin_frame_bakes(&mut self, frame: u64, completed_timeline: u64) -> Vec<RvtBakeJob> {
        self.stats.pages_baked_this_frame = 0;
        self.stats.pages_evicted_this_frame = 0;
        if self.pending_requests.is_empty() {
            return Vec::new();
        }
        let mut ranked: Vec<(RvtPageKey, u32, bool)> = self
            .pending_requests
            .iter()
            .map(|(&k, &(w, dirty))| (k, w, dirty))
            .collect();
        // Priority: dirty rebakes first, coarser mip first (faster ancestor fill), then demand weight.
        ranked.sort_unstable_by(|a, b| {
            b.2.cmp(&a.2)
                .then(b.0.mip.cmp(&a.0.mip))
                .then(b.1.cmp(&a.1))
                .then(a.0.cmp(&b.0))
        });

        let budget = self.config.max_bakes_per_frame.max(1);
        let mut jobs = Vec::with_capacity(budget.min(ranked.len()));
        let tpr = self.config.physical_tiles_per_row.max(1);

        for (key, weight, dirty_rebake) in ranked.into_iter().take(budget) {
            let slot = if let Some(existing) = self.resident.get(&key) {
                existing.physical_slot
            } else if let Some(free) = self.free_slots.pop() {
                free
            } else if let Some(evict_raw) = self.lru.take_oldest(completed_timeline, |_| true) {
                let Some(evict_key) = self.unpack_key_u32(evict_raw) else {
                    continue;
                };
                if let Some(evicted) = self.resident.remove(&evict_key) {
                    self.dirty_pages.remove(&evict_key);
                    self.stats.pages_evicted_this_frame += 1;
                    evicted.physical_slot
                } else {
                    continue;
                }
            } else {
                continue;
            };

            self.pending_requests.remove(&key);
            let prev_frame = self.resident.get(&key).and_then(|t| t.last_frame);
            self.resident.insert(
                key,
                ResidentRvtTile {
                    physical_slot: slot,
                    dirty: false,
                    last_frame: (key != self.pinned_root).then_some(frame),
                },
            );
            self.dirty_pages.remove(&key);
            if key != self.pinned_root {
                let raw = self.pack_key_u32(key);
                self.lru.touch(raw, u32::from(key.mip), prev_frame, frame);
            }

            let phys_tx = (slot % tpr) as u16;
            let phys_ty = (slot / tpr) as u16;
            let (world_min_xz, world_max_xz) = key.world_bounds(&self.config);
            jobs.push(RvtBakeJob {
                key,
                physical_slot: slot,
                phys_tx,
                phys_ty,
                world_min_xz,
                world_max_xz,
                priority: weight,
                dirty_rebake,
            });
        }

        if !jobs.is_empty() {
            self.rebuild_page_table();
        }
        self.stats.pages_baked_this_frame = jobs.len() as u32;
        self.stats.pages_resident = self.resident.len() as u32;
        self.stats.pages_dirty_pending = self.dirty_pages.len() as u32;
        jobs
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
                        pack_svt_page_entry(ptx, pty, u32::from(mip))
                    } else if let Some((pbase, pdim)) = parent_base {
                        self.page_table[pbase + ((ty as usize) >> 1) * pdim + ((tx as usize) >> 1)]
                    } else {
                        0
                    };
                    self.page_table[base + (ty as usize) * (dim as usize) + (tx as usize)] = entry;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rvt_ancestor_fallback_dirty_invalidation_and_lru_eviction() {
        let cfg = RvtConfig {
            world_origin_xz: [0.0, 0.0],
            world_size_m: 1024.0,
            virtual_resolution: 512,   // 4x4 mip0 tiles -> 3 mips (4, 2, 1)
            physical_tiles_per_row: 2, // 4 physical slots total (1 pinned root + 3 LRU)
            max_bakes_per_frame: 4,
        };
        assert_eq!(cfg.mip0_tiles(), 4);
        assert_eq!(cfg.mip_count(), 3);

        let mut rvt = RuntimeVirtualTexture::new(0, cfg);
        // Frame 1: bake pinned root (mip 2).
        let root_jobs = rvt.begin_frame_bakes(1, 0);
        assert_eq!(root_jobs.len(), 1);
        assert_eq!(root_jobs[0].key.mip, 2);

        // Unbaked mip 0 tile resolves smoothly to resident root ancestor (mip 2).
        let fallback_entry = rvt.resolve_page_entry(0, 1, 1);
        assert_ne!(fallback_entry & (1 << 20), 0);
        assert_eq!((fallback_entry >> 16) & 0xF, 2);

        // Request 3 fine tiles at mip 0 and bake them.
        for tx in 0..3 {
            rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 10, 2);
        }
        let jobs = rvt.begin_frame_bakes(2, 1);
        assert_eq!(jobs.len(), 3);
        assert_eq!(rvt.stats().pages_resident, 4);
        let fine_entry = rvt.resolve_page_entry(0, 0, 0);
        assert_eq!((fine_entry >> 16) & 0xF, 0);

        // Invalidate world region covering tile (0, 0) at mip 0 (0..256m) -> marks mip0 + root dirty!
        let invalidated = rvt.invalidate_world_rect(RvtDirtyRect {
            min_world_xz: [10.0, 10.0],
            max_world_xz: [60.0, 60.0],
        });
        assert!(invalidated >= 2);
        let rebakes = rvt.begin_frame_bakes(3, 2);
        assert!(rebakes.iter().all(|j| j.dirty_rebake));
        assert_eq!(rebakes[0].key.mip, 2); // Coarser dirty mip baked first!

        // Requesting a 5th tile triggers LRU eviction once timeline passes frame 2.
        rvt.request_page(RvtPageKey::new(0, 0, 3, 3), 50, 20);
        let evict_jobs = rvt.begin_frame_bakes(20, 20);
        assert_eq!(evict_jobs.len(), 1);
        assert_eq!(rvt.stats().pages_evicted_this_frame, 1);
    }
}
