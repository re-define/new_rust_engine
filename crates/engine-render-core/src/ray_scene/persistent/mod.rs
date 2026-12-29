//! Persistent `GpuOnly` RayScene Instance & Binding Pool (`PersistentRayPool`).
//!
//! Anchors all TLAS instances in 1024m quantized `scene_origin` space so static HLOD
//! and `FastGeoStaticCluster` pages stay bit-identical across camera motion.
//!
//! Layout (`MAX_RAY_INSTANCES = RAY_DYN_RESERVED + RAY_STATIC_CAPACITY`):
//! - `[0 .. RAY_DYN_RESERVED)` (`0 .. 65_536`): dynamic rigid, articulated, skinned, and
//!   dynamic wind entities written per frame via compact staging patches.
//! - `[RAY_DYN_RESERVED .. static_high_water)`: persistent static/FastGeo ray slots
//!   allocated per `StaticPage` with free-range reuse. Steady frames emit ZERO
//!   static transforms and ZERO static `RayPatch`es (only ~100 near-field wind overrides).
//!
//! On the GPU, `cs_patch_slots` + `cs_clear_slots` update persistent `GpuOnly` VRAM in place,
//! and `cs_compact_tlas` deterministically packs `[0..dyn_count)` + `[RAY_DYN_RESERVED..static_high_water)`
//! into `compact_tlas_buf` (`GpuOnly`) for direct hardware TLAS build or `ALLOW_UPDATE` refit!

use super::RayMaterial;
use super::surfaces::{Binding, Blas, Surface};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue};
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_assets::StaticPage;
use engine_rhi::{
    BufferHandle, BufferUsage, GeometryInstanceFlags, PipelineHandle, ResourceSiteDesc,
};
use engine_rhi_vulkan::{
    GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation, VulkanDevice,
    mega::{PtlasConfig, PtlasWriteInstance, RayInstance},
};
use glam::{DVec3, Mat4};
use std::ops::Range;
use std::sync::Arc;

pub(crate) const RAY_DYN_RESERVED: usize = 65_536;
// A raster assembly occupies one GPUScene row but can expand into several ray instances.
// Keep its dynamic slots separate from the full static page budget and keep slot IDs stable.
const RAY_STATIC_CAPACITY: usize = crate::layout::GPU_MAX_INSTANCES as usize;
const MAX_RAY_INSTANCES: usize = RAY_DYN_RESERVED + RAY_STATIC_CAPACITY;
const _: () = assert!(MAX_RAY_INSTANCES <= 1 << 24);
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
mod static_sync;
#[cfg(test)]
mod tests;

pub(in crate::ray_scene) use gpu_ops::FlushInput;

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
    /// Stage only changed pages until the full resident row count has been validated.
    pending_pages: Vec<(Arc<StaticPage>, Blas)>,
    free_ranges: Vec<Range<usize>>,
    free_dirty: bool,
    static_high_water: usize,
    sync_epoch: u64,
    static_coverage_pages: u32,
    static_non_fixed_pages: u32,
    /// Original static patches restored before the next frame’s wind overrides.
    wind_restores: Vec<RayPatch>,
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
    /// Eligible (page ID, row) pairs, stable across resident swap-removals.
    wind_rows: Vec<(u32, usize)>,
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
            pending_pages: Vec::new(),
            free_ranges: Vec::new(),
            free_dirty: false,
            static_high_water: RAY_DYN_RESERVED,
            sync_epoch: 0,
            static_coverage_pages: 0,
            static_non_fixed_pages: 0,
            wind_restores: Vec::new(),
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
            wind_rows: Vec::new(),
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
            // Supersede any earlier patch on this slot (e.g. a `wind_restores`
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
        let pidx = &self.slot_patch_idx;
        let epoch = self.patch_epoch;
        let stamp = &self.slot_stamp;
        self.clear_slots.retain(|&s| {
            let idx = s as usize;
            debug_assert!(idx < stamp.len() && stamp[idx] == epoch);
            pidx[idx] == ABSENT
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
}
