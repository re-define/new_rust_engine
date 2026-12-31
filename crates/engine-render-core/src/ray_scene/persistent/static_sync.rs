//! Persistent static & FastGeo ray page synchronization (`sync_static_pages`), slot-range
//! free-list management, and near-field static wind BLAS overrides.

use super::{
    ABSENT, MAX_RAY_INSTANCES, PersistentRayPool, RAY_DYN_RESERVED, RAY_STATIC_CAPACITY,
    RayResidentPage,
};
use crate::ray_scene::RayMaterial;
use crate::ray_scene::dag_blas::DagBlasPool;
use crate::ray_scene::deformed_mega::{WIND_OUTER_M, WindRequests};
use crate::ray_scene::static_emit::StaticEmitCache;
use crate::ray_scene::surfaces::{Blas, Surface};
use anyhow::{Result, ensure};
use engine_assets::{
    FAST_GEO_PAGE_BIT, FOLIAGE_BONE_COUNT, GeometryMode, MaterialKey, StaticFrame, StaticPage,
};
use engine_core::AssetId;
use glam::{DVec3, Vec3};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

/// Frame inputs for [`PersistentRayPool::sync_static_pages`].
pub(in crate::ray_scene) struct StaticSyncInput<'a> {
    pub blocks: &'a StaticFrame,
    pub bottom: &'a HashMap<AssetId, Blas>,
    pub wind_map: &'a HashMap<(AssetId, u32), Blas>,
    pub wind_base: Option<u32>,
    pub materials: &'a dyn Fn(MaterialKey) -> RayMaterial,
    pub surface_edits: u32,
    pub surface_pool_edits: u32,
    pub prep_epoch: u64,
}

impl PersistentRayPool {
    #[inline]
    fn get_slot(&self, page_id: u32) -> u32 {
        if (page_id & FAST_GEO_PAGE_BIT) != 0 {
            let id = (page_id & !FAST_GEO_PAGE_BIT) as usize;
            self.fast_geo_lookup.get(id).copied().unwrap_or(ABSENT)
        } else {
            self.lookup.get(page_id as usize).copied().unwrap_or(ABSENT)
        }
    }

    #[inline]
    fn set_slot(&mut self, page_id: u32, val: u32) {
        let slots = if page_id & FAST_GEO_PAGE_BIT != 0 {
            &mut self.fast_geo_lookup
        } else {
            &mut self.lookup
        };
        let id = (page_id & !FAST_GEO_PAGE_BIT) as usize;
        if id >= slots.len() {
            slots.resize(id + 1, ABSENT);
        }
        slots[id] = val;
    }

    fn release_ranges(&mut self, ranges: Vec<Range<usize>>) {
        for range in ranges {
            for slot in range.clone() {
                let s = slot as u32;
                self.wind_hidden_static.remove(&s);
                self.push_static_clear(s);
            }
            self.free_ranges.push(range);
            self.free_dirty = true;
        }
    }

    fn register_aid_resident(&mut self, aid: u32, res_idx: u32) -> u32 {
        if aid == ABSENT {
            return ABSENT;
        }
        let a = aid as usize;
        if a >= self.aid_residents.len() {
            self.aid_residents.resize_with(a + 1, Vec::new);
        }
        let list = &mut self.aid_residents[a];
        let pos = list.len() as u32;
        list.push(res_idx);
        pos
    }

    fn unregister_aid_resident(&mut self, aid: u32, pos: u32) {
        if aid == ABSENT || pos == ABSENT {
            return;
        }
        let list = &mut self.aid_residents[aid as usize];
        let p = pos as usize;
        list.swap_remove(p);
        if let Some(&moved_res_idx) = list.get(p) {
            self.residents[moved_res_idx as usize].aid_pos = pos;
        }
    }

    fn update_aid_resident_index(&mut self, aid: u32, pos: u32, new_res_idx: u32) {
        if aid == ABSENT || pos == ABSENT {
            return;
        }
        self.aid_residents[aid as usize][pos as usize] = new_res_idx;
    }

    fn coalesce_free(&mut self) {
        if !self.free_dirty {
            return;
        }
        self.free_dirty = false;
        if self.free_ranges.is_empty() {
            return;
        }
        self.free_ranges.sort_unstable_by_key(|r| r.start);
        let mut write = 0usize;
        for read in 0..self.free_ranges.len() {
            let r = self.free_ranges[read].clone();
            if r.start == r.end {
                continue;
            }
            if write > 0 && self.free_ranges[write - 1].end == r.start {
                self.free_ranges[write - 1].end = r.end;
            } else {
                self.free_ranges[write] = r;
                write += 1;
            }
        }
        self.free_ranges.truncate(write);
        while let Some(last) = self.free_ranges.last() {
            if last.end == self.static_high_water {
                self.static_high_water = last.start;
                self.free_ranges.pop();
            } else {
                break;
            }
        }
    }

