//! GPU-Driven `.ndag` Cluster-BLAS Assembly & Compaction Pool (`dag_blas`).
//!
//! Assembles hardware Cluster-BLASes (`BUILD_CLUSTERS_BOTTOM_LEVEL`) directly from
//! `ClasPagePool`'s compacted Per-Page CLASes with zero duplicate vertex/attribute buffers.

mod prepare;
mod record;
mod slab;

pub(in crate::ray_scene) use prepare::DagBlasSyncInput;

use crate::geometry_streaming::clas_pool::SlabCursorReadbackPool;
use bytemuck::{Pod, Zeroable};
use engine_rhi::{BufferHandle, PipelineHandle, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{GpuBuffer, MAX_FRAMES_IN_FLIGHT};
use slab::{BlasScratch, BlasSlab};

/// High-bit sentinel in `PersistentRayPool::src_tlas[slot].blas` indicating an indirect
/// `.ndag` Cluster-BLAS slot resolved on GPU by `cs_compact_tlas`.
pub(crate) const DAG_BLAS_TAG_BIT: u64 = 1u64 << 63;
/// Number of GPU-selected CLOD distance tiers per `.ndag` asset (`Near < 35m`, `Mid 35..100m`, `Far >= 100m`).
pub(crate) const DAG_CLOD_TIERS: u32 = 3;

pub(super) const BLAS_FIRST_SLAB_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const BLAS_SLAB_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const MAX_BLAS_BATCH: usize = 256;
pub(super) const MAX_CLUSTER_REFS_PER_BATCH: usize = 32_768;
pub(super) const MAX_CLUSTERS_PER_SINGLE_BLAS: u32 = 4_096;

#[derive(Clone, Copy)]
pub(crate) struct BlasPipelines {
    pub select: PipelineHandle,
    pub plan_move: PipelineHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct BlasSelectJob {
    pub(super) asset_desc_bda: u64,
    pub(super) asset_slot: u32,
    pub(super) error_threshold: f32,
    pub(super) min_voxel_error: f32,
    pub(super) write_count: u32,
}
const _: () = assert!(size_of::<BlasSelectJob>() == 24);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct BlasSelectPush {
    pub(super) jobs_bda: u64,
    pub(super) root_table_bda: u64,
    pub(super) stream_table_bda: u64,
    pub(super) root_clas_bda: u64,
    pub(super) stream_clas_bda: u64,
    pub(super) asset_blas_table_bda: u64,
    pub(super) blas_infos_bda: u64,
    pub(super) blas_slots_bda: u64,
    pub(super) cluster_refs_bda: u64,
    pub(super) counters_bda: u64,
    pub(super) job_count: u32,
    pub(super) max_cluster_refs: u32,
}
crate::assert_push_abi!(BlasSelectPush => crate::shaders::BLAS_SELECT_COMP_PUSH_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct BlasPlanMovePush {
    pub(super) counters_bda: u64,
    pub(super) tmp_addrs_bda: u64,
    pub(super) tmp_sizes_bda: u64,
    pub(super) blas_slots_bda: u64,
    pub(super) move_srcs_bda: u64,
    pub(super) move_dsts_bda: u64,
    pub(super) asset_blas_table_bda: u64,
    pub(super) slab_cursor_bda: u64,
    pub(super) readback_cursor_bda: u64,
    pub(super) slab_base_bda: u64,
    pub(super) slab_capacity_blocks: u32,
    pub(super) align_bytes: u32,
}
crate::assert_push_abi!(BlasPlanMovePush => crate::shaders::BLAS_PLAN_MOVE_COMP_PUSH_BYTES);

#[derive(Default)]
pub(crate) struct DagBlasPool {
    asset_blas_table: Option<GpuBuffer>,
    /// Per-slot last built `GeometryStreamingSystem::revisions[aid]` (`u32::MAX` = unbuilt).
    built_revisions: Vec<u32>,
    /// Slab ID currently holding each slot's compacted Cluster-BLAS.
    slot_slab: Vec<Option<u32>>,
    slabs: Vec<BlasSlab>,
    active_slab: Option<usize>,
    next_slab_id: u32,
    cursor_rb: SlabCursorReadbackPool,
    scratch: Option<BlasScratch>,
    /// Grow-only per-flight-slot upload buffers avoiding per-rebuild `GpuBuffer` allocations.
    jobs_upload: [Option<GpuBuffer>; MAX_FRAMES_IN_FLIGHT],
}

impl DagBlasPool {
    #[inline]
    pub(crate) fn encode_indirect_blas(slot: u32) -> u64 {
        DAG_BLAS_TAG_BIT | u64::from(slot)
    }

    #[inline]
    pub(crate) fn decode_indirect_blas(address: u64) -> Option<u32> {
        ((address & DAG_BLAS_TAG_BIT) != 0).then_some((address & !DAG_BLAS_TAG_BIT) as u32)
    }

    #[inline]
    pub(crate) fn table_bda(&self) -> u64 {
        self.asset_blas_table
            .as_ref()
            .map_or(0, |b| b.device_address)
    }

    #[inline]
    pub(crate) fn table_handle(&self) -> Option<BufferHandle> {
        self.asset_blas_table.as_ref().map(|b| b.handle)
    }

    pub(crate) fn slab_handles(&self) -> impl Iterator<Item = BufferHandle> + '_ {
        self.slabs.iter().map(|s| s.storage.handle)
    }

    pub(crate) fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> anyhow::Result<()> {
        if let Some(b) = &self.asset_blas_table {
            frame.audit_buffer(b.handle, site, false)?;
        }
        for s in &self.slabs {
            frame.audit_buffer(s.storage.handle, site, false)?;
            frame.audit_buffer(s.cursor_gpu.handle, site, false)?;
        }
        self.cursor_rb.declare(frame, site)?;
        if let Some(sc) = &self.scratch {
            sc.declare(frame, site)?;
        }
        for up in self.jobs_upload.iter().flatten() {
            frame.audit_buffer(up.handle, site, false)?;
        }
        Ok(())
    }
}
