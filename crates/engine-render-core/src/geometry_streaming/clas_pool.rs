//! Per-Page NV CLAS Compacted Pool (`clas_pool.rs`).
//!
//! Synchronizes 1:1 with `GeometryStreamingSystem`'s 64 KiB `RootPage` and 128 KiB
//! `StreamingPage` physical pools on GPUs supporting `VK_NV_cluster_acceleration_structure`:
//! - Maintains flat `GpuOnly` `u64` CLAS BDA lookup tables indexed by `phys_slot * 512 + local_c`.
//! - When `GeometryStreamingSystem` installs pages, runs a 4-stage `AsyncCompute` pipeline:
//!   `cs_clas_prepare -> BUILD_TRIANGLE_CLUSTER (IMPLICIT, count_address) -> cs_clas_plan_move -> MOVE_OBJECTS`.
//! - Stores compacted CLASes inside persistent `32 MiB` `ClasArena` slabs with zero-stall
//!   2-frame delayed GPU cursor readback and strict `N - 2` (`MAX_FRAMES_IN_FLIGHT`) deferred
//!   retirement on page eviction so in-flight BLAS/TLAS queries never fault.

use super::GeometryStreamingSystem;
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_assets::{MAX_CLUSTERS_PER_PAGE, pack_page_cluster};
use engine_rhi::{BufferHandle, BufferUsage, PipelineHandle, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
    mega::{
        AccelerationBuild, BuildResources, ClusterBuildLimits, ClusterOp, ClusterOpMode,
        ClusterType, MoveObjectsInfo, NvIndirectBuild, TriangleClusterInfo,
    },
};
use std::collections::HashMap;
use std::sync::Arc;

const CLAS_FIRST_SLAB_BYTES: u64 = 8 * 1024 * 1024;
const CLAS_SLAB_BYTES: u64 = 32 * 1024 * 1024;
const MAX_CLAS_BATCH: usize = 2_048;
/// Worst-case packed 3-byte u8 indices per cluster (`128 tris -> 32 quads * 12 B = 384 B`).
const MAX_IDX_BYTES_PER_CLUSTER: u64 = 384;
const MAX_MESHLET_VERTS_U32: u32 = engine_gpu_abi::dag_limits::MAX_MESHLET_VERTS as u32;
const MAX_MESHLET_TRIS_U32: u32 = engine_gpu_abi::dag_limits::MAX_MESHLET_TRIS as u32;

