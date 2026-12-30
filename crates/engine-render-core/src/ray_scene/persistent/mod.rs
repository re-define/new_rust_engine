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
use super::static_emit::static_row_transform;
use super::surfaces::{Binding, Blas, Surface};
use buffers::RayGpuBuffers;
use bytemuck::{Pod, Zeroable};
use engine_assets::StaticPage;
use engine_rhi::{BufferHandle, GeometryInstanceFlags, PipelineHandle};
use engine_rhi_vulkan::mega::{PtlasConfig, RayInstance};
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

mod buffers;
mod gpu_ops;
mod ptlas;
mod static_sync;
#[cfg(test)]
mod tests;

pub(in crate::ray_scene) use gpu_ops::FlushInput;
pub(in crate::ray_scene) use static_sync::StaticSyncInput;

#[derive(Clone, Copy)]
pub(crate) struct RayUpdatePipelines {
    pub patch: PipelineHandle,
    pub clear: PipelineHandle,
    pub compact: PipelineHandle,
    pub ptlas_emit: PipelineHandle,
}

#[derive(Clone, Copy)]
pub(in crate::ray_scene) struct RaySurfaceFlags {
    pub(in crate::ray_scene) needs_coverage: bool,
    pub(in crate::ray_scene) fixed_opaque: bool,
    pub(in crate::ray_scene) opaque_geometry: bool,
    pub(in crate::ray_scene) has_interpreted: bool,
    pub(in crate::ray_scene) has_cutout_interpreted: bool,
}

#[derive(Default)]
struct StaticPageCounts {
    coverage: u32,
    cutout: u32,
    non_fixed: u32,
    interpreted: u32,
    cutout_interpreted: u32,
}

impl StaticPageCounts {
    fn add(&mut self, page: &RayResidentPage) {
        self.coverage += u32::from(page.coverage);
        self.cutout += u32::from(page.cutout);
        self.non_fixed += u32::from(page.non_fixed_opaque);
        self.interpreted += u32::from(page.interpreted);
        self.cutout_interpreted += u32::from(page.cutout_interpreted);
    }

    fn sub(&mut self, page: &RayResidentPage) {
        self.coverage -= u32::from(page.coverage);
        self.cutout -= u32::from(page.cutout);
        self.non_fixed -= u32::from(page.non_fixed_opaque);
        self.interpreted -= u32::from(page.interpreted);
        self.cutout_interpreted -= u32::from(page.cutout_interpreted);
    }
}

#[derive(Clone, Copy)]
struct DynSurfaceState {
    needs_coverage: bool,
    has_cutout: bool,
    fixed_opaque: bool,
    has_interpreted: bool,
    has_cutout_interpreted: bool,
}

impl Default for DynSurfaceState {
    fn default() -> Self {
        Self {
            needs_coverage: false,
            has_cutout: false,
            fixed_opaque: true,
            has_interpreted: false,
            has_cutout_interpreted: false,
        }
    }
}

impl DynSurfaceState {
    #[inline]
    fn observe(&mut self, surface: Surface) {
        self.needs_coverage |= surface.material.cutout && surface.casts;
        self.has_cutout |= surface.material.cutout;
        self.fixed_opaque &= !surface.material.cutout && !surface.material.interpreted;
        self.has_interpreted |= surface.material.interpreted;
        self.has_cutout_interpreted |= surface.material.cutout_interpreted;
    }

    #[inline]
    fn combine(self, counts: &StaticPageCounts) -> RaySurfaceFlags {
        RaySurfaceFlags {
            needs_coverage: self.needs_coverage || counts.coverage > 0,
            fixed_opaque: self.fixed_opaque && counts.non_fixed == 0,
            opaque_geometry: !self.has_cutout && counts.cutout == 0,
            has_interpreted: self.has_interpreted || counts.interpreted > 0,
            has_cutout_interpreted: self.has_cutout_interpreted || counts.cutout_interpreted > 0,
        }
    }
}

const ABSENT: u32 = u32::MAX;

struct RayResidentPage {
    page: Arc<StaticPage>,
    blas: Blas,
    material: RayMaterial,
    ranges: Vec<Range<usize>>,
    seen_epoch: u64,
    /// Indirect `.ndag` runtime asset ID (`ABSENT` if non-DAG) and position in `aid_residents[aid]`.
    aid: u32,
    aid_pos: u32,
    coverage: bool,
    cutout: bool,
    non_fixed_opaque: bool,
    interpreted: bool,
    cutout_interpreted: bool,
    dirty: bool,
}

struct PagePatchData {
    delta: glam::Vec3,
    mask_hi: u32,
    flags: u32,
    blas: u64,
    bind: Binding,
}