    fn allocate_ranges(&mut self, mut count: usize, out: &mut Vec<Range<usize>>) {
        while count > 0 {
            if let Some(hole) = self.free_ranges.last_mut() {
                let take = count.min(hole.end - hole.start);
                out.push(hole.start..hole.start + take);
                hole.start += take;
                count -= take;
                if hole.start == hole.end {
                    self.free_ranges.pop();
                }
                continue;
            }
            // The frame was preflighted and every hole is reusable, including partial ranges.
            debug_assert!(self.static_high_water + count <= MAX_RAY_INSTANCES);
            let start = self.static_high_water;
            self.static_high_water += count;
            out.push(start..self.static_high_water);
            count = 0;
        }
    }

    /// Keep only the rows that actually requested deformation, not every
    /// instance of a mesh that happens to share one of the wind phases.
    /// Also invokes `on_page_mesh` once per static/FastGeo page so callers can fuse
    /// mesh touching into the same walk.
    pub(in crate::ray_scene) fn collect_static_wind_and_touch(
        &mut self,
        blocks: &StaticFrame,
        bases: Option<(u32, u32)>,
        camera: DVec3,
        requests: &mut WindRequests,
        mut on_page_mesh: impl FnMut(AssetId),
    ) -> Option<u32> {
        self.wind_rows.clear();
        for page in blocks.pages.iter().chain(&blocks.fast_geo_pages) {
            on_page_mesh(page.mesh);
            let Some((base, previous)) = bases else {
                continue;
            };
            if !page.wind || page.policy.mode == GeometryMode::Traditional {
                continue;
            }
            let limit = f64::from(page.radius + WIND_OUTER_M);
            if (page.center - camera).length_squared() >= limit * limit {
                continue;
            }
            let delta = (page.origin - camera).as_vec3();
            for (i, row) in page.rows.iter().enumerate() {
                if row.wind_offset == u32::MAX {
                    continue;
                }
                let [x, y, z] = row.model;
                let pos = Vec3::new(x[3], y[3], z[3]) + delta;
                if requests.observe(
                    page.mesh,
                    base + row.wind_offset,
                    previous + row.wind_offset,
                    FOLIAGE_BONE_COUNT as u32,
                    pos.length_squared(),
                ) {
                    self.wind_rows.push((page.id, i));
                }
            }
        }
        bases.and_then(|(base, _)| (!self.wind_rows.is_empty()).then_some(base))
    }

    #[cfg(test)]
    pub(in crate::ray_scene) fn collect_static_wind(
        &mut self,
        blocks: &StaticFrame,
        bases: Option<(u32, u32)>,
        camera: DVec3,
        requests: &mut WindRequests,
    ) -> Option<u32> {
        self.collect_static_wind_and_touch(blocks, bases, camera, requests, |_| {})
    }

