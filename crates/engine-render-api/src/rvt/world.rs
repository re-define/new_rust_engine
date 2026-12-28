//! `RvtWorld` ECS resource and `RuntimeVirtualTexture` CPU page table + LRU baker scheduler.

use super::abi::{
    GpuRvtStamp, RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES, RvtBakeJob, RvtConfig, RvtDirtyRect,
    RvtFramePacket, RvtPageKey, RvtPreloadRequest, RvtStats, RvtVolumeDesc, RvtVolumeId,
};
use crate::layout::rvt::{MAX_STAMPS, MAX_VOLUMES};
use crate::paging::PageLru;
use crate::vt::pack_svt_page_entry;
use glam::DVec3;
use std::collections::{HashMap, HashSet, VecDeque};

/// World-level ECS resource managing all Runtime Virtual Texture volumes, decals/stamps,
/// dirty-rect invalidation, and proactive camera/actor tile preloading.
#[derive(Default)]
pub struct RvtWorld {
    volumes: Vec<RvtVolumeDesc>,
    static_stamps: Vec<GpuRvtStamp>,
    dynamic_stamps: VecDeque<GpuRvtStamp>,
    pending_dirty: Vec<(RvtVolumeId, RvtDirtyRect)>,
    pending_full_invalidations: Vec<RvtVolumeId>,
    pending_preloads: Vec<RvtPreloadRequest>,
    last_camera_preload_xz: Option<[f64; 2]>,
}

impl RvtWorld {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a new RVT volume (up to `RVT_MAX_VOLUMES = 4`) and return its handle.
    pub fn register_volume(&mut self, desc: RvtVolumeDesc) -> RvtVolumeId {
        assert!(
            self.volumes.len() < MAX_VOLUMES as usize,
            "exceeded RVT_MAX_VOLUMES ({MAX_VOLUMES})"
        );
        let id = RvtVolumeId(self.volumes.len() as u16);
        self.volumes.push(desc);
        self.pending_full_invalidations.push(id);
        id
    }

    /// Add a persistent world-space decal/stamp (dirt path, plaza border, moss patch) and dirty its footprint.
    pub fn add_static_stamp(&mut self, vol: RvtVolumeId, stamp: GpuRvtStamp) {
        if self.static_stamps.len() < (MAX_STAMPS as usize / 2) {
            self.pending_dirty.push((vol, stamp.world_dirty_rect()));
            self.static_stamps.push(stamp);
        }
    }

    /// Add a dynamic interactive stamp (snow footprint, hoof print, crater) in a bounded ring buffer
    /// and automatically mark overlapping RVT tiles dirty for zero-flicker in-place rebaking.
    pub fn add_dynamic_stamp(&mut self, vol: RvtVolumeId, stamp: GpuRvtStamp) {
        let cap = (MAX_STAMPS as usize)
            .saturating_sub(self.static_stamps.len())
            .max(1);
        while self.dynamic_stamps.len() >= cap {
            if let Some(evicted) = self.dynamic_stamps.pop_front() {
                let rect = evicted.world_dirty_rect();
                let mask = (evicted.meta[1] + 0.5) as u32;
                let mut matched = false;
                for v in 0..self.volumes.len() {
                    if (mask & (1u32 << (v & 3))) != 0 {
                        self.pending_dirty.push((RvtVolumeId(v as u16), rect));
                        matched = true;
                    }
                }
                if !matched {
                    self.pending_dirty.push((vol, rect));
                }
            }
        }
        self.pending_dirty.push((vol, stamp.world_dirty_rect()));
        self.dynamic_stamps.push_back(stamp);
    }

    /// Clear all static stamps targeting `vol` (e.g. winter snow blanketing summer dirt decals)
    /// and dirty their world footprints.
    pub fn clear_static_stamps(&mut self, vol: RvtVolumeId) {
        let bit = 1u32 << (vol.0 & 3);
        let mut removed = Vec::new();
        self.static_stamps.retain(|st| {
            let mask = (st.meta[1] + 0.5) as u32;
            if (mask & bit) != 0 {
                removed.push(st.world_dirty_rect());
                false
            } else {
                true
            }
        });
        for rect in removed {
            self.pending_dirty.push((vol, rect));
        }
    }