/// Lifecycle event emitted by `GeometryStreamingSystem` for `ClasPagePool`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PageClasEvent {
    Installed {
        is_root: bool,
        phys_slot: u32,
        cluster_base: u32,
        cluster_count: u32,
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
    pub plan_move: PipelineHandle,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ClasClusterJob {
    page_bda: u64,
    packed_cluster: u32,
    _pad0: u32,
}
const _: () = assert!(size_of::<ClasClusterJob>() == 16);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ClasClearPush {
    root_clas_bda: u64,
    stream_clas_bda: u64,
    slots_bda: u64,
    count: u32,
    _pad0: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ClasPreparePush {
    jobs_bda: u64,
    tri_infos_bda: u64,
    target_slots_bda: u64,
    scratch_idx_bda: u64,
    counters_bda: u64,
    job_count: u32,
    max_scratch_idx_bytes: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ClasPlanMovePush {
    counters_bda: u64,
    tmp_addrs_bda: u64,
    tmp_sizes_bda: u64,
    target_slots_bda: u64,
    move_srcs_bda: u64,
    move_dsts_bda: u64,
    root_clas_bda: u64,
    stream_clas_bda: u64,
    slab_cursor_bda: u64,
    readback_cursor_bda: u64,
    slab_base_bda: u64,
    slab_capacity_blocks: u32,
    align_bytes: u32,
}

struct ClasSlab {
    id: u32,
    storage: GpuBuffer,
    base_bda: u64,
    capacity_blocks: u32,
    cursor_gpu: GpuBuffer,
    cursor_readback: [GpuBuffer; MAX_FRAMES_IN_FLIGHT],
    /// Confirmed GPU block cursor from completed frames.
    confirmed_blocks: u32,
    /// Per-flight-slot conservative upper-bound block increments awaiting confirmation.
    in_flight_upper_blocks: [u32; MAX_FRAMES_IN_FLIGHT],
    live_refs: u32,
    needs_init: bool,
}

impl ClasSlab {
    fn new(d: &Arc<VulkanDevice>, id: u32, align: u64, min_bytes: u64) -> Result<Self> {
        let base_size = if id == 0 {
            CLAS_FIRST_SLAB_BYTES
        } else {
            CLAS_SLAB_BYTES
        };
        let slab_bytes = base_size.max(min_bytes.next_power_of_two());
        let storage = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("ClasArenaSlab_{id}"),
            slab_bytes + align,
            BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let base_bda = storage.device_address.next_multiple_of(align);
        let capacity_blocks = (slab_bytes / align) as u32;
        let cursor_gpu = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("ClasSlabCursor_{id}"),
            16,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let mut cursor_readback = Vec::with_capacity(MAX_FRAMES_IN_FLIGHT);
        for slot in 0..MAX_FRAMES_IN_FLIGHT {
            let mut rb = GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::Readback,
                &format!("ClasSlabCursorRb_{id}_{slot}"),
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
            live_refs: 0,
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

struct ScratchBuffers {
    capacity: usize,
    counters: GpuBuffer,
    tri_infos: GpuBuffer,
    target_slots: GpuBuffer,
    scratch_indices: GpuBuffer,
    tmp_addrs: GpuBuffer,
    tmp_sizes: GpuBuffer,
    move_srcs: GpuBuffer,
    move_dsts: GpuBuffer,
    implicit_tmp: GpuBuffer,
    implicit_bytes: u64,
    build_scratch: GpuBuffer,
    build_scratch_bytes: u64,
}

impl ScratchBuffers {
    fn new(d: &Arc<VulkanDevice>, capacity: usize) -> Result<Self> {
        let ext = d.mega_device().context("NV CLAS unavailable")?;
        let cap = capacity.clamp(256, MAX_CLAS_BATCH);
        let build_limits = ClusterBuildLimits::triangle_clusters(
            ClusterOp::BuildTriangleCluster,
            ClusterOpMode::ImplicitDestinations,
            cap as u32,
            [MAX_MESHLET_TRIS_U32, MAX_MESHLET_VERTS_U32],
            [
                cap as u32 * MAX_MESHLET_TRIS_U32,
                cap as u32 * MAX_MESHLET_VERTS_U32,
            ],
            false,
        );
        let build_sizes = build_limits.build_sizes(d);
        let move_limits = ClusterBuildLimits::move_objects(
            ClusterType::TriangleCluster,
            cap as u32,
            build_sizes.acceleration_structure_size,
            true,
        );
        let move_sizes = move_limits.build_sizes(d);
        let implicit_bytes = build_sizes.acceleration_structure_size.max(65_536);
        let build_scratch_bytes = build_sizes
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
            counters: gpu_buf("ClasCounters", 16, rw_as | BufferUsage::TRANSFER_DST)?,
            tri_infos: gpu_buf(
                "ClasTriInfos",
                (cap * size_of::<TriangleClusterInfo>()) as u64,
                rw_as,
            )?,
            target_slots: gpu_buf("ClasTargetSlots", (cap * 4) as u64, BufferUsage::STORAGE_BUFFER)?,
            scratch_indices: gpu_buf(
                "ClasScratchIdx",
                (cap as u64) * MAX_IDX_BYTES_PER_CLUSTER,
                rw_as,
            )?,
            tmp_addrs: gpu_buf("ClasTmpAddrs", (cap * 8) as u64, rw_as)?,
            tmp_sizes: gpu_buf("ClasTmpSizes", (cap * 4) as u64, rw_as)?,
            move_srcs: gpu_buf(
                "ClasMoveSrcs",
                (cap * size_of::<MoveObjectsInfo>()) as u64,
                rw_as,
            )?,
            move_dsts: gpu_buf("ClasMoveDsts", (cap * 8) as u64, rw_as)?,
            implicit_tmp: gpu_buf(
                "ClasImplicitTmp",
                implicit_bytes + ext.cluster_alignment,
                BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            )?,
            implicit_bytes,
            build_scratch: gpu_buf(
                "ClasBuildScratch",
                build_scratch_bytes + ext.scratch_alignment,
                BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            )?,
            build_scratch_bytes,
        })
    }

    fn declare(&self, frame: &mut dyn ResourceAuditFrame, site: ResourceSiteDesc) -> Result<()> {
        for b in [
            &self.counters,
            &self.tri_infos,
            &self.target_slots,
            &self.scratch_indices,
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

/// Summary returned by `ClasPagePool::sync_pages` for downstream `DagBlasPool`.
#[derive(Default)]
pub(crate) struct ClasSyncResult {
    pub built_clusters: u32,
    pub cleared_pages: u32,
}

#[derive(Default)]
pub(crate) struct ClasPagePool {
    root_clas_table: Option<GpuBuffer>,
    root_table_pages: u32,
    stream_clas_table: Option<GpuBuffer>,
    stream_table_pages: u32,
    slabs: Vec<ClasSlab>,
    active_slab: Option<usize>,
    next_slab_id: u32,
    /// Tracks which slab IDs hold compacted CLASes for each `(is_root, phys_slot)`.
    slot_slabs: HashMap<(bool, u32), Vec<u32>>,
    scratch: Option<ScratchBuffers>,
    total_clusters_built: u64,
}

impl ClasPagePool {
    #[inline]
    pub(crate) fn root_clas_bda(&self) -> u64 {
        self.root_clas_table.as_ref().map_or(0, |b| b.device_address)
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

    pub(crate) fn slab_handles(&self) -> impl Iterator<Item = BufferHandle> + '_ {
        self.slabs.iter().map(|s| s.storage.handle)
    }

    pub(crate) fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> Result<()> {
        if let Some(b) = &self.root_clas_table {
            frame.audit_buffer(b.handle, site, false)?;
        }
        if let Some(b) = &self.stream_clas_table {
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
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_table(
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        buf: &mut Option<GpuBuffer>,
        cur_pages: &mut u32,
        needed_pages: u32,
        name: &str,
        slot_resources: &mut BuildResources,
    ) -> Result<()> {
        if needed_pages == 0 || *cur_pages >= needed_pages {
            return Ok(());
        }
        let next_pages = needed_pages.max(512).next_power_of_two();
        let bytes = u64::from(next_pages) * u64::from(MAX_CLUSTERS_PER_PAGE) * 8;
        let next = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            name,
            bytes,
            BufferUsage::STORAGE_BUFFER
                | BufferUsage::TRANSFER_DST
                | BufferUsage::TRANSFER_SRC
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            MemoryLocation::GpuOnly,
        )?;
        let old_bytes = u64::from(*cur_pages) * u64::from(MAX_CLUSTERS_PER_PAGE) * 8;
        let next_id = rdg.track_buffer(next.handle);
        if let Some(old) = buf.replace(next) {
            if old_bytes > 0 {
                let old_id = rdg.track_buffer(old.handle);
                rdg.add_system(
                    "ClasGrowTableCopy",
                    RdgQueue::AsyncCompute,
                    vec![],
                    vec![
                        (old_id, RdgBufferUsage::TransferSrc),
                        (next_id, RdgBufferUsage::TransferDst),
                    ],
                    GpuCommand::CopyBuffer {
                        src: old_id,
                        src_offset: 0,
                        dst: next_id,
                        dst_offset: 0,
                        size: old_bytes,
                    },
                    true,
                );
            }
            slot_resources.keep_buffer(old);
        }
        if bytes > old_bytes {
            rdg.fill_buffer_range(
                "ClasGrowTableZero",
                RdgQueue::AsyncCompute,
                next_id,
                old_bytes,
                bytes - old_bytes,
                0,
            );
        }
        *cur_pages = next_pages;
        Ok(())
    }

    fn ensure_active_slab(&mut self, d: &Arc<VulkanDevice>, upper_blocks: u32) -> Result<usize> {
        let align = d.mega_device().context("NV CLAS unavailable")?.cluster_alignment;
        if let Some(idx) = self.active_slab
            && self.slabs[idx].has_room(upper_blocks)
        {
            return Ok(idx);
        }
        // Scan all existing slabs (best-fit) before allocating a new slab so confirmed readbacks
        // immediately reclaim conservative in-flight headroom!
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
        self.slabs.push(ClasSlab::new(d, id, align, min_bytes)?);
        let idx = self.slabs.len() - 1;
        self.active_slab = Some(idx);
        Ok(idx)
    }

    fn retire_empty_slabs(&mut self, retire: u64, deferred: &DeferredDeletionQueue) {
        let active_id = self.active_slab.map(|i| self.slabs[i].id);
        let mut i = 0;
        while i < self.slabs.len() {
            if self.slabs[i].live_refs == 0 && Some(self.slabs[i].id) != active_id {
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

    /// Drain pending `PageClasEvent`s from `geom`, clear evicted page CLAS entries, and build +
    /// compact Per-Page CLASes for every newly installed `.ndag` root/streaming slice.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_pages(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        geom: &mut GeometryStreamingSystem,
        pipes: ClasPipelines,
        slot_resources: &mut BuildResources,
        frame_slot: usize,
        cur_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> Result<ClasSyncResult> {
        let Some(ext) = d.mega_device() else {
            return Ok(ClasSyncResult::default());
        };
        let align = ext.cluster_alignment;
        let retire_tl = cur_tl + MAX_FRAMES_IN_FLIGHT as u64;

        // Poll completed 2-frame-old slab cursor readbacks (zero CPU stall!).
        for slab in &mut self.slabs {
            slab.poll_completed_slot(frame_slot);
        }

        // Grow lookup tables in lockstep with GeometryStreamingSystem's physical pools (zero CPU stall).
        Self::ensure_table(
            d,
            rdg,
            &mut self.root_clas_table,
            &mut self.root_table_pages,
            geom.root_pages_capacity(),
            "RootClasBdaTable",
            slot_resources,
        )?;
        Self::ensure_table(
            d,
            rdg,
            &mut self.stream_clas_table,
            &mut self.stream_table_pages,
            geom.stream_pages_capacity(),
            "StreamClasBdaTable",
            slot_resources,
        )?;

        let events = geom.drain_clas_events();
        if events.is_empty() {
            return Ok(ClasSyncResult::default());
        }

        let mut evictions: Vec<u32> = Vec::new();
        let mut installs: Vec<(bool, u32, u32, u32)> = Vec::new();
        for ev in events {
            match ev {
                PageClasEvent::Evicted { is_root, phys_slot } => {
                    evictions.push(
                        (if is_root { engine_assets::PHYS_PAGE_ROOT_BIT } else { 0 }) | phys_slot,
                    );
                    if let Some(touched_slabs) = self.slot_slabs.remove(&(is_root, phys_slot)) {
                        for slab_id in touched_slabs {
                            if let Some(slab) = self.slabs.iter_mut().find(|s| s.id == slab_id) {
                                slab.live_refs = slab.live_refs.saturating_sub(1);
                            }
                        }
                    }
                }
                PageClasEvent::Installed {
                    is_root,
                    phys_slot,
                    cluster_base,
                    cluster_count,
                } => {
                    if cluster_count > 0 && geom.is_page_resident(is_root, phys_slot) {
                        installs.push((is_root, phys_slot, cluster_base, cluster_count));
                    }
                }
            }
        }
        self.retire_empty_slabs(retire_tl, deferred);

        let mut res = ClasSyncResult::default();
        let root_clas_bda = self.root_clas_bda();
        let stream_clas_bda = self.stream_clas_bda();
        let root_table_id = self.root_clas_handle().map(|h| rdg.track_buffer(h));
        let stream_table_id = self.stream_clas_handle().map(|h| rdg.track_buffer(h));

        // 1. Zero out CLAS BDA slices for evicted physical pages.
        if !evictions.is_empty() {
            let mut buf = GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                "ClasEvictSlots",
                (evictions.len() * 4) as u64,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?;
            buf.write_mapped(0, bytemuck::cast_slice(&evictions))?;
            let slots_id = rdg.track_buffer(buf.handle);
            let slots_bda = buf.device_address;
            slot_resources.keep_buffer(buf);

            let mut deps = vec![(slots_id, RdgBufferUsage::ComputeStorageRead)];
            if let Some(id) = root_table_id {
                deps.push((id, RdgBufferUsage::ComputeStorageWrite));
            }
            if let Some(id) = stream_table_id {
                deps.push((id, RdgBufferUsage::ComputeStorageWrite));
            }
            let pc = ClasClearPush {
                root_clas_bda,
                stream_clas_bda,
                slots_bda,
                count: evictions.len() as u32,
                _pad0: 0,
            };
            rdg.add_system(
                "ClasClearEvictedPages",
                RdgQueue::AsyncCompute,
                vec![],
                deps,
                GpuCommand::compute(pipes.clear_pages, &pc, [evictions.len() as u32, 1, 1]),
                false,
            );
            res.cleared_pages = evictions.len() as u32;
        }

        // 2. Flatten installed slices into cluster jobs referencing live `.ndag` physical pages.
        let mut all_jobs: Vec<ClasClusterJob> = Vec::new();
        let mut job_owners: Vec<(bool, u32)> = Vec::new();
        for (is_root, phys_slot, cluster_base, cluster_count) in installs {
            let page_bda = if is_root {
                geom.root_page_bda(phys_slot)
            } else {
                geom.stream_page_bda(phys_slot)
            };
            let Some(page_bda) = page_bda else {
                continue;
            };
            let end = cluster_base
                .saturating_add(cluster_count)
                .min(MAX_CLUSTERS_PER_PAGE);
            for local_c in cluster_base..end {
                all_jobs.push(ClasClusterJob {
                    page_bda,
                    packed_cluster: pack_page_cluster(is_root, phys_slot, local_c),
                    _pad0: 0,
                });
            }
            job_owners.push((is_root, phys_slot));
        }

        if all_jobs.is_empty() {
            return Ok(res);
        }

        // Ensure scratch buffers can handle up to `min(all_jobs.len(), MAX_CLAS_BATCH)` clusters.
        let batch_cap = all_jobs.len().min(MAX_CLAS_BATCH);
        if self.scratch.as_ref().is_none_or(|s| s.capacity < batch_cap)
            && let Some(old) = self.scratch.replace(ScratchBuffers::new(
                d,
                batch_cap.next_power_of_two().min(MAX_CLAS_BATCH),
            )?)
        {
            deferred.push(retire_tl, old);
        }

        // Upload all jobs for this frame into one frame-slot-retired `CpuToGpu` buffer.
        let mut jobs_buf = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "ClasClusterJobs",
            (all_jobs.len() * size_of::<ClasClusterJob>()) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        jobs_buf.write_mapped(0, bytemuck::cast_slice(&all_jobs))?;
        let jobs_id = rdg.track_buffer(jobs_buf.handle);
        let jobs_base_bda = jobs_buf.device_address;
        slot_resources.keep_buffer(jobs_buf);

        // Collect all live `.ndag` bank handles so RDG inserts `Transfer -> AsyncCompute` waits!
        let bank_ids: Vec<_> = geom
            .root_bank_handles()
            .into_iter()
            .chain(geom.stream_bank_handles_live())
            .map(|h| rdg.track_buffer(h))
            .collect();

        // Process in chunks of `<= MAX_CLAS_BATCH` sequentially on `AsyncCompute`.
        let mut offset = 0usize;
        while offset < all_jobs.len() {
            let chunk_len = (all_jobs.len() - offset).min(MAX_CLAS_BATCH);
            let build_limits = ClusterBuildLimits::triangle_clusters(
                ClusterOp::BuildTriangleCluster,
                ClusterOpMode::ImplicitDestinations,
                chunk_len as u32,
                [MAX_MESHLET_TRIS_U32, MAX_MESHLET_VERTS_U32],
                [
                    chunk_len as u32 * MAX_MESHLET_TRIS_U32,
                    chunk_len as u32 * MAX_MESHLET_VERTS_U32,
                ],
                false,
            );
            let build_sizes = build_limits.build_sizes(d);
            let upper_blocks = build_sizes.acceleration_structure_size.div_ceil(align) as u32;
            let slab_idx = self.ensure_active_slab(d, upper_blocks)?;
            let slab_id = self.slabs[slab_idx].id;
            self.slabs[slab_idx].in_flight_upper_blocks[frame_slot % MAX_FRAMES_IN_FLIGHT] =
                self.slabs[slab_idx].in_flight_upper_blocks[frame_slot % MAX_FRAMES_IN_FLIGHT]
                    .saturating_add(upper_blocks);

            // Associate all installed pages in this frame with `slab_id` for safe `N-2` retirement.
            for &owner in &job_owners {
                let list = self.slot_slabs.entry(owner).or_default();
                if !list.contains(&slab_id) {
                    list.push(slab_id);
                    self.slabs[slab_idx].live_refs += 1;
                }
            }

            let sc = self.scratch.as_ref().unwrap();
            let slab = &mut self.slabs[slab_idx];

            let counters_id = rdg.track_buffer(sc.counters.handle);
            let tri_infos_id = rdg.track_buffer(sc.tri_infos.handle);
            let target_slots_id = rdg.track_buffer(sc.target_slots.handle);
            let scratch_idx_id = rdg.track_buffer(sc.scratch_indices.handle);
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
                    "ClasInitSlabCursor",
                    RdgQueue::AsyncCompute,
                    cursor_id,
                    0,
                    16,
                    0,
                );
                slab.needs_init = false;
            }

            // Step A: Reset 8-byte counters (`[build_count, scratch_idx_bytes]`).
            rdg.fill_buffer_range("ClasResetCounters", RdgQueue::AsyncCompute, counters_id, 0, 8, 0);

            // Step B: Prepare `TriangleClusterInfo` & pack tight u8 triangle indices from `.ndag` pages.
            let mut prep_deps = Vec::with_capacity(bank_ids.len() + 5);
            for &bid in &bank_ids {
                prep_deps.push((bid, RdgBufferUsage::ComputeStorageRead));
            }
            prep_deps.push((jobs_id, RdgBufferUsage::ComputeStorageRead));
            prep_deps.push((tri_infos_id, RdgBufferUsage::ComputeStorageWrite));
            prep_deps.push((target_slots_id, RdgBufferUsage::ComputeStorageWrite));
            prep_deps.push((scratch_idx_id, RdgBufferUsage::ComputeStorageWrite));
            prep_deps.push((counters_id, RdgBufferUsage::ComputeStorageReadWrite));

            let prep_pc = ClasPreparePush {
                jobs_bda: jobs_base_bda + (offset * size_of::<ClasClusterJob>()) as u64,
                tri_infos_bda: sc.tri_infos.device_address,
                target_slots_bda: sc.target_slots.device_address,
                scratch_idx_bda: sc.scratch_indices.device_address,
                counters_bda: sc.counters.device_address,
                job_count: chunk_len as u32,
                max_scratch_idx_bytes: (sc.capacity as u64 * MAX_IDX_BYTES_PER_CLUSTER) as u32,
            };
            rdg.add_system(
                "ClasPagePrepare",
                RdgQueue::AsyncCompute,
                vec![],
                prep_deps,
                GpuCommand::compute(pipes.prepare, &prep_pc, [chunk_len as u32, 1, 1]),
                false,
            );

            // Step C: Hardware `BUILD_TRIANGLE_CLUSTER (IMPLICIT_DESTINATIONS, count_address)`.
            let mut build_deps = Vec::with_capacity(bank_ids.len() + 7);
            for &bid in &bank_ids {
                build_deps.push((bid, RdgBufferUsage::AccelerationInput));
            }
            build_deps.push((tri_infos_id, RdgBufferUsage::AccelerationInput));
            build_deps.push((scratch_idx_id, RdgBufferUsage::AccelerationInput));
            build_deps.push((counters_id, RdgBufferUsage::AccelerationInput));
            build_deps.push((implicit_id, RdgBufferUsage::ComputeStorageWrite));
            build_deps.push((scratch_id, RdgBufferUsage::ComputeStorageWrite));
            build_deps.push((tmp_addrs_id, RdgBufferUsage::ComputeStorageWrite));
            build_deps.push((tmp_sizes_id, RdgBufferUsage::ComputeStorageWrite));

            let build_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
                limits: build_limits,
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
                src_infos: sc.tri_infos.device_address,
                src_infos_stride: size_of::<TriangleClusterInfo>() as u64,
                src_infos_bytes: (chunk_len * size_of::<TriangleClusterInfo>()) as u64,
                count_address: sc.counters.device_address,
                resolution_flags: 0,
            });
            rdg.add_system(
                "ClasPageBuildImplicit",
                RdgQueue::AsyncCompute,
                vec![],
                build_deps,
                GpuCommand::acceleration(build_cmd),
                true,
            );

            // Step D: Scan exact compacted sizes, bump active slab cursor, publish final `clas_bda`s!
            let mut plan_deps = vec![
                (counters_id, RdgBufferUsage::ComputeStorageRead),
                (tmp_addrs_id, RdgBufferUsage::ComputeStorageRead),
                (tmp_sizes_id, RdgBufferUsage::ComputeStorageRead),
                (target_slots_id, RdgBufferUsage::ComputeStorageRead),
                (move_srcs_id, RdgBufferUsage::ComputeStorageWrite),
                (move_dsts_id, RdgBufferUsage::ComputeStorageWrite),
                (cursor_id, RdgBufferUsage::ComputeStorageReadWrite),
                (rb_id, RdgBufferUsage::ComputeStorageWrite),
            ];
            if let Some(id) = root_table_id {
                plan_deps.push((id, RdgBufferUsage::ComputeStorageWrite));
            }
            if let Some(id) = stream_table_id {
                plan_deps.push((id, RdgBufferUsage::ComputeStorageWrite));
            }
            let plan_pc = ClasPlanMovePush {
                counters_bda: sc.counters.device_address,
                tmp_addrs_bda: sc.tmp_addrs.device_address,
                tmp_sizes_bda: sc.tmp_sizes.device_address,
                target_slots_bda: sc.target_slots.device_address,
                move_srcs_bda: sc.move_srcs.device_address,
                move_dsts_bda: sc.move_dsts.device_address,
                root_clas_bda,
                stream_clas_bda,
                slab_cursor_bda: slab.cursor_gpu.device_address,
                readback_cursor_bda: slab.cursor_readback[frame_slot % MAX_FRAMES_IN_FLIGHT]
                    .device_address,
                slab_base_bda: slab.base_bda,
                slab_capacity_blocks: slab.capacity_blocks,
                align_bytes: align as u32,
            };
            rdg.add_system(
                "ClasPagePlanMove",
                RdgQueue::AsyncCompute,
                vec![],
                plan_deps,
                GpuCommand::compute(pipes.plan_move, &plan_pc, [1, 1, 1]),
                false,
            );

            // Step E: Hardware `MOVE_OBJECTS (TriangleCluster, EXPLICIT_DESTINATIONS)` compaction!
            let move_limits = ClusterBuildLimits::move_objects(
                ClusterType::TriangleCluster,
                chunk_len as u32,
                build_sizes.acceleration_structure_size,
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
                "ClasPageMoveCompact",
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

        res.built_clusters = all_jobs.len() as u32;
        self.total_clusters_built += u64::from(res.built_clusters);
        Ok(res)
    }
}