    /// Incrementally synchronize static/FastGeo ray pages into persistent GPU slots.
    /// Returns `(topology_or_blas_changed, wind_hits)`.
    pub(in crate::ray_scene) fn sync_static_pages(
        &mut self,
        input: StaticSyncInput<'_>,
        cache: &mut StaticEmitCache,
    ) -> Result<(bool, u32)> {
        let StaticSyncInput {
            blocks,
            bottom,
            wind_map,
            wind_base,
            materials,
            surface_edits,
            surface_pool_edits,
            prep_epoch,
        } = input;
        cache.ensure_sized();
        self.sync_epoch = self.sync_epoch.wrapping_add(1).max(1);
        let epoch = self.sync_epoch;
        let force = self.force_full_static_rebuild || self.last_surface_edits != surface_edits;
        // A full pool can recycle a previously resident slot before this frame
        // touches its page. Recheck the actual binding, not the entire TLAS.
        let recheck = self.last_surface_pool_edits != surface_pool_edits;
        let mut pending = std::mem::take(&mut self.pending_pages);
        let mut rows = 0usize;
        // Count only pages that will have a BLAS. Do not mutate ownership, wind restores,
        // free ranges or GPU state until the entire cut is known to fit.
        for page in blocks.pages.iter().chain(&blocks.fast_geo_pages) {
            if page.rows.is_empty() {
                continue;
            }
            if !force {
                let existing = self.get_slot(page.id);
                if let Some(res) = self.residents.get_mut(existing as usize)
                    && Arc::ptr_eq(&res.page, page)
                    && (!recheck
                        || res.material
                            == cache.lookup_material(prep_epoch, page.material, materials))
                {
                    res.seen_epoch = epoch;
                    rows += page.rows.len();
                    continue;
                }
            }
            // A recycled page ID does not keep the previous generation alive. An invalidated
            // or replaced page without a new BLAS must participate in the departure sweep.
            let Some(blas) = cache.lookup_blas(prep_epoch, page.mesh, bottom) else {
                continue;
            };
            rows += page.rows.len();
            pending.push((Arc::clone(page), blas));
        }
        ensure!(
            rows <= RAY_STATIC_CAPACITY,
            "persistent RayScene static capacity {RAY_STATIC_CAPACITY} exceeded: \
             {rows} resident static/FastGeo rows, {} dynamic instances",
            self.dyn_count
        );

        self.force_full_static_rebuild = false;
        self.last_surface_edits = surface_edits;
        self.last_surface_pool_edits = surface_pool_edits;
        if force {
            self.ptlas_initialized = false;
            self.wind_hidden_static.clear();
        }
        // Restore any overflow-fallback static wind overrides before eviction/replacement.
        while let Some(patch) = self.wind_fallback_restores.pop() {
            self.push_static_patch(patch);
        }

        let mut topology_changed = force || !pending.is_empty();
        for (page, blas) in pending.drain(..) {
            let material = cache.lookup_material(prep_epoch, page.material, materials);
            self.install_page(page, blas, material);
        }
        self.pending_pages = pending;

        topology_changed |= self.evict_departures();
        self.coalesce_free();
        self.emit_static_patches();
        let wind_hits = self.patch_wind(wind_base, wind_map);
        Ok((topology_changed, wind_hits))
    }

    fn install_page(&mut self, page: Arc<StaticPage>, blas: Blas, material: RayMaterial) {
        let existing = self.get_slot(page.id);
        let new_aid = DagBlasPool::decode_indirect_blas(blas.address).unwrap_or(ABSENT);
        let mut replacement = RayResidentPage {
            coverage: material.cutout && page.cast_shadow,
            cutout: material.cutout,
            non_fixed_opaque: material.cutout || material.interpreted,
            interpreted: material.interpreted,
            cutout_interpreted: material.cutout_interpreted,
            page,
            blas,
            material,
            ranges: Vec::new(),
            seen_epoch: self.sync_epoch,
            aid: new_aid,
            aid_pos: ABSENT,
            dirty: true,
        };
        self.static_counts.add(&replacement);
        if existing == ABSENT {
            let idx = self.residents.len();
            replacement.aid_pos = self.register_aid_resident(new_aid, idx as u32);
            self.set_slot(replacement.page.id, idx as u32);
            self.residents.push(replacement);
            return;
        }
        let idx = existing as usize;
        let old_aid = self.residents[idx].aid;
        let old_aid_pos = self.residents[idx].aid_pos;
        if old_aid != new_aid {
            self.unregister_aid_resident(old_aid, old_aid_pos);
            replacement.aid_pos = self.register_aid_resident(new_aid, idx as u32);
        } else {
            replacement.aid_pos = old_aid_pos;
        }
        let old = &mut self.residents[idx];
        self.static_counts.sub(old);
        if old.page.rows.len() == replacement.page.rows.len() {
            replacement.ranges = std::mem::take(&mut old.ranges);
            for r in &replacement.ranges {
                for s in r.clone() {
                    self.wind_hidden_static.remove(&(s as u32));
                }
            }
        }
        let retired = std::mem::replace(old, replacement);
        self.release_ranges(retired.ranges);
    }

    /// Collect dirty indices only after each swap-removal has settled the resident at that index.
    fn evict_departures(&mut self) -> bool {
        let epoch = self.sync_epoch;
        let mut i = 0;
        let mut evicted_any = false;
        self.emit_indices.clear();
        while i < self.residents.len() {
            if self.residents[i].seen_epoch != epoch {
                evicted_any = true;
                let old_aid = self.residents[i].aid;
                let old_aid_pos = self.residents[i].aid_pos;
                // Unregister BEFORE `swap_remove` so any swapped sibling sharing `old_aid`
                // still sits at its pre-swap index when its `aid_pos` is updated.
                self.unregister_aid_resident(old_aid, old_aid_pos);
                let old = self.residents.swap_remove(i);
                self.set_slot(old.page.id, ABSENT);
                self.static_counts.sub(&old);
                self.release_ranges(old.ranges);
                if let Some(moved) = self.residents.get(i) {
                    let moved_id = moved.page.id;
                    let moved_aid = moved.aid;
                    let moved_pos = moved.aid_pos;
                    self.set_slot(moved_id, i as u32);
                    self.update_aid_resident_index(moved_aid, moved_pos, i as u32);
                }
            } else {
                if self.residents[i].dirty {
                    self.emit_indices.push(i);
                }
                i += 1;
            }
        }

        evicted_any
    }