impl RayResidentPage {
    fn patch_data(&self, origin: DVec3) -> PagePatchData {
        PagePatchData {
            delta: (self.page.origin - origin).as_vec3(),
            mask_hi: (2u32 | u32::from(self.page.cast_shadow)) << 24,
            flags: if self.material.cutout {
                GeometryInstanceFlags::FORCE_NO_OPAQUE.as_raw() << 24
            } else {
                0
            },
            blas: self.blas.address,
            bind: Binding {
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

/// Persistent GPU-backed static & dynamic RayScene instance/binding manager.
pub(super) struct PersistentRayPool {
    gpu: Option<RayGpuBuffers>,
    scene_origin: DVec3,
    origin_initialized: bool,
    lookup: Vec<u32>,
    fast_geo_lookup: Vec<u32>,
    residents: Vec<RayResidentPage>,
    /// Reverse index `aid -> resident indices` for O(affected pages) incremental PTLAS updates
    /// when `DagBlasPool` rebuilds 1–5 `.ndag` assets on a streaming frame.
    aid_residents: Vec<Vec<u32>>,
    /// Stage only changed pages until the full resident row count has been validated.
    pending_pages: Vec<(Arc<StaticPage>, Blas)>,
    free_ranges: Vec<Range<usize>>,
    free_dirty: bool,
    static_high_water: usize,
    sync_epoch: u64,
    static_counts: StaticPageCounts,
    /// Static slots currently suppressed (`blas == 0`) because their near-field wind pose is
    /// emitted into `PTLAS_PARTITION_GLOBAL` (0..dyn_count). Steady-state wind touches ZERO static
    /// partitions; only entry (clear once) and exit (restore once) touch the static slot.
    wind_hidden_static: std::collections::HashMap<u32, (u64, RayPatch)>,
    /// Overflow fallback restores only if `dyn_count >= RAY_DYN_RESERVED`.
    wind_fallback_restores: Vec<RayPatch>,
    prev_dyn_count: usize,
    prev_dyn_blas_hash: u64,
    prev_tlas_count: u32,
    consecutive_refits: u32,
    /// Last 16m quantized camera anchor used for GPU-driven CLOD tier selection (prevents refit
    /// instability and forces a clean TLAS `BUILD` only when crossing a 16m cell boundary).
    last_clod_anchor: Option<[i32; 3]>,
    /// Monotonic adaptive PTLAS dynamic, static, and per-partition capacity bounds.
    ptlas_dyn_cap: u32,
    ptlas_static_cap: u32,
    ptlas_max_per_part: u32,
    ptlas_partition_count: u32,
    ptlas_initialized: bool,
    /// O(1) CPU spatial partition occupancy histogram matching GPU 32 m wrapped cell assignment.
    partition_counts: Vec<u32>,
    /// Last GPU-written `(transform[3], transform[11])` per static slot `0..`.
    static_slot_xz: Vec<[f32; 2]>,
    /// Current partition bucket per static slot `0..` (valid when `ptlas_partition_count > 0`).
    static_slot_part: Vec<u16>,
    ptlas_dirty_static_scratch: Vec<u32>,
    ptlas_update_static_scratch: Vec<u32>,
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
    dyn_surface: DynSurfaceState,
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
            aid_residents: Vec::new(),
            pending_pages: Vec::new(),
            free_ranges: Vec::new(),
            free_dirty: false,
            static_high_water: RAY_DYN_RESERVED,
            sync_epoch: 0,
            static_counts: StaticPageCounts::default(),
            wind_hidden_static: std::collections::HashMap::new(),
            wind_fallback_restores: Vec::new(),
            prev_dyn_count: 0,
            prev_dyn_blas_hash: 0,
            prev_tlas_count: 0,
            consecutive_refits: 0,
            last_clod_anchor: None,
            ptlas_dyn_cap: 0,
            ptlas_static_cap: 0,
            ptlas_max_per_part: 0,
            ptlas_partition_count: 0,
            ptlas_initialized: false,
            partition_counts: Vec::new(),
            static_slot_xz: Vec::new(),
            static_slot_part: Vec::new(),
            ptlas_dirty_static_scratch: Vec::new(),
            ptlas_update_static_scratch: Vec::new(),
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
            dyn_surface: DynSurfaceState::default(),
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
    pub(super) flags: RaySurfaceFlags,
    pub(super) can_refit: bool,
}

pub(super) struct PreparedGpuPtlas {
    pub(super) config: PtlasConfig,
    pub(super) cmds_bda: u64,
    pub(super) count_bda: u64,
    pub(super) cmds_handle: BufferHandle,
    pub(super) writes_handle: BufferHandle,
    pub(super) updates_handle: Option<BufferHandle>,
    pub(super) bindings_bda: u64,
    pub(super) bindings_handle: BufferHandle,
    pub(super) flags: RaySurfaceFlags,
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
        self.dyn_surface = DynSurfaceState::default();
    }

    #[inline]
    fn surface_flags(&self) -> RaySurfaceFlags {
        self.dyn_surface.combine(&self.static_counts)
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
    /// frame so `patches` and `clear_slots` are strictly disjoint and duplicate-free, then update
    /// the O(1) CPU spatial partition occupancy histogram for all patched static slots.
    fn finalize_slot_ops(&mut self) {
        let pidx = &self.slot_patch_idx;
        let epoch = self.patch_epoch;
        let stamp = &self.slot_stamp;
        self.clear_slots.retain(|&s| {
            let idx = s as usize;
            debug_assert!(idx < stamp.len() && stamp[idx] == epoch);
            pidx[idx] == ABSENT
        });
        self.sync_static_partition_tracking();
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
        self.emit_dynamic_pretransposed(super::transform(model), blas, surface);
    }

    #[inline]
    pub(super) fn emit_dynamic_pretransposed(
        &mut self,
        transform: [f32; 12],
        blas: Blas,
        surface: Surface,
    ) {
        if self.dyn_count >= RAY_DYN_RESERVED {
            self.dyn_dropped = self.dyn_dropped.saturating_add(1);
            return;
        }
        let slot = self.dyn_count as u32;
        self.dyn_count += 1;
        let mask = 2 | u32::from(surface.casts);
        self.dyn_surface.observe(surface);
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
                transform,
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