    /// Clear all dynamic stamps targeting `vol` (e.g. on season reset) and dirty their footprints
    /// so snow/trails reset cleanly without disturbing unrelated RVT volumes.
    pub fn clear_dynamic_stamps(&mut self, vol: RvtVolumeId) {
        if self.dynamic_stamps.is_empty() {
            return;
        }
        let bit = 1u32 << (vol.0 & 3);
        let mut removed = Vec::new();
        self.dynamic_stamps.retain(|st| {
            let mask = (st.meta[1] + 0.5) as u32;
            if (mask & bit) != 0 {
                removed.push(st.world_dirty_rect());
                false
            } else {
                true
            }
        });
        for rect in removed {
            self.pending_dirty.push((vol, rect));
        }
    }

    /// Mark all resident tiles in `vol` dirty (e.g. seasonal palette or global top-coat snow shift).
    pub fn invalidate_all(&mut self, vol: RvtVolumeId) {
        if !self.pending_full_invalidations.contains(&vol) {
            self.pending_full_invalidations.push(vol);
        }
    }

    /// Proactively preload fine RVT tiles around `center_xz` within `radius_m` (UE6 `RequestPreload`).
    pub fn request_preload(
        &mut self,
        vol: RvtVolumeId,
        center_xz: [f64; 2],
        radius_m: f64,
        min_mip: u8,
    ) {
        self.pending_preloads.push(RvtPreloadRequest {
            volume: vol,
            center_xz,
            radius_m: radius_m.max(1.0),
            min_mip,
        });
    }

