//! Persistent `GpuOnly` RayScene Instance & Binding Pool (`PersistentRayPool`).
//!
//! Anchors all TLAS instances in 1024m quantized `scene_origin` space so static HLOD
//! and `FastGeoStaticCluster` pages stay bit-identical across camera motion.
//!
//! Layout (`MAX_RAY_INSTANCES = 131_072`):
//! - `[0 .. RAY_DYN_RESERVED)` (`0 .. 65_536`): dynamic rigid, articulated, skinned, and
//!   dynamic wind entities written per frame via compact staging patches.
//! - `[RAY_DYN_RESERVED .. static_high_water)`: persistent static/FastGeo ray slots
//!   allocated per `StaticPage` with O(1) free-range reuse. Steady frames emit ZERO
//!   static transforms and ZERO static `RayPatch`es (only ~100 near-field wind overrides).
//!
//! On the GPU, `cs_patch_slots` + `cs_clear_slots` update persistent `GpuOnly` VRAM in place,
//! and `cs_compact_tlas` deterministically packs `[0..dyn_count)` + `[RAY_DYN_RESERVED..static_high_water)`
//! into `compact_tlas_buf` (`GpuOnly`) for direct hardware TLAS build or `ALLOW_UPDATE` refit!

use super::RayMaterial;
use super::static_emit::{StaticEmitCache, static_row_transform};
use super::surfaces::{Binding, Blas, Surface};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue};
use engine_assets::{FAST_GEO_PAGE_BIT, StaticFrame, StaticPage};
use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use engine_assets::MaterialKey;
use engine_core::AssetId;
use engine_rhi::{
    BufferHandle, BufferUsage, GeometryInstanceFlags, PipelineHandle, ResourceSiteDesc,
};
use engine_rhi_vulkan::{
    GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation, VulkanDevice,
    mega::{PtlasConfig, PtlasWriteInstance, RayInstance},
};
use glam::{DVec3, Mat4};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

pub(crate) const MAX_RAY_INSTANCES: usize = crate::layout::GPU_MAX_INSTANCES as usize;
pub(crate) const RAY_DYN_RESERVED: usize = 65_536;
const MOTION_TAIL_OFFSET: u64 = ((MAX_RAY_INSTANCES + 1) * std::mem::size_of::<Binding>()) as u64;
const MOTION_TAIL_CAPACITY: u64 = (RAY_DYN_RESERVED * (4 + 48) + 64) as u64;
const BINDINGS_TOTAL_BYTES: u64 = MOTION_TAIL_OFFSET + MOTION_TAIL_CAPACITY;

/// 80-byte GPU dirty patch carrying both `RayInstance` (64B) and `Binding` (16B).
/// The target slot is encoded directly in `inst.id_and_mask & 0x00FF_FFFF`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct RayPatch {
    pub(super) inst: RayInstance,
    pub(super) bind: Binding,
}
const _: () = assert!(std::mem::size_of::<RayPatch>() == 80);


mod gpu_ops;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(crate) struct RayUpdatePipelines {
    pub patch: PipelineHandle,
    pub clear: PipelineHandle,
    pub compact: PipelineHandle,
    pub ptlas_emit: PipelineHandle,
}

#[derive(Default)]
struct SlotUpload {
    patches: Option<GpuBuffer>,
    clears: Option<GpuBuffer>,
    motion: Option<GpuBuffer>,
    ptlas_writes: Option<GpuBuffer>,
    ptlas_cmds: Option<GpuBuffer>,
    ptlas_dirty_static: Option<GpuBuffer>,
}

struct RayGpuBuffers {
    tlas: GpuBuffer,
    bindings: GpuBuffer,
    compact_tlas: Option<GpuBuffer>,
    uploads: [SlotUpload; MAX_FRAMES_IN_FLIGHT],
}

impl RayGpuBuffers {
    fn new(d: &Arc<VulkanDevice>) -> Result<Self> {
        let tlas_bytes = (MAX_RAY_INSTANCES * std::mem::size_of::<RayInstance>()) as u64;
        let tlas = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "PersistentRayTlas_GpuOnly",
            tlas_bytes,
            BufferUsage::STORAGE_BUFFER
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
                | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let bindings = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "PersistentRayBindings_GpuOnly",
            BINDINGS_TOTAL_BYTES,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        // Initialize all persistent `tlas` slots to zero (`blas == 0` -> hardware-skipped) once.
        d.immediate_submit(|enc| {
            enc.fill_buffer(tlas.handle, 0, tlas_bytes, 0);
            enc.fill_buffer(bindings.handle, 0, 16, 0);
        })?;
        Ok(Self {
            tlas,
            bindings,
            compact_tlas: None,
            uploads: Default::default(),
        })
    }

