//! GPU-Driven `.ndag` Cluster-BLAS Assembly & Compaction Pool (`dag_blas.rs`).
//!
//! Assembles hardware Cluster-BLASes (`BUILD_CLUSTERS_BOTTOM_LEVEL`) directly from
//! `ClasPagePool`'s compacted Per-Page CLASes with zero duplicate vertex/attribute buffers:
//! - Every `.ndag`-backed static mesh (including small props & HLOD proxies) binds in
//!   `PersistentRayPool` with `blas = DAG_BLAS_TAG_BIT | runtime_asset_id` and `batch = 0`.
//! - When an asset's `.ndag` pages install or evict (`geom.revisions[aid]` advances),
//!   `DagBlasPool` batches all dirty assets into ONE 4-stage `AsyncCompute` pipeline:
//!   `cs_blas_select -> BUILD_CLUSTERS_BOTTOM_LEVEL (IMPLICIT) -> cs_blas_plan_move -> MOVE_OBJECTS`.
//! - Steady frames with no geometry-streaming page changes dispatch **0 passes** and reuse
//!   every resident Cluster-BLAS at zero CPU/GPU cost!

use crate::geometry_streaming::{ClasPagePool, GeometryStreamingSystem};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_rhi::{BufferHandle, BufferUsage, PipelineHandle, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
    mega::{
        AccelerationBuild, Bottom, ClusterBuildLimits, ClusterOpMode, ClusterType,
        MoveObjectsInfo, NvIndirectBuild,
    },
};
use std::sync::Arc;

/// High-bit sentinel in `PersistentRayPool::src_tlas[slot].blas` indicating an indirect
/// `.ndag` Cluster-BLAS slot resolved on GPU by `cs_compact_tlas`.
pub(crate) const DAG_BLAS_TAG_BIT: u64 = 1u64 << 63;
/// Number of GPU-selected CLOD distance tiers per `.ndag` asset (`Near < 35m`, `Mid 35..100m`, `Far >= 100m`).
pub(crate) const DAG_CLOD_TIERS: u32 = 3;

const BLAS_FIRST_SLAB_BYTES: u64 = 4 * 1024 * 1024;
const BLAS_SLAB_BYTES: u64 = 16 * 1024 * 1024;
const MAX_BLAS_BATCH: usize = 256;
const MAX_CLUSTER_REFS_PER_BATCH: usize = 32_768;
const MAX_CLUSTERS_PER_SINGLE_BLAS: u32 = 4_096;