    /// Drain per-frame RVT commands and snapshot active stamps for the Render Thread.
    pub fn drain_frame_packet(&mut self, camera_world_pos: DVec3) -> RvtFramePacket {
        let cam_xz = [camera_world_pos.x, camera_world_pos.z];
        let mut preloads = std::mem::take(&mut self.pending_preloads);
        // Proactively warm up fine/mid tiles around the camera on initial spawn or significant movement.
        let need_cam_preload = self.last_camera_preload_xz.is_none_or(|prev| {
            let dx = cam_xz[0] - prev[0];
            let dz = cam_xz[1] - prev[1];
            dx * dx + dz * dz > 16.0
        });
        if need_cam_preload {
            self.last_camera_preload_xz = Some(cam_xz);
            for (idx, desc) in self.volumes.iter().enumerate() {
                let vol = RvtVolumeId(idx as u16);
                let span = f64::from(desc.config.world_size_m);
                preloads.push(RvtPreloadRequest {
                    volume: vol,
                    center_xz: cam_xz,
                    radius_m: (span * 0.14).clamp(14.0, 48.0),
                    min_mip: 0,
                });
                preloads.push(RvtPreloadRequest {
                    volume: vol,
                    center_xz: cam_xz,
                    radius_m: (span * 0.45).clamp(48.0, 180.0),
                    min_mip: 2.min(desc.config.mip_count().saturating_sub(1)),
                });
            }
        }

        let mut stamps = Vec::with_capacity(
            (self.static_stamps.len() + self.dynamic_stamps.len()).min(MAX_STAMPS as usize),
        );
        stamps.extend_from_slice(&self.static_stamps);
        let rem = (MAX_STAMPS as usize).saturating_sub(stamps.len());
        stamps.extend(self.dynamic_stamps.iter().copied().take(rem));

        RvtFramePacket {
            volumes: self.volumes.clone(),
            dirty_rects: std::mem::take(&mut self.pending_dirty),
            full_invalidations: std::mem::take(&mut self.pending_full_invalidations),
            preloads,
            stamps,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ResidentRvtTile {
    physical_slot: u32,
    dirty: bool,
    /// Frame when this tile transitioned clean -> dirty (preserved across repeated invalidations
    /// for starvation-free round-robin aging during continuous weather/season transitions).
    dirty_frame: Option<u64>,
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
    page_table_dirty: bool,
    free_slots: Vec<u32>,
    resident: HashMap<RvtPageKey, ResidentRvtTile>,
    pinned_root: RvtPageKey,
    pub(super) lru: PageLru,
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
            page_table_dirty: true,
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
                dirty_frame: Some(0),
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

    /// Proactively request all pages overlapping a world XZ circle at `min_mip..mip_count`
    /// (mirrors UE6 `FRuntimeVirtualTextureSceneProxy::RequestPreload`).
    pub fn request_preload(&mut self, center_xz: [f64; 2], radius_m: f64, min_mip: u8, frame: u64) {
        let origin = self.config.world_origin_xz;
        let span = f64::from(self.config.world_size_m).max(1e-3);
        let u0 = ((center_xz[0] - radius_m - origin[0]) / span).clamp(0.0, 0.999999);
        let u1 = ((center_xz[0] + radius_m - origin[0]) / span).clamp(0.0, 0.999999);
        let v0 = ((center_xz[1] - radius_m - origin[1]) / span).clamp(0.0, 0.999999);
        let v1 = ((center_xz[1] + radius_m - origin[1]) / span).clamp(0.0, 0.999999);
        for mip in min_mip..self.mip_count {
            let dim = self.config.tiles_at_mip(mip);
            let tx0 = ((u0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let tx1 = ((u1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty0 = ((v0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty1 = ((v1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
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
        let mut count = 0usize;
        let keys: Vec<RvtPageKey> = self.resident.keys().copied().collect();
        for key in keys {
            if let Some(tile) = self.resident.get_mut(&key) {
                if !tile.dirty {
                    tile.dirty = true;
                    tile.dirty_frame = Some(frame);
                }
                self.dirty_pages.insert(key);
                let prio = if key == self.pinned_root {
                    u32::MAX
                } else {
                    u32::MAX / 4 + u32::from(key.mip) * 64
                };
                self.pending_requests.entry(key).or_insert((prio, true));
                count += 1;
            }
        }
        self.stats.dirty_invalidations_total += count as u64;
        self.stats.pages_dirty_pending = self.dirty_pages.len() as u32;
        count
    }

    /// Invalidate all resident pages across all mip levels overlapping `rect` (e.g. terrain/decal/footprint edit).
    /// Recently used pages stay mapped (`RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES`) and re-bake in place;
    /// stale unviewed pages are evicted cleanly to free physical cache slots (UE6 `FlushCache` rule).
    pub fn invalidate_world_rect(&mut self, rect: RvtDirtyRect, frame: u64) -> usize {
        let min_x = rect.min_world_xz[0].min(rect.max_world_xz[0]);
        let max_x = rect.min_world_xz[0].max(rect.max_world_xz[0]);
        let min_z = rect.min_world_xz[1].min(rect.max_world_xz[1]);
        let max_z = rect.min_world_xz[1].max(rect.max_world_xz[1]);
        let origin = self.config.world_origin_xz;
        let span = f64::from(self.config.world_size_m).max(1e-3);

        let u0 = ((min_x - origin[0]) / span).clamp(0.0, 0.999999);
        let u1 = ((max_x - origin[0]) / span).clamp(0.0, 0.999999);
        let v0 = ((min_z - origin[1]) / span).clamp(0.0, 0.999999);
        let v1 = ((max_z - origin[1]) / span).clamp(0.0, 0.999999);
        if max_x < origin[0]
            || min_x > origin[0] + span
            || max_z < origin[1]
            || min_z > origin[1] + span
        {
            return 0;
        }

        let mut invalidated = 0usize;
        let mut evicted_any = false;
        for mip in 0..self.mip_count {
            let dim = self.config.tiles_at_mip(mip);
            let tx0 = ((u0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let tx1 = ((u1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty0 = ((v0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty1 = ((v1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    let key = RvtPageKey::new(self.rvt_id, mip, tx, ty);
                    let keep_mapped = self.resident.get(&key).map(|tile| {
                        key == self.pinned_root
                            || tile.last_frame.is_none_or(|lf| {
                                frame.saturating_sub(lf) <= RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES
                            })
                    });
                    match keep_mapped {
                        Some(true) => {
                            if let Some(tile) = self.resident.get_mut(&key) {
                                if !tile.dirty {
                                    tile.dirty = true;
                                    tile.dirty_frame = Some(frame);
                                }
                                self.dirty_pages.insert(key);
                                self.pending_requests.insert(key, (u32::MAX / 2, true));
                                invalidated += 1;
                            }
                        }
                        Some(false) => {
                            if let Some(evicted) = self.resident.remove(&key) {
                                if let Some(lf) = evicted.last_frame {
                                    let raw = self.pack_key_u32(key);
                                    self.lru.remove(raw, u32::from(key.mip), lf);
                                }
                                self.dirty_pages.remove(&key);
                                self.pending_requests.remove(&key);
                                self.free_slots.push(evicted.physical_slot);
                                evicted_any = true;
                                invalidated += 1;
                            }
                        }
                        None => {}
                    }
                }
            }
        }
        if evicted_any {
            self.rebuild_page_table();
            self.stats.pages_resident = self.resident.len() as u32;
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
        let budget = if self.dirty_pages.len() > base_budget {
            (base_budget * 2).min(32)
        } else {
            base_budget
        };
        let mut jobs = Vec::with_capacity(budget.min(ranked.len()));
        let tpr = self.config.physical_tiles_per_row.max(1);

        for (key, weight, dirty_rebake, _) in ranked.into_iter().take(budget) {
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
                    dirty_frame: None,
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
        self.page_table_dirty = true;
    }
}
