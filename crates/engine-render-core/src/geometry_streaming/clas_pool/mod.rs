//! Per-Page NV CLAS & Cluster-Template Compacted Pool (`clas_pool`).
//!
//! Synchronizes 1:1 with `GeometryStreamingSystem`'s 64 KiB `RootPage` and 128 KiB
//! `StreamingPage` physical pools on GPUs supporting `VK_NV_cluster_acceleration_structure`:
//! - Maintains flat `GpuOnly` `u64` CLAS BDA lookup tables (`root/stream_clas_table`) indexed by
//!   `phys_slot * 512 + local_c` for every installed `.ndag` page.
//! - For pages with `PAGE_FLAG_HAS_SKIN`, lazily maintains matching `root/stream_tpl_table` lookup
//!   tables holding compacted NV `TriangleClusterTemplate` BDAs for zero-cost per-frame
//!   `INSTANTIATE_TRIANGLE_CLUSTER` in `DeformedMegaPool`.
//! - Stores compacted CLASes & Templates inside best-fit reused `CompactArena` slabs with zero-stall
//!   RDG cursor initialization, 2-frame delayed readback, and strict `N - 2` deferred retirement.

mod arena;
mod record;

use arena::CompactArena;
use bytemuck::{Pod, Zeroable};
use engine_rhi::{BufferHandle, PipelineHandle, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::GpuBuffer;

pub(super) const CLAS_FIRST_SLAB_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const CLAS_SLAB_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const TPL_FIRST_SLAB_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const TPL_SLAB_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const MAX_CLAS_BATCH: usize = 2_048;
pub(super) const MAX_TPL_BATCH: usize = 1_024;
/// Worst-case packed 3-byte u8 indices per cluster (`128 tris -> 32 quads * 12 B = 384 B`).
pub(super) const MAX_IDX_BYTES_PER_CLUSTER: u64 = 384;
pub(super) const MAX_MESHLET_VERTS_U32: u32 = engine_gpu_abi::dag_limits::MAX_MESHLET_VERTS as u32;
pub(super) const MAX_MESHLET_TRIS_U32: u32 = engine_gpu_abi::dag_limits::MAX_MESHLET_TRIS as u32;

/// Lifecycle event emitted by `GeometryStreamingSystem` for `ClasPagePool`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PageClasEvent {
    Installed {
        is_root: bool,
        phys_slot: u32,
        cluster_base: u32,
        cluster_count: u32,
        has_skin: bool,
    },
    Evicted {
        is_root: bool,
        phys_slot: u32,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct ClasPipelines {
    pub clear_pages: PipelineHandle,
    pub prepare: PipelineHandle,
    pub prepare_templates: PipelineHandle,
    pub plan_move: PipelineHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct ClasClusterJob {
    pub(super) page_bda: u64,
    pub(super) packed_cluster: u32,
    pub(super) _pad0: u32,
}
const _: () = assert!(size_of::<ClasClusterJob>() == 16);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct ClasClearPush {
    pub(super) root_clas_bda: u64,
    pub(super) stream_clas_bda: u64,
    pub(super) root_tpl_bda: u64,
    pub(super) stream_tpl_bda: u64,
    pub(super) slots_bda: u64,
    pub(super) count: u32,
    pub(super) _pad0: u32,
}
crate::assert_push_abi!(ClasClearPush => crate::shaders::CLAS_CLEAR_PAGES_COMP_PUSH_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct ClasPreparePush {
    pub(super) jobs_bda: u64,
    pub(super) tri_infos_bda: u64,
    pub(super) target_slots_bda: u64,
    pub(super) scratch_idx_bda: u64,
    pub(super) counters_bda: u64,
    pub(super) job_count: u32,
    pub(super) max_scratch_idx_bytes: u32,
}
crate::assert_push_abi!(ClasPreparePush =>
    crate::shaders::CLAS_PREPARE_COMP_PUSH_BYTES,
    crate::shaders::CLAS_PREPARE_TEMPLATES_COMP_PUSH_BYTES,
);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct ClasPlanMovePush {
    pub(super) counters_bda: u64,
    pub(super) tmp_addrs_bda: u64,
    pub(super) tmp_sizes_bda: u64,
    pub(super) target_slots_bda: u64,
    pub(super) move_srcs_bda: u64,
    pub(super) move_dsts_bda: u64,
    pub(super) root_clas_bda: u64,
    pub(super) stream_clas_bda: u64,
    pub(super) slab_cursor_bda: u64,
    pub(super) readback_cursor_bda: u64,
    pub(super) slab_base_bda: u64,
    pub(super) slab_capacity_blocks: u32,
    pub(super) align_bytes: u32,
}
crate::assert_push_abi!(ClasPlanMovePush => crate::shaders::CLAS_PLAN_MOVE_COMP_PUSH_BYTES);

#[derive(Default)]
pub(crate) struct ClasPagePool {
    root_clas_table: Option<GpuBuffer>,
    root_table_pages: u32,
    stream_clas_table: Option<GpuBuffer>,
    stream_table_pages: u32,
    clas_arena: CompactArena,
    /// Lazy per-page NV `TriangleClusterTemplate` tables (allocated only if `has_skin` pages exist).
    root_tpl_table: Option<GpuBuffer>,
    root_tpl_pages: u32,
    stream_tpl_table: Option<GpuBuffer>,
    stream_tpl_pages: u32,
    tpl_arena: CompactArena,
    has_any_skin_pages: bool,
}

impl ClasPagePool {
    #[inline]
    pub(crate) fn root_clas_bda(&self) -> u64 {
        self.root_clas_table
            .as_ref()
            .map_or(0, |b| b.device_address)
    }

    #[inline]
    pub(crate) fn stream_clas_bda(&self) -> u64 {
        self.stream_clas_table
            .as_ref()
            .map_or(0, |b| b.device_address)
    }

    #[inline]
    pub(crate) fn root_clas_handle(&self) -> Option<BufferHandle> {
        self.root_clas_table.as_ref().map(|b| b.handle)
    }

    #[inline]
    pub(crate) fn stream_clas_handle(&self) -> Option<BufferHandle> {
        self.stream_clas_table.as_ref().map(|b| b.handle)
    }

    #[inline]
    pub(crate) fn root_tpl_bda(&self) -> u64 {
        self.root_tpl_table.as_ref().map_or(0, |b| b.device_address)
    }

    #[inline]
    pub(crate) fn stream_tpl_bda(&self) -> u64 {
        self.stream_tpl_table
            .as_ref()
            .map_or(0, |b| b.device_address)
    }

    #[inline]
    pub(crate) fn root_tpl_handle(&self) -> Option<BufferHandle> {
        self.root_tpl_table.as_ref().map(|b| b.handle)
    }

    #[inline]
    pub(crate) fn stream_tpl_handle(&self) -> Option<BufferHandle> {
        self.stream_tpl_table.as_ref().map(|b| b.handle)
    }

    pub(crate) fn slab_handles(&self) -> impl Iterator<Item = BufferHandle> + '_ {
        self.clas_arena.slabs.iter().map(|s| s.storage.handle)
    }

    pub(crate) fn tpl_slab_handles(&self) -> impl Iterator<Item = BufferHandle> + '_ {
        self.tpl_arena.slabs.iter().map(|s| s.storage.handle)
    }

    pub(crate) fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> anyhow::Result<()> {
        for b in [
            self.root_clas_table.as_ref(),
            self.stream_clas_table.as_ref(),
            self.root_tpl_table.as_ref(),
            self.stream_tpl_table.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            frame.audit_buffer(b.handle, site, false)?;
        }
        self.clas_arena.declare(frame, site)?;
        self.tpl_arena.declare(frame, site)
    }
}