#[derive(Clone, Copy)]
pub(crate) struct BlasPipelines {
    pub select: PipelineHandle,
    pub plan_move: PipelineHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlasSelectJob {
    asset_desc_bda: u64,
    asset_slot: u32,
    error_threshold: f32,
    min_voxel_error: f32,
    write_count: u32,
}
const _: () = assert!(size_of::<BlasSelectJob>() == 24);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlasSelectPush {
    jobs_bda: u64,
    root_table_bda: u64,
    stream_table_bda: u64,
    root_clas_bda: u64,
    stream_clas_bda: u64,
    asset_blas_table_bda: u64,
    blas_infos_bda: u64,
    blas_slots_bda: u64,
    cluster_refs_bda: u64,
    counters_bda: u64,
    job_count: u32,
    max_cluster_refs: u32,
}
crate::assert_push_abi!(BlasSelectPush => crate::shaders::BLAS_SELECT_COMP_PUSH_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlasPlanMovePush {
    counters_bda: u64,
    tmp_addrs_bda: u64,
    tmp_sizes_bda: u64,
    blas_slots_bda: u64,
    move_srcs_bda: u64,
    move_dsts_bda: u64,
    asset_blas_table_bda: u64,
    slab_cursor_bda: u64,
    readback_cursor_bda: u64,
    slab_base_bda: u64,
    slab_capacity_blocks: u32,
    align_bytes: u32,
}
crate::assert_push_abi!(BlasPlanMovePush => crate::shaders::BLAS_PLAN_MOVE_COMP_PUSH_BYTES);

struct BlasSlab {
    id: u32,
    storage: GpuBuffer,
    base_bda: u64,
    capacity_blocks: u32,
    cursor_gpu: GpuBuffer,
    cursor_readback: [GpuBuffer; MAX_FRAMES_IN_FLIGHT],
    confirmed_blocks: u32,
    in_flight_upper_blocks: [u32; MAX_FRAMES_IN_FLIGHT],
    live_slots: u32,
    needs_init: bool,
}

impl BlasSlab {
    fn new(d: &Arc<VulkanDevice>, id: u32, align: u64, min_bytes: u64) -> Result<Self> {
        let base_size = if id == 0 {
            BLAS_FIRST_SLAB_BYTES
        } else {
            BLAS_SLAB_BYTES
        };
        let slab_bytes = base_size.max(min_bytes.next_power_of_two());
        let storage = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("BlasArenaSlab_{id}"),
            slab_bytes + align,
            BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let base_bda = storage.device_address.next_multiple_of(align);
        let capacity_blocks = (slab_bytes / align) as u32;
        let cursor_gpu = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("BlasSlabCursor_{id}"),
            16,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let mut cursor_readback = Vec::with_capacity(MAX_FRAMES_IN_FLIGHT);
        for slot in 0..MAX_FRAMES_IN_FLIGHT {
            let mut rb = GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::Readback,
                &format!("BlasSlabCursorRb_{id}_{slot}"),
                16,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuToCpu,
            )?;
            rb.write_mapped(0, &0u32.to_le_bytes())?;
            cursor_readback.push(rb);
        }
        Ok(Self {
            id,
            storage,
            base_bda,
            capacity_blocks,
            cursor_gpu,
            cursor_readback: cursor_readback.try_into().ok().unwrap(),
            confirmed_blocks: 0,
            in_flight_upper_blocks: [0; MAX_FRAMES_IN_FLIGHT],
            live_slots: 0,
            needs_init: true,
        })
    }

    fn poll_completed_slot(&mut self, frame_slot: usize) {
        let s = frame_slot % MAX_FRAMES_IN_FLIGHT;
        if let Ok(bytes) = self.cursor_readback[s].read_mapped()
            && bytes.len() >= 4
        {
            let v = u32::from_le_bytes(bytes[..4].try_into().unwrap());
            self.confirmed_blocks = self.confirmed_blocks.max(v);
        }
        self.in_flight_upper_blocks[s] = 0;
    }

    fn conservative_used_blocks(&self) -> u32 {
        let inflight: u32 = self.in_flight_upper_blocks.iter().copied().sum();
        self.confirmed_blocks.saturating_add(inflight)
    }

    fn has_room(&self, upper_blocks: u32) -> bool {
        self.conservative_used_blocks().saturating_add(upper_blocks) <= self.capacity_blocks
    }
}

struct BlasScratch {
    capacity: usize,
    max_refs: usize,
    counters: GpuBuffer,
    blas_infos: GpuBuffer,
    blas_slots: GpuBuffer,
    cluster_refs: GpuBuffer,
    tmp_addrs: GpuBuffer,
    tmp_sizes: GpuBuffer,
    move_srcs: GpuBuffer,
    move_dsts: GpuBuffer,
    implicit_tmp: GpuBuffer,
    implicit_bytes: u64,
    build_scratch: GpuBuffer,
    build_scratch_bytes: u64,
}

impl BlasScratch {
    fn new(d: &Arc<VulkanDevice>, capacity: usize, needed_refs: usize) -> Result<Self> {
        let ext = d.mega_device().context("NV CLAS unavailable")?;
        let cap = capacity.clamp(64, MAX_BLAS_BATCH);
        let max_refs = needed_refs.clamp(4_096, MAX_CLUSTER_REFS_PER_BATCH);
        let blas_limits = ClusterBuildLimits::bottom_level(
            ClusterOpMode::ImplicitDestinations,
            cap as u32,
            MAX_CLUSTERS_PER_SINGLE_BLAS,
            max_refs as u32,
            false,
        );
        let blas_sizes = blas_limits.build_sizes(d);
        let move_limits = ClusterBuildLimits::move_objects(
            ClusterType::ClustersBottomLevel,
            cap as u32,
            blas_sizes.acceleration_structure_size,
            true,
        );
        let move_sizes = move_limits.build_sizes(d);
        let implicit_bytes = blas_sizes.acceleration_structure_size.max(65_536);
        let build_scratch_bytes = blas_sizes
            .build_scratch_size
            .max(move_sizes.build_scratch_size)
            .max(ext.scratch_alignment);

        let gpu_buf = |name: &str, bytes: u64, usage: BufferUsage| {
            GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                name,
                bytes,
                usage,
                MemoryLocation::GpuOnly,
            )
        };
        let rw_as = BufferUsage::STORAGE_BUFFER
            | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
            | BufferUsage::INDIRECT_BUFFER;
        Ok(Self {
            capacity: cap,
            max_refs,
            counters: gpu_buf("DagBlasCounters", 16, rw_as | BufferUsage::TRANSFER_DST)?,
            blas_infos: gpu_buf(
                "DagBlasInfos",
                (cap * size_of::<Bottom>()) as u64,
                rw_as,
            )?,
            blas_slots: gpu_buf("DagBlasSlots", (cap * 4) as u64, BufferUsage::STORAGE_BUFFER)?,
            cluster_refs: gpu_buf("DagBlasClusterRefs", (max_refs * 8) as u64, rw_as)?,
            tmp_addrs: gpu_buf("DagBlasTmpAddrs", (cap * 8) as u64, rw_as)?,
            tmp_sizes: gpu_buf("DagBlasTmpSizes", (cap * 4) as u64, rw_as)?,
            move_srcs: gpu_buf(
                "DagBlasMoveSrcs",
                (cap * size_of::<MoveObjectsInfo>()) as u64,
                rw_as,
            )?,
            move_dsts: gpu_buf("DagBlasMoveDsts", (cap * 8) as u64, rw_as)?,
            implicit_tmp: gpu_buf(
                "DagBlasImplicitTmp",
                implicit_bytes + ext.blas_alignment,
                BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            )?,
            implicit_bytes,
            build_scratch: gpu_buf(
                "DagBlasScratch",
                build_scratch_bytes + ext.scratch_alignment,
                BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            )?,
            build_scratch_bytes,
        })
    }

