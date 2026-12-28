//! Persistent static & FastGeo ray page synchronization (`sync_static_pages`), slot-range
//! free-list management, and near-field static wind BLAS overrides.

use super::{ABSENT, MAX_RAY_INSTANCES, PersistentRayPool, RayPatch, RayResidentPage, RAY_DYN_RESERVED};
use crate::ray_scene::RayMaterial;
use crate::ray_scene::static_emit::{StaticEmitCache, static_row_transform};
use crate::ray_scene::surfaces::Blas;
use anyhow::{Result, ensure};
use engine_assets::{FAST_GEO_PAGE_BIT, MaterialKey, StaticFrame};
use engine_core::AssetId;
use engine_rhi::GeometryInstanceFlags;
use engine_rhi_vulkan::mega::RayInstance;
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
    fn slot_mut(&mut self, page_id: u32) -> &mut u32 {
        if (page_id & FAST_GEO_PAGE_BIT) != 0 {
            let id = (page_id & !FAST_GEO_PAGE_BIT) as usize;
            if id >= self.fast_geo_lookup.len() {
                self.fast_geo_lookup.resize(id + 1, ABSENT);
            }
            &mut self.fast_geo_lookup[id]
        } else {
            let id = page_id as usize;
            if id >= self.lookup.len() {
                self.lookup.resize(id + 1, ABSENT);
            }
            &mut self.lookup[id]
        }
    }

    #[inline]
    fn set_slot(&mut self, page_id: u32, val: u32) {
        if (page_id & FAST_GEO_PAGE_BIT) != 0 {
            let id = (page_id & !FAST_GEO_PAGE_BIT) as usize;
            self.fast_geo_lookup[id] = val;
        } else {
            self.lookup[page_id as usize] = val;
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

    fn allocate_ranges(&mut self, mut count: usize, out: &mut Vec<Range<usize>>) -> Result<()> {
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
            ensure!(
                self.static_high_water + count <= MAX_RAY_INSTANCES,
                "persistent RayScene static capacity {} exceeded",
                MAX_RAY_INSTANCES - RAY_DYN_RESERVED
            );
            let start = self.static_high_water;
            self.static_high_water += count;
            out.push(start..self.static_high_water);
            count = 0;
        }
        Ok(())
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
        let force = std::mem::take(&mut self.force_full_static_rebuild)
            || self.last_surface_edits != surface_edits;
        self.last_surface_edits = surface_edits;
        if force {
            self.ptlas_initialized = false;
        }
        let mut topology_changed = force;

        // Collect at most 16 active near-field wind meshes so non-wind pages skip all probes.
        let mut active_wind_meshes: [AssetId; 16] = [AssetId::INVALID; 16];
        let mut active_wind_len = 0usize;
        if wind_base.is_some() && !wind_map.is_empty() {
            for &(mesh_id, _) in wind_map.keys() {
                if !active_wind_meshes[..active_wind_len].contains(&mesh_id)
                    && active_wind_len < active_wind_meshes.len()
                {
                    active_wind_meshes[active_wind_len] = mesh_id;
                    active_wind_len += 1;
                }
            }
        }
        let wind_meshes = &active_wind_meshes[..active_wind_len];

        if !self.prev_wind_overrides.is_empty() {
            let restores = std::mem::take(&mut self.prev_wind_overrides);
            for (_slot, inst, bind) in restores {
                self.push_patch(RayPatch { inst, bind });
            }
        }

        self.emit_indices.clear();
        self.wind_check_indices.clear();

        // 1. Mark all active static & HLOD pages directly.
        for page in blocks.pages.iter().chain(&blocks.fast_geo_pages) {
            if page.rows.is_empty() {
                continue;
            }
            let existing = self.get_slot(page.id);
            let idx = if existing != ABSENT {
                let idx = existing as usize;
                let res = &mut self.residents[idx];
                res.seen_epoch = epoch;
                if !force && Arc::ptr_eq(&res.page, page) {
                    if page.wind && !wind_meshes.is_empty() && wind_meshes.contains(&page.mesh) {
                        self.wind_check_indices.push(idx);
                    }
                    continue;
                }
                let Some(blas) = cache.lookup_blas(prep_epoch, page.mesh, bottom) else {
                    continue;
                };
                let mat = cache.lookup_material(prep_epoch, page.material, materials);
                let coverage = mat.cutout && page.cast_shadow;
                let non_fixed = mat.cutout || mat.interpreted;
                if !Arc::ptr_eq(&res.page, page) && res.page.rows.len() != page.rows.len() {
                    let drained: Vec<_> = res.ranges.drain(..).collect();
                    for r in drained {
                        for s in r.clone() {
                            self.push_clear(s as u32);
                        }
                        self.free_ranges.push(r);
                        self.free_dirty = true;
                    }
                }
                let res = &mut self.residents[idx];
                self.static_coverage_pages = self
                    .static_coverage_pages
                    .saturating_sub(u32::from(res.coverage))
                    + u32::from(coverage);
                self.static_non_fixed_pages = self
                    .static_non_fixed_pages
                    .saturating_sub(u32::from(res.non_fixed_opaque))
                    + u32::from(non_fixed);
                res.page = Arc::clone(page);
                res.blas = blas;
                res.material = mat;
                res.coverage = coverage;
                res.non_fixed_opaque = non_fixed;
                res.dirty = true;
                topology_changed = true;
                self.emit_indices.push(idx);
                idx
            } else {
                let Some(blas) = cache.lookup_blas(prep_epoch, page.mesh, bottom) else {
                    continue;
                };
                let mat = cache.lookup_material(prep_epoch, page.material, materials);
                let coverage = mat.cutout && page.cast_shadow;
                let non_fixed = mat.cutout || mat.interpreted;
                let current_len = self.residents.len() as u32;
                *self.slot_mut(page.id) = current_len;
                self.residents.push(RayResidentPage {
                    page: Arc::clone(page),
                    blas,
                    material: mat,
                    ranges: Vec::new(),
                    seen_epoch: epoch,
                    coverage,
                    non_fixed_opaque: non_fixed,
                    dirty: true,
                });
                self.static_coverage_pages += u32::from(coverage);
                self.static_non_fixed_pages += u32::from(non_fixed);
                topology_changed = true;
                self.emit_indices.push(current_len as usize);
                current_len as usize
            };
            if page.wind && !wind_meshes.is_empty() && wind_meshes.contains(&page.mesh) {
                self.wind_check_indices.push(idx);
            }
        }

        // 2. Evict departed static pages, releasing their ranges and queuing GPU `blas = 0` clears.
        let mut i = 0;
        let mut evicted_any = false;
        while i < self.residents.len() {
            if self.residents[i].seen_epoch != epoch {
                evicted_any = true;
                topology_changed = true;
                let old = self.residents.swap_remove(i);
                self.set_slot(old.page.id, ABSENT);
                self.static_coverage_pages = self
                    .static_coverage_pages
                    .saturating_sub(u32::from(old.coverage));
                self.static_non_fixed_pages = self
                    .static_non_fixed_pages
                    .saturating_sub(u32::from(old.non_fixed_opaque));
                for r in old.ranges {
                    for s in r.clone() {
                        self.push_clear(s as u32);
                    }
                    self.free_ranges.push(r);
                    self.free_dirty = true;
                }
                if let Some(moved_id) = self.residents.get(i).map(|m| m.page.id) {
                    self.set_slot(moved_id, i as u32);
                }
            } else {
                i += 1;
            }
        }

        if evicted_any {
            self.emit_indices.clear();
            self.wind_check_indices.clear();
            for (idx, res) in self.residents.iter().enumerate() {
                if res.dirty || res.ranges.is_empty() {
                    self.emit_indices.push(idx);
                }
                if res.page.wind && !wind_meshes.is_empty() && wind_meshes.contains(&res.page.mesh)
                {
                    self.wind_check_indices.push(idx);
                }
            }
        }

        self.coalesce_free();

        // 3. Allocate slots and emit `RayPatch`es ONLY for new/changed static pages.
        let origin = self.scene_origin;
        for ei in 0..self.emit_indices.len() {
            let idx = self.emit_indices[ei];
            self.residents[idx].dirty = false;
            let row_count = self.residents[idx].page.rows.len();
            if self.residents[idx].ranges.is_empty() {
                let mut allocated = Vec::new();
                self.allocate_ranges(row_count, &mut allocated)?;
                self.residents[idx].ranges = allocated;
            }
            let res = &self.residents[idx];
            let delta = (res.page.origin - origin).as_vec3();
            let mask_hi = (2u32 | u32::from(res.page.cast_shadow)) << 24;
            let flags = if res.material.cutout {
                GeometryInstanceFlags::FORCE_NO_OPAQUE.as_raw() << 24
            } else {
                0
            };
            let base_bind = crate::ray_scene::surfaces::Binding {
                batch: res.blas.data,
                material: res.material.slot,
                tint: res.page.tint,
            };
            let rows_to_emit: Vec<(u32, Option<[f32; 12]>)> = res
                .page
                .rows
                .iter()
                .zip(res.ranges.iter().cloned().flatten())
                .map(|(row, dst)| (dst as u32, static_row_transform(row.model, delta)))
                .collect();
            let blas_addr = res.blas.address;
            for (slot, xform) in rows_to_emit {
                if let Some(xform) = xform {
                    self.push_patch(RayPatch {
                        inst: RayInstance {
                            transform: xform,
                            id_and_mask: slot | mask_hi,
                            flags,
                            blas: blas_addr,
                        },
                        bind: base_bind,
                    });
                } else {
                    self.push_clear(slot);
                }
            }
        }

        // 4. Patch ONLY the near-field deformed wind static rows.
        let mut wind_hits = 0u32;
        if let Some(wb) = wind_base
            && !self.wind_check_indices.is_empty()
        {
            for wi in 0..self.wind_check_indices.len() {
                let idx = self.wind_check_indices[wi];
                let res = &self.residents[idx];
                let delta = (res.page.origin - origin).as_vec3();
                let mask_hi = (2u32 | u32::from(res.page.cast_shadow)) << 24;
                let flags = if res.material.cutout {
                    GeometryInstanceFlags::FORCE_NO_OPAQUE.as_raw() << 24
                } else {
                    0
                };
                let mut wind_patches = Vec::new();
                for (row, dst) in res
                    .page
                    .rows
                    .iter()
                    .zip(res.ranges.iter().cloned().flatten())
                {
                    if row.wind_offset == u32::MAX {
                        continue;
                    }
                    let Some(&pose_blas) = wind_map.get(&(res.page.mesh, wb + row.wind_offset))
                    else {
                        continue;
                    };
                    let Some(xform) = static_row_transform(row.model, delta) else {
                        continue;
                    };
                    let slot = dst as u32;
                    let base_inst = RayInstance {
                        transform: xform,
                        id_and_mask: slot | mask_hi,
                        flags,
                        blas: res.blas.address,
                    };
                    let base_bind = crate::ray_scene::surfaces::Binding {
                        batch: res.blas.data,
                        material: res.material.slot,
                        tint: res.page.tint,
                    };
                    wind_patches.push((
                        slot,
                        base_inst,
                        base_bind,
                        RayPatch {
                            inst: RayInstance {
                                blas: pose_blas.address,
                                ..base_inst
                            },
                            bind: crate::ray_scene::surfaces::Binding {
                                batch: pose_blas.data,
                                ..base_bind
                            },
                        },
                    ));
                    wind_hits += 1;
                }
                for (slot, base_inst, base_bind, patch) in wind_patches {
                    self.next_wind_overrides.push((slot, base_inst, base_bind));
                    self.push_patch(patch);
                }
            }
        }
        std::mem::swap(&mut self.prev_wind_overrides, &mut self.next_wind_overrides);
        Ok((topology_changed, wind_hits))
    }
}