    fn ensure_compact_tlas(&mut self, d: &Arc<VulkanDevice>) -> Result<&GpuBuffer> {
        if self.compact_tlas.is_none() {
            let tlas_bytes = (MAX_RAY_INSTANCES * std::mem::size_of::<RayInstance>()) as u64;
            self.compact_tlas = Some(GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                "CompactRayTlas_GpuOnly",
                tlas_bytes,
                BufferUsage::STORAGE_BUFFER
                    | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
                MemoryLocation::GpuOnly,
            )?);
        }
        Ok(self.compact_tlas.as_ref().unwrap())
    }
}

const ABSENT: u32 = u32::MAX;

struct RayResidentPage {
    page: Arc<StaticPage>,
    blas: Blas,
    material: RayMaterial,
    ranges: Vec<Range<usize>>,
    seen_epoch: u64,
    coverage: bool,
    non_fixed_opaque: bool,
    dirty: bool,
}

/// Persistent GPU-backed static & dynamic RayScene instance/binding manager.
pub(super) struct PersistentRayPool {
    gpu: Option<RayGpuBuffers>,
    scene_origin: DVec3,
    origin_initialized: bool,
    lookup: Vec<u32>,
    fast_geo_lookup: Vec<u32>,
    residents: Vec<RayResidentPage>,
    free_ranges: Vec<Range<usize>>,
    free_dirty: bool,
    static_high_water: usize,
    sync_epoch: u64,
    static_coverage_pages: u32,
    static_non_fixed_pages: u32,
    /// Previously wind-overridden static slots `(slot, base_inst, base_bind)` restored on next frame.
    prev_wind_overrides: Vec<(u32, RayInstance, Binding)>,
    next_wind_overrides: Vec<(u32, RayInstance, Binding)>,
    prev_dyn_count: usize,
    prev_dyn_blas_hash: u64,
    prev_tlas_count: u32,
    consecutive_refits: u32,
    /// Last 16m quantized camera anchor used for GPU-driven CLOD tier selection (prevents refit
    /// instability and forces a clean TLAS `BUILD` only when crossing a 16m cell boundary).
    last_clod_anchor: Option<[i32; 3]>,
    /// Monotonic adaptive PTLAS dynamic & static capacity bounds.
    ptlas_dyn_cap: u32,
    ptlas_static_cap: u32,
    ptlas_initialized: bool,
    ptlas_dirty_static_scratch: Vec<u32>,
    /// Reusable per-frame staging scratch (zero steady-state heap allocations).
    patches: Vec<RayPatch>,
    clear_slots: Vec<u32>,
    /// Per-slot deduplication table (`slot_stamp[s] == patch_epoch`):
    /// `slot_patch_idx[s] == ABSENT` => cleared this frame; otherwise index in `self.patches`.
    /// Prevents parallel GPU threads in `RayScenePatchPass` from racing on the same slot AND
    /// prevents `RaySceneClearPass` from wiping a slot reused in the same frame!
    slot_stamp: Vec<u32>,
    slot_patch_idx: Vec<u32>,
    patch_epoch: u32,
    motion: Vec<u32>,
    deltas: Vec<[f32; 12]>,
    emit_indices: Vec<usize>,
    wind_check_indices: Vec<usize>,
    dyn_count: usize,
    dyn_dropped: u32,
    dyn_blas_hash: u64,
    dyn_needs_coverage: bool,
    dyn_fixed_opaque: bool,
    force_full_static_rebuild: bool,
    last_surface_edits: u32,
}

impl Default for PersistentRayPool {
    fn default() -> Self {
        Self {
            gpu: None,
            scene_origin: DVec3::ZERO,
            origin_initialized: false,
            lookup: Vec::new(),
            fast_geo_lookup: Vec::new(),
            residents: Vec::new(),
            free_ranges: Vec::new(),
            free_dirty: false,
            static_high_water: RAY_DYN_RESERVED,
            sync_epoch: 0,
            static_coverage_pages: 0,
            static_non_fixed_pages: 0,
            prev_wind_overrides: Vec::new(),
            next_wind_overrides: Vec::new(),
            prev_dyn_count: 0,
            prev_dyn_blas_hash: 0,
            prev_tlas_count: 0,
            consecutive_refits: 0,
            last_clod_anchor: None,
            ptlas_dyn_cap: 0,
            ptlas_static_cap: 0,
            ptlas_initialized: false,
            ptlas_dirty_static_scratch: Vec::new(),
            patches: Vec::new(),
            clear_slots: Vec::new(),
            slot_stamp: Vec::new(),
            slot_patch_idx: Vec::new(),
            patch_epoch: 0,
            motion: Vec::new(),
            deltas: Vec::new(),
            emit_indices: Vec::new(),
            wind_check_indices: Vec::new(),
            dyn_count: 0,
            dyn_dropped: 0,
            dyn_blas_hash: 0,
            dyn_needs_coverage: false,
            dyn_fixed_opaque: true,
            force_full_static_rebuild: false,
            last_surface_edits: u32::MAX,
        }
    }
}

