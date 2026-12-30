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
mod compact;
mod record;

pub(crate) use arena::SlabCursorReadbackPool;
pub(crate) use record::ClasSyncInput;

use arena::CompactArena;
use bytemuck::{Pod, Zeroable};
use engine_gpu_abi::{DAG_MAX_TRIANGLES, DAG_MAX_VERTICES};
use engine_rhi::{BufferHandle, PipelineHandle, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    GpuBuffer,
    mega::{
        CLUSTER_TEMPLATE_INFO_BYTES, ClusterBuildLimits, ClusterOp, ClusterOpMode, ClusterType,
        TRIANGLE_CLUSTER_INFO_BYTES,
    },
};

pub(super) const CLAS_FIRST_SLAB_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const CLAS_SLAB_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const TPL_FIRST_SLAB_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const TPL_SLAB_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CLAS_BATCH: usize = 2_048;
const MAX_TPL_BATCH: usize = 1_024;
/// Worst-case packed 3-byte u8 indices per cluster (`128 tris -> 32 quads * 12 B = 384 B`).
pub(super) const MAX_IDX_BYTES_PER_CLUSTER: u64 = 384;

/// Shared hardware build parameters differentiating CLAS builds vs Cluster-Template builds.
#[derive(Clone, Copy)]
pub(super) struct ClasKindSpec {
    pub(super) max_batch: usize,
    pub(super) op: ClusterOp,
    pub(super) ctype: ClusterType,
    pub(super) info_stride: usize,
    pub(super) align: u64,
    pub(super) tag: &'static str,
}

impl ClasKindSpec {
    pub(super) fn new(is_template: bool, cluster_align: u64, template_align: u64) -> Self {
        if is_template {
            Self {
                max_batch: MAX_TPL_BATCH,
                op: ClusterOp::BuildTriangleClusterTemplate,
                ctype: ClusterType::TriangleClusterTemplate,
                info_stride: CLUSTER_TEMPLATE_INFO_BYTES,
                align: template_align,
                tag: "Tpl",
            }
        } else {
            Self {
                max_batch: MAX_CLAS_BATCH,
                op: ClusterOp::BuildTriangleCluster,
                ctype: ClusterType::TriangleCluster,
                info_stride: TRIANGLE_CLUSTER_INFO_BYTES,
                align: cluster_align,
                tag: "Clas",
            }
        }
    }
}

pub(super) fn triangle_cluster_limits(op: ClusterOp, count: u32) -> ClusterBuildLimits {
    ClusterBuildLimits::triangle_clusters(
        op,
        ClusterOpMode::ImplicitDestinations,
        count,
        [DAG_MAX_TRIANGLES, DAG_MAX_VERTICES],
        [count * DAG_MAX_TRIANGLES, count * DAG_MAX_VERTICES],
        false,
    )
}

#[derive(Default)]
pub(super) struct ClasTable {
    pub(super) buf: Option<GpuBuffer>,
    pub(super) pages: u32,
}

impl ClasTable {
    #[inline]
    pub(super) fn bda(&self) -> u64 {
        self.buf.as_ref().map_or(0, |b| b.device_address)
    }

    #[inline]
    pub(super) fn handle(&self) -> Option<BufferHandle> {
        self.buf.as_ref().map(|b| b.handle)
    }
}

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
    pub(super) root_clas: ClasTable,
    pub(super) stream_clas: ClasTable,
    pub(super) clas_arena: CompactArena,
    /// Lazy per-page NV `TriangleClusterTemplate` tables (allocated only if `has_skin` pages exist).
    pub(super) root_tpl: ClasTable,
    pub(super) stream_tpl: ClasTable,
    pub(super) tpl_arena: CompactArena,
    pub(super) cursor_rb: SlabCursorReadbackPool,
    pub(super) has_any_skin_pages: bool,
}

impl ClasPagePool {
    #[inline]
    pub(crate) fn root_clas_bda(&self) -> u64 {
        self.root_clas.bda()
    }

    #[inline]
    pub(crate) fn stream_clas_bda(&self) -> u64 {
        self.stream_clas.bda()
    }

    #[inline]
    pub(crate) fn root_clas_handle(&self) -> Option<BufferHandle> {
        self.root_clas.handle()
    }

    #[inline]
    pub(crate) fn stream_clas_handle(&self) -> Option<BufferHandle> {
        self.stream_clas.handle()
    }

    #[inline]
    pub(crate) fn root_tpl_bda(&self) -> u64 {
        self.root_tpl.bda()
    }

    #[inline]
    pub(crate) fn stream_tpl_bda(&self) -> u64 {
        self.stream_tpl.bda()
    }

    #[inline]
    pub(crate) fn root_tpl_handle(&self) -> Option<BufferHandle> {
        self.root_tpl.handle()
    }

    #[inline]
    pub(crate) fn stream_tpl_handle(&self) -> Option<BufferHandle> {
        self.stream_tpl.handle()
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
            self.root_clas.buf.as_ref(),
            self.stream_clas.buf.as_ref(),
            self.root_tpl.buf.as_ref(),
            self.stream_tpl.buf.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            frame.audit_buffer(b.handle, site, false)?;
        }
        self.clas_arena.declare(frame, site)?;
        self.tpl_arena.declare(frame, site)?;
        self.cursor_rb.declare(frame, site)
    }
}
