//! Persistent static & FastGeo ray page synchronization (`sync_static_pages`), slot-range
//! free-list management, and near-field static wind BLAS overrides.

use super::{
    ABSENT, MAX_RAY_INSTANCES, PersistentRayPool, RAY_STATIC_CAPACITY, RayPatch, RayResidentPage,
};
use crate::ray_scene::RayMaterial;
use crate::ray_scene::deformed_mega::{WIND_OUTER_M, WindRequests};
use crate::ray_scene::static_emit::{StaticEmitCache, static_row_transform};
use crate::ray_scene::surfaces::Blas;
use anyhow::{Result, ensure};
use engine_assets::{
    FAST_GEO_PAGE_BIT, FOLIAGE_BONE_COUNT, GeometryMode, MaterialKey, StaticFrame, StaticPage,
};
use engine_core::AssetId;
use engine_rhi::GeometryInstanceFlags;
use engine_rhi_vulkan::mega::RayInstance;
use glam::{DVec3, Vec3};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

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
                self.push_clear(slot as u32);
            }
            self.free_ranges.push(range);
            self.free_dirty = true;
        }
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
    pub(in crate::ray_scene) fn collect_static_wind(
        &mut self,
        blocks: &StaticFrame,
        bases: Option<(u32, u32)>,
        camera: DVec3,
        requests: &mut WindRequests,
    ) -> Option<u32> {
        self.wind_rows.clear();
        let (base, previous) = bases?;
        for page in blocks.pages.iter().chain(&blocks.fast_geo_pages) {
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
        (!self.wind_rows.is_empty()).then_some(base)
    }

    /// Incrementally synchronize static/FastGeo ray pages into persistent GPU slots.
    /// Returns `(topology_or_blas_changed, wind_hits)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_static_pages(
        &mut self,
        blocks: &StaticFrame,
        bottom: &HashMap<AssetId, Blas>,
        wind_map: &HashMap<(AssetId, u32), Blas>,
        wind_base: Option<u32>,
        materials: &dyn Fn(MaterialKey) -> RayMaterial,
        surface_edits: u32,
        prep_epoch: u64,
        cache: &mut StaticEmitCache,
    ) -> Result<(bool, u32)> {
        cache.ensure_sized();
        self.sync_epoch = self.sync_epoch.wrapping_add(1).max(1);
        let epoch = self.sync_epoch;
        let force = self.force_full_static_rebuild || self.last_surface_edits != surface_edits;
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
        if force {
            self.ptlas_initialized = false;
        }
        // Restore before eviction and replacement. A new pose or clear for the
        // same slot subsequently supersedes the restore in the patch table.
        while let Some(patch) = self.wind_restores.pop() {
            self.push_patch(patch);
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
        let mut replacement = RayResidentPage {
            coverage: material.cutout && page.cast_shadow,
            non_fixed_opaque: material.cutout || material.interpreted,
            page,
            blas,
            material,
            ranges: Vec::new(),
            seen_epoch: self.sync_epoch,
            dirty: true,
        };
        self.static_coverage_pages += u32::from(replacement.coverage);
        self.static_non_fixed_pages += u32::from(replacement.non_fixed_opaque);
        if existing == ABSENT {
            let idx = self.residents.len();
            self.set_slot(replacement.page.id, idx as u32);
            self.residents.push(replacement);
            return;
        }
        let idx = existing as usize;
        let old = &mut self.residents[idx];
        self.static_coverage_pages -= u32::from(old.coverage);
        self.static_non_fixed_pages -= u32::from(old.non_fixed_opaque);
        if old.page.rows.len() == replacement.page.rows.len() {
            replacement.ranges = std::mem::take(&mut old.ranges);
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
                let old = self.residents.swap_remove(i);
                self.set_slot(old.page.id, ABSENT);
                self.static_coverage_pages -= u32::from(old.coverage);
                self.static_non_fixed_pages -= u32::from(old.non_fixed_opaque);
                self.release_ranges(old.ranges);
                if let Some(moved_id) = self.residents.get(i).map(|m| m.page.id) {
                    self.set_slot(moved_id, i as u32);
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
                    self.push_patch(patch);
                } else {
                    self.push_clear(slot as u32);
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
        let Some(base) = wind_base.filter(|_| !wind_map.is_empty()) else {
            return 0;
        };
        let rows = std::mem::take(&mut self.wind_rows);
        for page_rows in rows.chunk_by(|a, b| a.0 == b.0) {
            let slot = self.get_slot(page_rows[0].0);
            if slot == ABSENT {
                continue; // The mesh does not yet have a resident BLAS.
            }
            let idx = slot as usize;
            let res = &mut self.residents[idx];
            let data = res.patch_data(self.scene_origin);
            let ranges = std::mem::take(&mut res.ranges);
            // Rows are collected in ascending order. Walk fragmented slot
            // ranges once, skipping ineligible rows within the same page.
            let mut slots = ranges.iter().cloned().flatten();
            let mut next_row = 0;
            for &(_, i) in page_rows {
                let page = &self.residents[idx].page;
                let row = &page.rows[i];
                let Some(pose) = wind_map.get(&(page.mesh, base + row.wind_offset)) else {
                    continue;
                };
                let slot = slots
                    .nth(i - next_row)
                    .expect("resident wind row has a slot");
                next_row = i + 1;
                let Some(mut patch) = data.patch(row.model, slot as u32) else {
                    continue;
                };
                self.wind_restores.push(patch);
                patch.inst.blas = pose.address;
                patch.bind.batch = pose.data;
                self.push_patch(patch);
            }
            self.residents[idx].ranges = ranges;
        }
        self.wind_rows = rows;
        self.wind_restores.len() as u32
    }
}

struct PagePatchData {
    delta: glam::Vec3,
    mask_hi: u32,
    flags: u32,
    blas: u64,
    bind: super::Binding,
}

impl RayResidentPage {
    fn patch_data(&self, origin: glam::DVec3) -> PagePatchData {
        PagePatchData {
            delta: (self.page.origin - origin).as_vec3(),
            mask_hi: (2u32 | u32::from(self.page.cast_shadow)) << 24,
            flags: if self.material.cutout {
                GeometryInstanceFlags::FORCE_NO_OPAQUE.as_raw() << 24
            } else {
                0
            },
            blas: self.blas.address,
            bind: super::Binding {
                batch: self.blas.data,
                material: self.material.slot,
                tint: self.page.tint,
            },
        }
    }
}

impl PagePatchData {
    #[inline]
    fn patch(&self, model: [[f32; 4]; 3], slot: u32) -> Option<RayPatch> {
        Some(RayPatch {
            inst: RayInstance {
                transform: static_row_transform(model, self.delta)?,
                id_and_mask: slot | self.mask_hi,
                flags: self.flags,
                blas: self.blas,
            },
            bind: self.bind,
        })
    }
}