pub(super) struct PreparedGpuTlas {
    pub(super) compact_tlas_bda: u64,
    pub(super) compact_tlas_handle: BufferHandle,
    pub(super) bindings_bda: u64,
    pub(super) bindings_handle: BufferHandle,
    pub(super) total_count: u32,
    pub(super) needs_coverage: bool,
    pub(super) fixed_opaque: bool,
    pub(super) can_refit: bool,
}

pub(super) struct PreparedGpuPtlas {
    pub(super) config: PtlasConfig,
    pub(super) cmds_bda: u64,
    pub(super) count_bda: u64,
    pub(super) cmds_handle: BufferHandle,
    pub(super) writes_handle: BufferHandle,
    pub(super) bindings_bda: u64,
    pub(super) bindings_handle: BufferHandle,
    pub(super) needs_coverage: bool,
    pub(super) fixed_opaque: bool,
    pub(super) force_rebuild: bool,
}

#[inline]
fn mix_u64(acc: u64, v: u64) -> u64 {
    acc.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ v.rotate_left(17)
}

impl PersistentRayPool {
    /// Force full re-emission of all static ray pages (called when BLAS assets retire/reload).
    pub(super) fn invalidate_all(&mut self) {
        self.force_full_static_rebuild = true;
        self.consecutive_refits = 0;
        self.prev_tlas_count = 0;
        self.last_clod_anchor = None;
        self.ptlas_initialized = false;
    }

    pub(super) fn begin_frame(&mut self, scene_origin: DVec3) {
        if !self.origin_initialized || self.scene_origin != scene_origin {
            self.scene_origin = scene_origin;
            self.origin_initialized = true;
            self.force_full_static_rebuild = true;
            self.last_clod_anchor = None;
            self.ptlas_initialized = false;
        }
        self.patches.clear();
        self.clear_slots.clear();
        if self.slot_stamp.len() < MAX_RAY_INSTANCES {
            self.slot_stamp.resize(MAX_RAY_INSTANCES, 0);
            self.slot_patch_idx.resize(MAX_RAY_INSTANCES, ABSENT);
        }
        self.patch_epoch = self.patch_epoch.wrapping_add(1);
        if self.patch_epoch == 0 {
            self.slot_stamp.fill(0);
            self.patch_epoch = 1;
        }
        self.motion.clear();
        self.deltas.clear();
        self.dyn_count = 0;
        self.dyn_dropped = 0;
        self.dyn_blas_hash = 0;
        self.dyn_needs_coverage = false;
        self.dyn_fixed_opaque = true;
        self.next_wind_overrides.clear();
    }

    #[inline]
    fn push_patch(&mut self, patch: RayPatch) {
        let slot = (patch.inst.id_and_mask & 0x00FF_FFFF) as usize;
        if slot >= MAX_RAY_INSTANCES {
            return;
        }
        let epoch = self.patch_epoch;
        if self.slot_stamp[slot] == epoch && self.slot_patch_idx[slot] != ABSENT {
            let idx = self.slot_patch_idx[slot] as usize;
            self.patches[idx] = patch;
        } else {
            self.slot_stamp[slot] = epoch;
            self.slot_patch_idx[slot] = self.patches.len() as u32;
            self.patches.push(patch);
        }
    }

    #[inline]
    fn push_clear(&mut self, slot: u32) {
        let s = slot as usize;
        if s >= MAX_RAY_INSTANCES {
            return;
        }
        let epoch = self.patch_epoch;
        if self.slot_stamp[s] == epoch {
            let prev = self.slot_patch_idx[s];
            if prev == ABSENT {
                return;
            }
            // Supersede any earlier patch on this slot (e.g. a `prev_wind_overrides`
            // restore for a static page that was evicted later in this same frame).
            let idx = prev as usize;
            self.patches.swap_remove(idx);
            if let Some(moved) = self.patches.get(idx) {
                let moved_slot = (moved.inst.id_and_mask & 0x00FF_FFFF) as usize;
                self.slot_patch_idx[moved_slot] = prev;
            }
        }
        self.slot_stamp[s] = epoch;
        self.slot_patch_idx[s] = ABSENT;
        self.clear_slots.push(slot);
    }