    fn declare(&self, frame: &mut dyn ResourceAuditFrame, site: ResourceSiteDesc) -> Result<()> {
        for b in [
            &self.counters,
            &self.blas_infos,
            &self.blas_slots,
            &self.cluster_refs,
            &self.tmp_addrs,
            &self.tmp_sizes,
            &self.move_srcs,
            &self.move_dsts,
            &self.implicit_tmp,
            &self.build_scratch,
        ] {
            frame.audit_buffer(b.handle, site, true)?;
        }
        Ok(())
    }
}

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
    ) -> Result<()> {
        if let Some(b) = &self.asset_blas_table {
            frame.audit_buffer(b.handle, site, false)?;
        }
        for s in &self.slabs {
            frame.audit_buffer(s.storage.handle, site, false)?;
            frame.audit_buffer(s.cursor_gpu.handle, site, false)?;
            for rb in &s.cursor_readback {
                frame.audit_buffer(rb.handle, site, false)?;
            }
        }
        if let Some(sc) = &self.scratch {
            sc.declare(frame, site)?;
        }
        for up in self.jobs_upload.iter().flatten() {
            frame.audit_buffer(up.handle, site, false)?;
        }
        Ok(())
    }

    fn ensure_table(&mut self, d: &Arc<VulkanDevice>, rdg: &mut GpuSystemGraph) -> Result<()> {
        if self.asset_blas_table.is_some() {
            return Ok(());
        }
        let max_assets = GeometryStreamingSystem::MAX_REGISTERED_ASSETS;
        let total_slots = max_assets * (DAG_CLOD_TIERS as usize);
        let bytes = (total_slots * 8) as u64;
        let buf = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "DagAssetBlasTable",
            bytes,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let table_id = rdg.track_buffer(buf.handle);
        rdg.fill_buffer_range(
            "DagBlasInitTable",
            RdgQueue::AsyncCompute,
            table_id,
            0,
            bytes,
            0,
        );
        self.asset_blas_table = Some(buf);
        self.built_revisions.resize(max_assets, u32::MAX);
        self.slot_slab.resize(total_slots, None);
        Ok(())
    }

    fn ensure_active_slab(&mut self, d: &Arc<VulkanDevice>, upper_blocks: u32) -> Result<usize> {
        let align = d
            .mega_device()
            .context("NV CLAS unavailable")?
            .blas_alignment;
        if let Some(idx) = self.active_slab
            && self.slabs[idx].has_room(upper_blocks)
        {
            return Ok(idx);
        }
        if let Some((best_idx, _)) = self
            .slabs
            .iter()
            .enumerate()
            .filter(|(_, s)| s.has_room(upper_blocks))
            .min_by_key(|(_, s)| s.capacity_blocks.saturating_sub(s.conservative_used_blocks()))
        {
            self.active_slab = Some(best_idx);
            return Ok(best_idx);
        }
        let id = self.next_slab_id;
        self.next_slab_id += 1;
        let min_bytes = u64::from(upper_blocks) * align;
        self.slabs.push(BlasSlab::new(d, id, align, min_bytes)?);
        let idx = self.slabs.len() - 1;
        self.active_slab = Some(idx);
        Ok(idx)
    }

    fn retire_empty_slabs(&mut self, retire: u64, deferred: &DeferredDeletionQueue) {
        let active_id = self.active_slab.map(|i| self.slabs[i].id);
        let mut i = 0;
        while i < self.slabs.len() {
            if self.slabs[i].live_slots == 0 && Some(self.slabs[i].id) != active_id {
                let dead = self.slabs.swap_remove(i);
                deferred.push(retire, dead);
                if let Some(aid) = active_id {
                    self.active_slab = self.slabs.iter().position(|s| s.id == aid);
                }
            } else {
                i += 1;
            }
        }
    }

    /// Rebuild compacted Cluster-BLASes for all active `.ndag` assets whose pages changed this frame.
    /// Returns `true` if any Cluster-BLAS was rebuilt (forcing clean TLAS `BUILD` instead of refit).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_assets(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        geom: &GeometryStreamingSystem,
        clas_pool: &ClasPagePool,
        active_aids: &[u32],
        root_table_bda: u64,
        stream_table_bda: u64,
        pipes: BlasPipelines,
        frame_slot: usize,
        cur_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> Result<bool> {
        let Some(ext) = d.mega_device() else {
            return Ok(false);
        };
        self.ensure_table(d, rdg)?;
        let align = ext.blas_alignment;
        let retire_tl = cur_tl + MAX_FRAMES_IN_FLIGHT as u64;

        for slab in &mut self.slabs {
            slab.poll_completed_slot(frame_slot);
        }

        // `(job, runtime_asset_id, revision, est_clusters)`
        let mut jobs: Vec<(BlasSelectJob, u32, u32, u32)> = Vec::new();
        let mut total_refs_est: usize = 0;
        for &aid in active_aids {
            let idx = aid as usize;
            if idx >= self.built_revisions.len() {
                continue;
            }
            let Some(info) = geom.asset_ray_info(aid) else {
                continue;
            };
            // Wait until the asset's pinned RootPage DMA upload has actually been scheduled!
            if !info.root_uploaded {
                continue;
            }
            if self.built_revisions[idx] == info.revision {
                continue;
            }
            let est_clusters = info
                .resident_clusters
                .clamp(1, MAX_CLUSTERS_PER_SINGLE_BLAS);
            let base_slot = aid * DAG_CLOD_TIERS;
            if !info.multi_tier {
                // Single-page / single-LOD small asset: build 1 Cluster-BLAS and mirror into all 3 tiers!
                total_refs_est = total_refs_est.saturating_add(est_clusters as usize);
                jobs.push((
                    BlasSelectJob {
                        asset_desc_bda: info.asset_desc_bda,
                        asset_slot: base_slot,
                        error_threshold: 0.0,
                        min_voxel_error: info.min_voxel_error,
                        write_count: DAG_CLOD_TIERS,
                    },
                    aid,
                    info.revision,
                    est_clusters,
                ));
            } else {
                // Multi-LOD asset: build 3 GPU-selected distance tiers (Near / Mid / Far).
                let tier_errors = [
                    0.0_f32,
                    (info.bounds_radius * 0.012).max(0.02),
                    (info.bounds_radius * 0.045).max(0.08),
                ];
                for (tier, &err) in tier_errors.iter().enumerate() {
                    total_refs_est = total_refs_est.saturating_add(est_clusters as usize);
                    jobs.push((
                        BlasSelectJob {
                            asset_desc_bda: info.asset_desc_bda,
                            asset_slot: base_slot + tier as u32,
                            error_threshold: err,
                            min_voxel_error: info.min_voxel_error,
                            write_count: 1,
                        },
                        aid,
                        info.revision,
                        est_clusters,
                    ));
                }
            }
        }

        if jobs.is_empty() {
            self.retire_empty_slabs(retire_tl, deferred);
            return Ok(false);
        }

        let batch_cap = jobs.len().min(MAX_BLAS_BATCH);
        let batch_refs = total_refs_est.min(MAX_CLUSTER_REFS_PER_BATCH);
        if self
            .scratch
            .as_ref()
            .is_none_or(|s| s.capacity < batch_cap || s.max_refs < batch_refs)
        {
            let target_cap = self
                .scratch
                .as_ref()
                .map_or(0, |s| s.capacity)
                .max(batch_cap.next_power_of_two())
                .min(MAX_BLAS_BATCH);
            let target_refs = self
                .scratch
                .as_ref()
                .map_or(0, |s| s.max_refs)
                .max(batch_refs.next_power_of_two())
                .min(MAX_CLUSTER_REFS_PER_BATCH);
            if let Some(old) = self
                .scratch
                .replace(BlasScratch::new(d, target_cap, target_refs)?)
            {
                deferred.push(retire_tl, old);
            }
        }

        let raw_jobs: Vec<BlasSelectJob> = jobs.iter().map(|(j, _, _, _)| *j).collect();
        let req_bytes = (raw_jobs.len() * size_of::<BlasSelectJob>()) as u64;
        let up_slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        if self.jobs_upload[up_slot]
            .as_ref()
            .is_none_or(|b| b.size < req_bytes)
        {
            let alloc_bytes = req_bytes
                .max(64 * size_of::<BlasSelectJob>() as u64)
                .next_power_of_two();
            let buf = GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                "DagBlasSelectJobs",
                alloc_bytes,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?;
            if let Some(old) = self.jobs_upload[up_slot].replace(buf) {
                deferred.push(retire_tl, old);
            }
        }
        let jobs_buf = self.jobs_upload[up_slot].as_mut().unwrap();
        jobs_buf.write_mapped(0, bytemuck::cast_slice(&raw_jobs))?;
        let jobs_id = rdg.track_buffer(jobs_buf.handle);
        let jobs_base_bda = jobs_buf.device_address;

        let table_bda = self.table_bda();
        let table_id = rdg.track_buffer(self.table_handle().unwrap());
        let root_clas_bda = clas_pool.root_clas_bda();
        let stream_clas_bda = clas_pool.stream_clas_bda();
        let root_clas_id = clas_pool.root_clas_handle().map(|h| rdg.track_buffer(h));
        let stream_clas_id = clas_pool.stream_clas_handle().map(|h| rdg.track_buffer(h));

        let bank_ids: Vec<_> = geom
            .root_bank_handles()
            .into_iter()
            .chain(geom.stream_bank_handles_live())
            .map(|h| rdg.track_buffer(h))
            .collect();
        let clas_slab_ids: Vec<_> = clas_pool
            .slab_handles()
            .map(|h| rdg.track_buffer(h))
            .collect();

        let mut offset = 0usize;
        while offset < jobs.len() {
            let scratch_max_refs = self.scratch.as_ref().unwrap().max_refs as u32;
            let mut chunk_len = 0usize;
            let mut chunk_refs = 0u32;
            let mut chunk_max_per_asset = 1u32;
            while offset + chunk_len < jobs.len() && chunk_len < MAX_BLAS_BATCH {
                let est = jobs[offset + chunk_len].3;
                if chunk_len > 0 && chunk_refs.saturating_add(est) > scratch_max_refs {
                    break;
                }
                chunk_refs = chunk_refs.saturating_add(est).min(scratch_max_refs);
                chunk_max_per_asset = chunk_max_per_asset.max(est);
                chunk_len += 1;
            }
            let blas_limits = ClusterBuildLimits::bottom_level(
                ClusterOpMode::ImplicitDestinations,
                chunk_len as u32,
                chunk_max_per_asset.clamp(1, MAX_CLUSTERS_PER_SINGLE_BLAS),
                chunk_refs.max(1),
                false,
            );
            let blas_sizes = blas_limits.build_sizes(d);
            let upper_blocks = blas_sizes.acceleration_structure_size.div_ceil(align) as u32;
            let slab_idx = self.ensure_active_slab(d, upper_blocks)?;
            let slab_id = self.slabs[slab_idx].id;
            self.slabs[slab_idx].in_flight_upper_blocks[frame_slot % MAX_FRAMES_IN_FLIGHT] =
                self.slabs[slab_idx].in_flight_upper_blocks[frame_slot % MAX_FRAMES_IN_FLIGHT]
                    .saturating_add(upper_blocks);

            for &(job, aid, rev, _) in &jobs[offset..offset + chunk_len] {
                let wcnt = job.write_count.max(1) as usize;
                for w in 0..wcnt {
                    let s = job.asset_slot as usize + w;
                    if let Some(old_slab_id) = self.slot_slab[s].replace(slab_id)
                        && let Some(old_slab) = self.slabs.iter_mut().find(|x| x.id == old_slab_id)
                    {
                        old_slab.live_slots = old_slab.live_slots.saturating_sub(1);
                    }
                    self.slabs[slab_idx].live_slots += 1;
                }
                self.built_revisions[aid as usize] = rev;
            }

            let sc = self.scratch.as_ref().unwrap();
            let slab = &mut self.slabs[slab_idx];

            let counters_id = rdg.track_buffer(sc.counters.handle);
            let blas_infos_id = rdg.track_buffer(sc.blas_infos.handle);
            let blas_slots_id = rdg.track_buffer(sc.blas_slots.handle);
            let refs_id = rdg.track_buffer(sc.cluster_refs.handle);
            let tmp_addrs_id = rdg.track_buffer(sc.tmp_addrs.handle);
            let tmp_sizes_id = rdg.track_buffer(sc.tmp_sizes.handle);
            let move_srcs_id = rdg.track_buffer(sc.move_srcs.handle);
            let move_dsts_id = rdg.track_buffer(sc.move_dsts.handle);
            let implicit_id = rdg.track_buffer(sc.implicit_tmp.handle);
            let scratch_id = rdg.track_buffer(sc.build_scratch.handle);
            let slab_buf_id = rdg.track_buffer(slab.storage.handle);
            let cursor_id = rdg.track_buffer(slab.cursor_gpu.handle);
            let rb_id = rdg.track_buffer(slab.cursor_readback[frame_slot % MAX_FRAMES_IN_FLIGHT].handle);
            if slab.needs_init {
                rdg.fill_buffer_range(
                    "DagBlasInitSlabCursor",
                    RdgQueue::AsyncCompute,
                    cursor_id,
                    0,
                    16,
                    0,
                );
                slab.needs_init = false;
            }

            // Step A: Reset `[blas_build_count, cluster_ref_cursor]`.
            rdg.fill_buffer_range(
                "DagBlasResetCounters",
                RdgQueue::AsyncCompute,
                counters_id,
                0,
                8,
                0,
            );

            // Step B: Select watertight resident triangle CLAS cut per dirty asset.
            let mut sel_deps = Vec::with_capacity(bank_ids.len() + 8);
            for &bid in &bank_ids {
                sel_deps.push((bid, RdgBufferUsage::ComputeStorageRead));
            }
            if let Some(id) = root_clas_id {
                sel_deps.push((id, RdgBufferUsage::ComputeStorageRead));
            }
            if let Some(id) = stream_clas_id {
                sel_deps.push((id, RdgBufferUsage::ComputeStorageRead));
            }
            sel_deps.push((jobs_id, RdgBufferUsage::ComputeStorageRead));
            sel_deps.push((table_id, RdgBufferUsage::ComputeStorageWrite));
            sel_deps.push((blas_infos_id, RdgBufferUsage::ComputeStorageWrite));
            sel_deps.push((blas_slots_id, RdgBufferUsage::ComputeStorageWrite));
            sel_deps.push((refs_id, RdgBufferUsage::ComputeStorageWrite));
            sel_deps.push((counters_id, RdgBufferUsage::ComputeStorageReadWrite));

            let sel_pc = BlasSelectPush {
                jobs_bda: jobs_base_bda + (offset * size_of::<BlasSelectJob>()) as u64,
                root_table_bda,
                stream_table_bda,
                root_clas_bda,
                stream_clas_bda,
                asset_blas_table_bda: table_bda,
                blas_infos_bda: sc.blas_infos.device_address,
                blas_slots_bda: sc.blas_slots.device_address,
                cluster_refs_bda: sc.cluster_refs.device_address,
                counters_bda: sc.counters.device_address,
                job_count: chunk_len as u32,
                max_cluster_refs: sc.max_refs as u32,
            };
            rdg.add_system(
                "DagBlasSelectClusters",
                RdgQueue::AsyncCompute,
                vec![],
                sel_deps,
                GpuCommand::compute(pipes.select, &sel_pc, [chunk_len as u32, 1, 1]),
                false,
            );

            // Step C: Hardware `BUILD_CLUSTERS_BOTTOM_LEVEL (IMPLICIT_DESTINATIONS, count_address)`.
            let mut build_deps = Vec::with_capacity(clas_slab_ids.len() + 7);
            for &sid in &clas_slab_ids {
                build_deps.push((sid, RdgBufferUsage::AccelerationInput));
            }
            build_deps.push((blas_infos_id, RdgBufferUsage::AccelerationInput));
            build_deps.push((refs_id, RdgBufferUsage::AccelerationInput));
            build_deps.push((counters_id, RdgBufferUsage::AccelerationInput));
            build_deps.push((implicit_id, RdgBufferUsage::ComputeStorageWrite));
            build_deps.push((scratch_id, RdgBufferUsage::ComputeStorageWrite));
            build_deps.push((tmp_addrs_id, RdgBufferUsage::ComputeStorageWrite));
            build_deps.push((tmp_sizes_id, RdgBufferUsage::ComputeStorageWrite));

            let build_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
                limits: blas_limits,
                implicit: sc.implicit_tmp.device_address.next_multiple_of(align),
                implicit_bytes: sc.implicit_bytes,
                scratch: sc
                    .build_scratch
                    .device_address
                    .next_multiple_of(ext.scratch_alignment),
                scratch_bytes: sc.build_scratch_bytes,
                dst_addresses: sc.tmp_addrs.device_address,
                dst_addresses_stride: 8,
                dst_addresses_bytes: (chunk_len * 8) as u64,
                dst_sizes: sc.tmp_sizes.device_address,
                dst_sizes_stride: 4,
                dst_sizes_bytes: (chunk_len * 4) as u64,
                src_infos: sc.blas_infos.device_address,
                src_infos_stride: size_of::<Bottom>() as u64,
                src_infos_bytes: (chunk_len * size_of::<Bottom>()) as u64,
                count_address: sc.counters.device_address,
                resolution_flags: 0,
            });
            rdg.add_system(
                "DagBlasBuildImplicit",
                RdgQueue::AsyncCompute,
                vec![],
                build_deps,
                GpuCommand::acceleration(build_cmd),
                true,
            );

            // Step D: Compact plan & publish final `blas_bda` into `asset_blas_table[slot]`.
            let plan_pc = BlasPlanMovePush {
                counters_bda: sc.counters.device_address,
                tmp_addrs_bda: sc.tmp_addrs.device_address,
                tmp_sizes_bda: sc.tmp_sizes.device_address,
                blas_slots_bda: sc.blas_slots.device_address,
                move_srcs_bda: sc.move_srcs.device_address,
                move_dsts_bda: sc.move_dsts.device_address,
                asset_blas_table_bda: table_bda,
                slab_cursor_bda: slab.cursor_gpu.device_address,
                readback_cursor_bda: slab.cursor_readback[frame_slot % MAX_FRAMES_IN_FLIGHT]
                    .device_address,
                slab_base_bda: slab.base_bda,
                slab_capacity_blocks: slab.capacity_blocks,
                align_bytes: align as u32,
            };
            rdg.add_system(
                "DagBlasPlanMove",
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (counters_id, RdgBufferUsage::ComputeStorageRead),
                    (tmp_addrs_id, RdgBufferUsage::ComputeStorageRead),
                    (tmp_sizes_id, RdgBufferUsage::ComputeStorageRead),
                    (blas_slots_id, RdgBufferUsage::ComputeStorageRead),
                    (move_srcs_id, RdgBufferUsage::ComputeStorageWrite),
                    (move_dsts_id, RdgBufferUsage::ComputeStorageWrite),
                    (table_id, RdgBufferUsage::ComputeStorageWrite),
                    (cursor_id, RdgBufferUsage::ComputeStorageReadWrite),
                    (rb_id, RdgBufferUsage::ComputeStorageWrite),
                ],
                GpuCommand::compute(pipes.plan_move, &plan_pc, [1, 1, 1]),
                false,
            );

            // Step E: Hardware `MOVE_OBJECTS (ClustersBottomLevel, EXPLICIT_DESTINATIONS)`.
            let move_limits = ClusterBuildLimits::move_objects(
                ClusterType::ClustersBottomLevel,
                chunk_len as u32,
                blas_sizes.acceleration_structure_size,
                true,
            );
            let move_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
                limits: move_limits,
                implicit: 0,
                implicit_bytes: 0,
                scratch: sc
                    .build_scratch
                    .device_address
                    .next_multiple_of(ext.scratch_alignment),
                scratch_bytes: sc.build_scratch_bytes,
                dst_addresses: sc.move_dsts.device_address,
                dst_addresses_stride: 8,
                dst_addresses_bytes: (chunk_len * 8) as u64,
                dst_sizes: 0,
                dst_sizes_stride: 0,
                dst_sizes_bytes: 0,
                src_infos: sc.move_srcs.device_address,
                src_infos_stride: size_of::<MoveObjectsInfo>() as u64,
                src_infos_bytes: (chunk_len * size_of::<MoveObjectsInfo>()) as u64,
                count_address: sc.counters.device_address,
                resolution_flags: 0,
            });
            rdg.add_system(
                "DagBlasMoveCompact",
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (counters_id, RdgBufferUsage::AccelerationInput),
                    (move_srcs_id, RdgBufferUsage::AccelerationInput),
                    (move_dsts_id, RdgBufferUsage::AccelerationInput),
                    (implicit_id, RdgBufferUsage::AccelerationInput),
                    (scratch_id, RdgBufferUsage::ComputeStorageWrite),
                    (slab_buf_id, RdgBufferUsage::ComputeStorageWrite),
                ],
                GpuCommand::acceleration(move_cmd),
                true,
            );

            offset += chunk_len;
        }

        self.retire_empty_slabs(retire_tl, deferred);
        Ok(true)
    }
}
