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

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PatchPush {
    patches_bda: u64,
    tlas_bda: u64,
    bindings_bda: u64,
    count: u32,
    max_slots: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ClearPush {
    slots_bda: u64,
    tlas_bda: u64,
    count: u32,
    max_slots: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CompactPush {
    src_tlas_bda: u64,
    dst_tlas_bda: u64,
    bindings_bda: u64,
    asset_blas_table_bda: u64,
    deform_blas_table_bda: u64,
    dyn_count: u32,
    static_base: u32,
    static_count: u32,
    max_slots: u32,
    motion_len: u32,
    clod_tier_count: u32,
    cam_x: f32,
    cam_y: f32,
    cam_z: f32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<CompactPush>() == 80);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PtlasEmitPush {
    src_tlas_bda: u64,
    dst_writes_bda: u64,
    dst_cmds_bda: u64,
    bindings_bda: u64,
    asset_blas_table_bda: u64,
    deform_blas_table_bda: u64,
    dirty_static_slots_bda: u64,
    dyn_emit_count: u32,
    static_emit_count: u32,
    static_base: u32,
    ptlas_dyn_cap: u32,
    partition_mask: u32,
    partition_shift: u32,
    max_slots: u32,
    motion_len: u32,
    clod_tier_count: u32,
    cam_x: f32,
    cam_y: f32,
    cam_z: f32,
    _pad0: u32,
    _pad1: u32,
}
const _: () = assert!(std::mem::size_of::<PtlasEmitPush>() == 112);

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

    /// Compute 16m quantized CLOD reference position and whether the camera crossed a 16m cell boundary.
    fn resolve_clod_anchor(
        &mut self,
        asset_blas_table: Option<(u64, BufferHandle, u32)>,
        cam_in_origin: glam::Vec3,
    ) -> (glam::Vec3, bool) {
        if asset_blas_table.is_some_and(|(_, _, t)| t >= 3) {
            const CELL_M: f32 = 16.0;
            let cell = [
                (cam_in_origin.x / CELL_M).floor() as i32,
                (cam_in_origin.y / CELL_M).floor() as i32,
                (cam_in_origin.z / CELL_M).floor() as i32,
            ];
            let shifted = self.last_clod_anchor != Some(cell);
            self.last_clod_anchor = Some(cell);
            (
                glam::Vec3::new(
                    (cell[0] as f32 + 0.5) * CELL_M,
                    (cell[1] as f32 + 0.5) * CELL_M,
                    (cell[2] as f32 + 0.5) * CELL_M,
                ),
                shifted,
            )
        } else {
            (cam_in_origin, false)
        }
    }

    /// Shared steps 1-3: upload and dispatch `RaySceneClearPass`, `RayScenePatchPass`, and `RaySceneMotionUpload`.
    /// Returns `(tlas_id, bindings_id, motion_len)`.
    fn flush_patches_and_motion(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        pipelines: RayUpdatePipelines,
    ) -> Result<(crate::RdgBufferId, crate::RdgBufferId, u32)> {
        if self.gpu.is_none() {
            self.gpu = Some(RayGpuBuffers::new(d)?);
        }
        // Clear any trailing dynamic slots from last frame that are no longer active.
        if self.dyn_count < self.prev_dyn_count {
            for slot in self.dyn_count..self.prev_dyn_count {
                self.push_clear(slot as u32);
            }
        }
        self.finalize_slot_ops();

        let gpu = self.gpu.as_mut().unwrap();
        let upload = &mut gpu.uploads[frame_slot % MAX_FRAMES_IN_FLIGHT];
        let tlas_id = rdg.track_buffer(gpu.tlas.handle);
        let bindings_id = rdg.track_buffer(gpu.bindings.handle);

        // 1. Clear retired static/dynamic slots (`blas = 0`) in GpuOnly VRAM first.
        if !self.clear_slots.is_empty() {
            let bytes = bytemuck::cast_slice::<_, u8>(&self.clear_slots);
            let need = bytes.len() as u64;
            if upload.clears.as_ref().is_none_or(|b| b.size < need) {
                upload.clears = Some(GpuBuffer::new(
                    Arc::clone(d),
                    MemoryClass::RayTracing,
                    "RayClearUpload",
                    need.max(1024).next_power_of_two(),
                    BufferUsage::STORAGE_BUFFER,
                    MemoryLocation::CpuToGpu,
                )?);
            }
            let buf = upload.clears.as_mut().unwrap();
            buf.write_mapped(0, bytes)?;
            let clear_id = rdg.track_buffer(buf.handle);
            let pc = ClearPush {
                slots_bda: buf.device_address,
                tlas_bda: gpu.tlas.device_address,
                count: self.clear_slots.len() as u32,
                max_slots: MAX_RAY_INSTANCES as u32,
            };
            rdg.add_system(
                "RaySceneClearPass",
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (clear_id, RdgBufferUsage::ComputeStorageRead),
                    (tlas_id, RdgBufferUsage::ComputeStorageWrite),
                ],
                GpuCommand::compute(pipelines.clear, &pc, [pc.count.div_ceil(64), 1, 1]),
                false,
            );
        }

        // 2. Scatter deduplicated dirty `RayPatch`es into GpuOnly VRAM.
        if !self.patches.is_empty() {
            let bytes = bytemuck::cast_slice::<_, u8>(&self.patches);
            let need = bytes.len() as u64;
            if upload.patches.as_ref().is_none_or(|b| b.size < need) {
                upload.patches = Some(GpuBuffer::new(
                    Arc::clone(d),
                    MemoryClass::RayTracing,
                    "RayPatchUpload",
                    need.max(4096).next_power_of_two(),
                    BufferUsage::STORAGE_BUFFER,
                    MemoryLocation::CpuToGpu,
                )?);
            }
            let buf = upload.patches.as_mut().unwrap();
            buf.write_mapped(0, bytes)?;
            let patch_id = rdg.track_buffer(buf.handle);
            let pc = PatchPush {
                patches_bda: buf.device_address,
                tlas_bda: gpu.tlas.device_address,
                bindings_bda: gpu.bindings.device_address,
                count: self.patches.len() as u32,
                max_slots: MAX_RAY_INSTANCES as u32,
            };
            rdg.add_system(
                "RayScenePatchPass",
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (patch_id, RdgBufferUsage::ComputeStorageRead),
                    (tlas_id, RdgBufferUsage::ComputeStorageWrite),
                    (bindings_id, RdgBufferUsage::ComputeStorageWrite),
                ],
                GpuCommand::compute(pipelines.patch, &pc, [pc.count.div_ceil(64), 1, 1]),
                false,
            );
        }

        // 3. Copy compact dynamic motion index/delta tail into `bindings_buf` at fixed `MOTION_TAIL_OFFSET`.
        self.motion.resize(self.motion.len().next_multiple_of(4), 0);
        let motion_len = self.motion.len() as u32;
        if !self.motion.is_empty() {
            let idx_bytes = bytemuck::cast_slice::<_, u8>(&self.motion);
            let delta_bytes = bytemuck::cast_slice::<_, u8>(&self.deltas);
            let total_motion = (idx_bytes.len() + delta_bytes.len()) as u64;
            ensure!(
                total_motion <= MOTION_TAIL_CAPACITY,
                "RayScene dynamic motion tail {} exceeds capacity {}",
                total_motion,
                MOTION_TAIL_CAPACITY
            );
            if upload.motion.as_ref().is_none_or(|b| b.size < total_motion) {
                upload.motion = Some(GpuBuffer::new(
                    Arc::clone(d),
                    MemoryClass::RayTracing,
                    "RayMotionUpload",
                    total_motion.max(4096).next_power_of_two(),
                    BufferUsage::TRANSFER_SRC,
                    MemoryLocation::CpuToGpu,
                )?);
            }
            let buf = upload.motion.as_mut().unwrap();
            buf.write_mapped(0, idx_bytes)?;
            if !delta_bytes.is_empty() {
                buf.write_mapped(idx_bytes.len(), delta_bytes)?;
            }
            let src_id = rdg.track_buffer(buf.handle);
            rdg.copy_buffer_range(
                "RaySceneMotionUpload",
                RdgQueue::AsyncCompute,
                src_id,
                0,
                bindings_id,
                MOTION_TAIL_OFFSET,
                total_motion,
            );
        }

        Ok((tlas_id, bindings_id, motion_len))
    }

    /// Upload dirty patches/clears/motion and emit 128m spatial-partitioned PTLAS writes/commands
    /// (`VK_NV_partitioned_acceleration_structure`). Steady frames touch ONLY `PTLAS_PARTITION_GLOBAL`
    /// plus the dirty static slots' 128m partitions!
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flush_to_ptlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        pipelines: RayUpdatePipelines,
        force_full_rebuild: bool,
        asset_blas_table: Option<(u64, BufferHandle, u32)>,
        deform_blas_table: Option<(u64, BufferHandle)>,
        cam_in_origin: glam::Vec3,
    ) -> Result<PreparedGpuPtlas> {
        let prev_dyn = self.prev_dyn_count;
        let (tlas_id, bindings_id, motion_len) =
            self.flush_patches_and_motion(d, rdg, frame_slot, pipelines)?;
        self.prev_dyn_count = self.dyn_count;
        self.prev_dyn_blas_hash = self.dyn_blas_hash;

        let (clod_anchor_pos, clod_tier_shifted) =
            self.resolve_clod_anchor(asset_blas_table, cam_in_origin);

        let static_count = self.static_high_water.saturating_sub(RAY_DYN_RESERVED) as u32;
        let dyn_count = self.dyn_count as u32;
        let need_dyn_cap = dyn_count
            .max(prev_dyn as u32)
            .max(1024)
            .next_power_of_two()
            .min(RAY_DYN_RESERVED as u32);
        let need_static_cap = static_count
            .max(2048)
            .next_power_of_two()
            .min((MAX_RAY_INSTANCES - RAY_DYN_RESERVED) as u32);
        let cap_grew = need_dyn_cap > self.ptlas_dyn_cap || need_static_cap > self.ptlas_static_cap;
        if cap_grew {
            self.ptlas_dyn_cap = self.ptlas_dyn_cap.max(need_dyn_cap);
            self.ptlas_static_cap = self.ptlas_static_cap.max(need_static_cap);
        }
        let (partition_count, partition_mask, partition_shift) = if self.ptlas_static_cap > 4096 {
            (256u32, 15u32, 4u32)
        } else {
            (64u32, 7u32, 3u32)
        };
        let config = PtlasConfig {
            instance_count: self.ptlas_dyn_cap + self.ptlas_static_cap,
            max_instance_per_partition: self.ptlas_static_cap.min(16_384),
            partition_count,
            max_instance_in_global_partition: self.ptlas_dyn_cap,
            fast_build: false,
        };

        let force_rebuild =
            !self.ptlas_initialized || force_full_rebuild || clod_tier_shifted || cap_grew;
        self.ptlas_initialized = true;

        let (dyn_emit_count, static_emit_count, dirty_static_buf) = if force_rebuild {
            (dyn_count, static_count, None)
        } else {
            self.ptlas_dirty_static_scratch.clear();
            let base = RAY_DYN_RESERVED as u32;
            for p in &self.patches {
                let s = p.inst.id_and_mask & 0x00FF_FFFF;
                if s >= base {
                    self.ptlas_dirty_static_scratch.push(s);
                }
            }
            for &s in &self.clear_slots {
                if s >= base {
                    self.ptlas_dirty_static_scratch.push(s);
                }
            }
            let gpu = self.gpu.as_mut().unwrap();
            let upload = &mut gpu.uploads[frame_slot % MAX_FRAMES_IN_FLIGHT];
            let dirty_buf = if !self.ptlas_dirty_static_scratch.is_empty() {
                let bytes = bytemuck::cast_slice::<_, u8>(&self.ptlas_dirty_static_scratch);
                let need = bytes.len() as u64;
                if upload
                    .ptlas_dirty_static
                    .as_ref()
                    .is_none_or(|b| b.size < need)
                {
                    upload.ptlas_dirty_static = Some(GpuBuffer::new(
                        Arc::clone(d),
                        MemoryClass::RayTracing,
                        "PtlasDirtyStaticSlots",
                        need.max(1024).next_power_of_two(),
                        BufferUsage::STORAGE_BUFFER,
                        MemoryLocation::CpuToGpu,
                    )?);
                }
                let b = upload.ptlas_dirty_static.as_mut().unwrap();
                b.write_mapped(0, bytes)?;
                Some((b.device_address, b.handle))
            } else {
                None
            };
            (
                dyn_count.max(prev_dyn as u32),
                self.ptlas_dirty_static_scratch.len() as u32,
                dirty_buf,
            )
        };

        let emit_total = dyn_emit_count + static_emit_count;
        let gpu = self.gpu.as_mut().unwrap();
        let upload = &mut gpu.uploads[frame_slot % MAX_FRAMES_IN_FLIGHT];
        let writes_need =
            (u64::from(emit_total.max(1))) * (std::mem::size_of::<PtlasWriteInstance>() as u64);
        if upload
            .ptlas_writes
            .as_ref()
            .is_none_or(|b| b.size < writes_need)
        {
            upload.ptlas_writes = Some(GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                "PtlasWriteInstances",
                writes_need.max(4096).next_power_of_two(),
                BufferUsage::STORAGE_BUFFER
                    | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
                MemoryLocation::GpuOnly,
            )?);
        }
        if upload.ptlas_cmds.is_none() {
            upload.ptlas_cmds = Some(GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                "PtlasIndirectCmds",
                32,
                BufferUsage::STORAGE_BUFFER
                    | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
                    | BufferUsage::INDIRECT_BUFFER,
                MemoryLocation::GpuOnly,
            )?);
        }
        let writes_buf = upload.ptlas_writes.as_ref().unwrap();
        let cmds_buf = upload.ptlas_cmds.as_ref().unwrap();
        let writes_id = rdg.track_buffer(writes_buf.handle);
        let cmds_id = rdg.track_buffer(cmds_buf.handle);

        let emit_pc = PtlasEmitPush {
            src_tlas_bda: gpu.tlas.device_address,
            dst_writes_bda: writes_buf.device_address,
            dst_cmds_bda: cmds_buf.device_address,
            bindings_bda: gpu.bindings.device_address,
            asset_blas_table_bda: asset_blas_table.map_or(0, |(bda, _, _)| bda),
            deform_blas_table_bda: deform_blas_table.map_or(0, |(bda, _)| bda),
            dirty_static_slots_bda: dirty_static_buf.map_or(0, |(bda, _)| bda),
            dyn_emit_count,
            static_emit_count,
            static_base: RAY_DYN_RESERVED as u32,
            ptlas_dyn_cap: self.ptlas_dyn_cap,
            partition_mask,
            partition_shift,
            max_slots: MAX_RAY_INSTANCES as u32,
            motion_len,
            clod_tier_count: asset_blas_table.map_or(1, |(_, _, t)| t),
            cam_x: clod_anchor_pos.x,
            cam_y: clod_anchor_pos.y,
            cam_z: clod_anchor_pos.z,
            _pad0: 0,
            _pad1: 0,
        };
        let mut emit_deps = vec![
            (tlas_id, RdgBufferUsage::ComputeStorageRead),
            (writes_id, RdgBufferUsage::ComputeStorageWrite),
            (cmds_id, RdgBufferUsage::ComputeStorageWrite),
            (bindings_id, RdgBufferUsage::ComputeStorageWrite),
        ];
        if let Some((_, handle, _)) = asset_blas_table {
            emit_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        if let Some((_, handle)) = deform_blas_table {
            emit_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        if let Some((_, handle)) = dirty_static_buf {
            emit_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        rdg.add_system(
            "RayScenePtlasEmitPass",
            RdgQueue::AsyncCompute,
            vec![],
            emit_deps,
            GpuCommand::compute(
                pipelines.ptlas_emit,
                &emit_pc,
                [emit_total.max(1).div_ceil(64), 1, 1],
            ),
            false,
        );
        rdg.mark_external_buffer_output(tlas_id);
        rdg.mark_external_buffer_output(bindings_id);

        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "PersistentRayPool", "Graphics");
            frame.audit_buffer(gpu.tlas.handle, site, true)?;
            frame.audit_buffer(gpu.bindings.handle, site, true)?;
            frame.audit_buffer(writes_buf.handle, site, true)?;
            frame.audit_buffer(cmds_buf.handle, site, true)?;
            if let Some(b) = &upload.patches {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.clears {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.motion {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.ptlas_dirty_static {
                frame.audit_buffer(b.handle, site, false)?;
            }
        }

        Ok(PreparedGpuPtlas {
            config,
            cmds_bda: cmds_buf.device_address,
            count_bda: cmds_buf.device_address + 24,
            cmds_handle: cmds_buf.handle,
            writes_handle: writes_buf.handle,
            bindings_bda: gpu.bindings.device_address,
            bindings_handle: gpu.bindings.handle,
            needs_coverage: self.dyn_needs_coverage || self.static_coverage_pages > 0,
            fixed_opaque: self.dyn_fixed_opaque && self.static_non_fixed_pages == 0,
            force_rebuild,
        })
    }

    /// Upload dirty patches/clears/motion and record the GPU Compute update & compaction passes
    /// for standard KHR TLAS build / `ALLOW_UPDATE` refit fallback.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flush_to_gpu(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        pipelines: RayUpdatePipelines,
        static_topology_changed: bool,
        asset_blas_table: Option<(u64, BufferHandle, u32)>,
        deform_blas_table: Option<(u64, BufferHandle)>,
        cam_in_origin: glam::Vec3,
    ) -> Result<PreparedGpuTlas> {
        let (tlas_id, bindings_id, motion_len) =
            self.flush_patches_and_motion(d, rdg, frame_slot, pipelines)?;
        let dyn_topology_changed =
            self.dyn_count != self.prev_dyn_count || self.dyn_blas_hash != self.prev_dyn_blas_hash;
        self.prev_dyn_count = self.dyn_count;
        self.prev_dyn_blas_hash = self.dyn_blas_hash;

        let (clod_anchor_pos, clod_tier_shifted) =
            self.resolve_clod_anchor(asset_blas_table, cam_in_origin);

        let static_count = self.static_high_water.saturating_sub(RAY_DYN_RESERVED) as u32;
        let dyn_count = self.dyn_count as u32;
        let total_count = dyn_count + static_count;

        let can_refit = !static_topology_changed
            && !dyn_topology_changed
            && !clod_tier_shifted
            && total_count > 0
            && total_count == self.prev_tlas_count
            && self.consecutive_refits < 16;
        if can_refit {
            self.consecutive_refits += 1;
        } else {
            self.consecutive_refits = 0;
        }
        self.prev_tlas_count = total_count;

        let gpu = self.gpu.as_mut().unwrap();
        let compact_buf_info = {
            let cb = gpu.ensure_compact_tlas(d)?;
            (cb.device_address, cb.handle)
        };
        let upload = &gpu.uploads[frame_slot % MAX_FRAMES_IN_FLIGHT];
        let compact_id = rdg.track_buffer(compact_buf_info.1);

        // 4. Deterministically compact `[0..dyn_count)` + `[RAY_DYN_RESERVED..static_high_water)`
        //    into `compact_tlas_buf` (`GpuOnly`), resolving indirect `.ndag` static & deformed BLAS handles!
        let compact_pc = CompactPush {
            src_tlas_bda: gpu.tlas.device_address,
            dst_tlas_bda: compact_buf_info.0,
            bindings_bda: gpu.bindings.device_address,
            asset_blas_table_bda: asset_blas_table.map_or(0, |(bda, _, _)| bda),
            deform_blas_table_bda: deform_blas_table.map_or(0, |(bda, _)| bda),
            dyn_count,
            static_base: RAY_DYN_RESERVED as u32,
            static_count,
            max_slots: MAX_RAY_INSTANCES as u32,
            motion_len,
            clod_tier_count: asset_blas_table.map_or(1, |(_, _, t)| t),
            cam_x: clod_anchor_pos.x,
            cam_y: clod_anchor_pos.y,
            cam_z: clod_anchor_pos.z,
            _pad0: 0,
        };
        let mut compact_deps = vec![
            (tlas_id, RdgBufferUsage::ComputeStorageRead),
            (compact_id, RdgBufferUsage::ComputeStorageWrite),
            (bindings_id, RdgBufferUsage::ComputeStorageWrite),
        ];
        if let Some((_, handle, _)) = asset_blas_table {
            compact_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        if let Some((_, handle)) = deform_blas_table {
            compact_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        rdg.add_system(
            "RaySceneCompactPass",
            RdgQueue::AsyncCompute,
            vec![],
            compact_deps,
            GpuCommand::compute(
                pipelines.compact,
                &compact_pc,
                [total_count.max(1).div_ceil(64), 1, 1],
            ),
            false,
        );
        rdg.mark_external_buffer_output(tlas_id);
        rdg.mark_external_buffer_output(bindings_id);

        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "PersistentRayPool", "Graphics");
            frame.audit_buffer(gpu.tlas.handle, site, true)?;
            frame.audit_buffer(gpu.bindings.handle, site, true)?;
            frame.audit_buffer(compact_buf_info.1, site, true)?;
            if let Some(b) = &upload.patches {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.clears {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.motion {
                frame.audit_buffer(b.handle, site, false)?;
            }
        }

        Ok(PreparedGpuTlas {
            compact_tlas_bda: compact_buf_info.0,
            compact_tlas_handle: compact_buf_info.1,
            bindings_bda: gpu.bindings.device_address,
            bindings_handle: gpu.bindings.handle,
            total_count,
            needs_coverage: self.dyn_needs_coverage || self.static_coverage_pages > 0,
            fixed_opaque: self.dyn_fixed_opaque && self.static_non_fixed_pages == 0,
            can_refit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(slot: u32, blas: u64) -> RayPatch {
        RayPatch {
            inst: RayInstance {
                transform: [0.0; 12],
                id_and_mask: slot | (3u32 << 24),
                flags: 0,
                blas,
            },
            bind: Binding {
                batch: blas,
                material: 1,
                tint: 0,
            },
        }
    }

    #[test]
    fn ray_slot_ops_deduplicate_patches_and_prevent_clear_from_wiping_reused_slots() {
        let mut pool = PersistentRayPool::default();
        pool.begin_frame(DVec3::ZERO);

        // Case 1: Wind restore followed by same-frame wind override on slot 10 -> 1 patch (pose).
        pool.push_patch(patch(10, 0x1000));
        pool.push_patch(patch(10, 0x2000));

        // Case 2: Wind restore followed by eviction (not reused) on slot 11 -> cleared, not patched.
        pool.push_patch(patch(11, 0x1100));
        pool.push_clear(11);

        // Case 3: Eviction followed by same-frame reuse on slot 12 -> patched with new BLAS, NOT cleared.
        pool.push_clear(12);
        pool.push_patch(patch(12, 0x1200));

        // Case 4: Wind restore -> eviction -> same-frame reuse on slot 13 -> patched with new BLAS only.
        pool.push_patch(patch(13, 0x1300));
        pool.push_clear(13);
        pool.push_patch(patch(13, 0x2300));

        pool.finalize_slot_ops();

        assert_eq!(pool.clear_slots, vec![11]);
        let mut got: Vec<(u32, u64)> = pool
            .patches
            .iter()
            .map(|p| (p.inst.id_and_mask & 0x00FF_FFFF, p.inst.blas))
            .collect();
        got.sort_unstable();
        assert_eq!(got, vec![(10, 0x2000), (12, 0x1200), (13, 0x2300)]);
    }

    #[test]
    fn dynamic_overflow_is_counted_and_static_budget_remains_ample() {
        let mut pool = PersistentRayPool::default();
        pool.begin_frame(DVec3::ZERO);
        let blas = Blas {
            address: 0x1000,
            data: 0x2000,
        };
        let surf = Surface {
            material: RayMaterial::default(),
            tint: 0,
            casts: true,
        };
        for _ in 0..(RAY_DYN_RESERVED + 5) {
            pool.emit_dynamic(Mat4::IDENTITY, blas, surf);
        }
        assert_eq!(
            pool.dyn_stats(),
            [RAY_DYN_RESERVED as u32, RAY_DYN_RESERVED as u32, 5]
        );
        const { assert!(MAX_RAY_INSTANCES - RAY_DYN_RESERVED >= 65_536) };
    }
}