    fn emit_static_patches(&mut self) {
        for ei in 0..self.emit_indices.len() {
            let idx = self.emit_indices[ei];
            self.residents[idx].dirty = false;
            let mut ranges = std::mem::take(&mut self.residents[idx].ranges);
            if ranges.is_empty() {
                self.allocate_ranges(self.residents[idx].page.rows.len(), &mut ranges);
            }
            let data = self.residents[idx].patch_data(self.scene_origin);
            for (row, slot) in ranges.iter().cloned().flatten().enumerate() {
                let model = self.residents[idx].page.rows[row].model;
                if let Some(patch) = data.patch(model, slot as u32) {
                    self.push_static_patch(patch);
                } else {
                    self.push_static_clear(slot as u32);
                }
            }
            self.residents[idx].ranges = ranges;
        }
    }

    fn patch_wind(
        &mut self,
        wind_base: Option<u32>,
        wind_map: &HashMap<(AssetId, u32), Blas>,
    ) -> u32 {
        let epoch = self.sync_epoch;
        let mut wind_hits = 0u32;
        if let Some(base) = wind_base.filter(|_| !wind_map.is_empty()) {
            let rows = std::mem::take(&mut self.wind_rows);
            for page_rows in rows.chunk_by(|a, b| a.0 == b.0) {
                let slot = self.get_slot(page_rows[0].0);
                if slot == ABSENT {
                    continue; // The mesh does not yet have a resident BLAS.
                }
                let idx = slot as usize;
                let res = &mut self.residents[idx];
                let data = res.patch_data(self.scene_origin);
                let material = res.material;
                let tint = res.page.tint;
                let casts = res.page.cast_shadow;
                let ranges = std::mem::take(&mut res.ranges);
                // Rows are collected in ascending order. Walk fragmented slot
                // ranges once, skipping ineligible rows within the same page.
                let mut slots = ranges.iter().cloned().flatten();
                let mut next_row = 0;
                for &(_, i) in page_rows {
                    let page = &self.residents[idx].page;
                    let row = &page.rows[i];
                    let Some(&pose) = wind_map.get(&(page.mesh, base + row.wind_offset)) else {
                        continue;
                    };
                    let static_slot = slots
                        .nth(i - next_row)
                        .expect("resident wind row has a slot")
                        as u32;
                    next_row = i + 1;
                    let Some(mut orig_patch) = data.patch(row.model, static_slot) else {
                        continue;
                    };
                    wind_hits += 1;
                    if self.dyn_count < RAY_DYN_RESERVED {
                        // Emit the wind pose into `PTLAS_PARTITION_GLOBAL` (`0..dyn_count`) so
                        // steady-state near-field wind NEVER dirties dense 128m static partitions.
                        self.emit_dynamic_pretransposed(
                            orig_patch.inst.transform,
                            pose,
                            Surface {
                                material,
                                tint,
                                casts,
                            },
                        );
                        if let Some((seen, _)) = self.wind_hidden_static.get_mut(&static_slot) {
                            // Static slot is already cleared (`blas == 0`) from an earlier frame.
                            *seen = epoch;
                        } else {
                            // Wind entry: clear static slot once and remember original static patch.
                            self.push_static_clear(static_slot);
                            self.wind_hidden_static
                                .insert(static_slot, (epoch, orig_patch));
                        }
                    } else {
                        // Dynamic global partition full: fall back to in-place static slot override.
                        if let Some((_, saved)) = self.wind_hidden_static.remove(&static_slot) {
                            orig_patch = saved;
                        }
                        self.wind_fallback_restores.push(orig_patch);
                        orig_patch.inst.blas = pose.address;
                        orig_patch.bind.batch = pose.data;
                        self.push_static_patch(orig_patch);
                    }
                }
                self.residents[idx].ranges = ranges;
            }
            self.wind_rows = rows;
        }

        // Wind exit: restore static slots that left near-field wind once.
        let mut restores = Vec::new();
        self.wind_hidden_static.retain(|_, (seen, orig_patch)| {
            if *seen == epoch {
                true
            } else {
                restores.push(*orig_patch);
                false
            }
        });
        for orig_patch in restores {
            self.push_static_patch(orig_patch);
        }
        wind_hits
    }
}