    /// Filter out any cleared slots that were subsequently overwritten by a live patch in the same
    /// frame so `patches` and `clear_slots` are strictly disjoint and duplicate-free.
    fn finalize_slot_ops(&mut self) {
        let epoch = self.patch_epoch;
        let stamp = &self.slot_stamp;
        let pidx = &self.slot_patch_idx;
        self.clear_slots.retain(|&s| {
            let idx = s as usize;
            idx < stamp.len() && stamp[idx] == epoch && pidx[idx] == ABSENT
        });
    }

    /// `[emitted_dyn, capacity, dropped_dyn]` for the current frame.
    #[inline]
    pub(super) fn dyn_stats(&self) -> [u32; 3] {
        [
            self.dyn_count as u32,
            RAY_DYN_RESERVED as u32,
            self.dyn_dropped,
        ]
    }

    #[inline]
    pub(super) fn emit_dynamic(&mut self, model: Mat4, blas: Blas, surface: Surface) {
        if self.dyn_count >= RAY_DYN_RESERVED {
            self.dyn_dropped = self.dyn_dropped.saturating_add(1);
            return;
        }
        let slot = self.dyn_count as u32;
        self.dyn_count += 1;
        let mask = 2 | u32::from(surface.casts);
        self.dyn_needs_coverage |= surface.material.cutout && surface.casts;
        self.dyn_fixed_opaque &= !surface.material.cutout && !surface.material.interpreted;
        // Vulkan §36.4.4 allows TLAS UPDATE to replace any non-zero BLAS address with another
        // non-zero BLAS address (e.g. rotating per-frame wind/skinned slots); only 0 <-> non-0
        // active-instance transitions invalidate refit.
        self.dyn_blas_hash = mix_u64(self.dyn_blas_hash, u64::from(blas.address != 0));
        let flags = if surface.material.cutout {
            GeometryInstanceFlags::FORCE_NO_OPAQUE.as_raw() << 24
        } else {
            0
        };
        self.push_patch(RayPatch {
            inst: RayInstance {
                transform: super::transform(model),
                id_and_mask: slot | (mask << 24),
                flags,
                blas: blas.address,
            },
            bind: Binding {
                batch: blas.data,
                material: surface.material.slot,
                tint: surface.tint,
            },
        });
    }

    #[inline]
    pub(super) fn emit_dynamic_animated(
        &mut self,
        model: Mat4,
        previous: Mat4,
        blas: Blas,
        surface: Surface,
    ) {
        if self.dyn_count >= RAY_DYN_RESERVED {
            self.dyn_dropped = self.dyn_dropped.saturating_add(1);
            return;
        }
        if previous != model && previous.is_finite() {
            self.deltas.push(super::transform(previous - model));
            self.motion.resize(self.dyn_count, 0);
            self.motion.push(self.deltas.len() as u32);
        }
        self.emit_dynamic(model, blas, surface);
    }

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
    pub(super) fn sync_static_pages(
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

        // Restore previously wind-overridden static slots to their base static BLAS.
        // Any slot still overridden (or evicted) this frame is deduplicated in place.
        // Non-zero -> non-zero BLAS replacement is legal in TLAS ALLOW_UPDATE refit.
        if !self.prev_wind_overrides.is_empty() {
            let restores = std::mem::take(&mut self.prev_wind_overrides);
            for (_slot, inst, bind) in restores {
                self.push_patch(RayPatch { inst, bind });
            }
        }

        // Indices of pages that are newly entered or need re-emission into `self.patches`.
        self.emit_indices.clear();
        self.wind_check_indices.clear();

        // 1. Mark all active static & HLOD pages directly (HLOD proxies now run on unified
        //    Cluster-LOD + MegaGeometry CLAS instead of exploding back to original rows!).
        for page in blocks.pages.iter().chain(&blocks.fast_geo_pages) {
            if page.rows.is_empty() {
                continue;
            }
            let existing = self.get_slot(page.id);
            let idx = if existing != ABSENT {
                let idx = existing as usize;
                let res = &mut self.residents[idx];
                res.seen_epoch = epoch;
                // Ultra-fast steady-state path: same `Arc<StaticPage>`, no surface/BLAS invalidation!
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
                let changed = force
                    || !Arc::ptr_eq(&res.page, page)
                    || res.blas.address != blas.address
                    || res.blas.data != blas.data
                    || res.material.slot != mat.slot
                    || res.material.cutout != mat.cutout
                    || res.material.interpreted != mat.interpreted;
                if changed {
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
                }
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

        // If any page was evicted via `swap_remove`, re-collect `dirty` and wind indices cleanly.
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

        // 3. Allocate slots and emit `RayPatch`es ONLY for new/changed static pages!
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
            let base_bind = Binding {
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

        // 4. Patch ONLY the ~100 near-field deformed wind static rows!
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
                    let base_bind = Binding {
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
                            bind: Binding {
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
