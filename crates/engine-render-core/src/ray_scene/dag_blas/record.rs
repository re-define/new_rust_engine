//! RDG recording and slab lifecycle management for `DagBlasPool::sync_assets`.

use super::slab::{BlasScratch, BlasSlab};
use super::{
    BlasPipelines, BlasPlanMovePush, BlasSelectJob, BlasSelectPush, DAG_CLOD_TIERS, DagBlasPool,
    MAX_BLAS_BATCH, MAX_CLUSTER_REFS_PER_BATCH, MAX_CLUSTERS_PER_SINGLE_BLAS,
};
use crate::geometry_streaming::{ClasPagePool, GeometryStreamingSystem};
use crate::ray_scene::RayPageTables;
use crate::{GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue};
use anyhow::{Context, Result};
use engine_rhi::BufferUsage;
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
    mega::{
        AccelerationBuild, Bottom, ClusterBuildLimits, ClusterOpMode, ClusterType, MoveObjectsInfo,
        NvIndirectBuild,
    },
};
use std::sync::Arc;

/// Frame inputs for [`DagBlasPool::sync_assets`].
pub(in crate::ray_scene) struct DagBlasSyncInput<'a> {
    pub geom: &'a GeometryStreamingSystem,
    pub clas_pool: &'a ClasPagePool,
    pub active_aids: &'a [u32],
    pub page_tables: RayPageTables,
    pub pipes: BlasPipelines,
    pub frame_slot: usize,
    pub cur_tl: u64,
    pub deferred: &'a DeferredDeletionQueue,
}

struct ChunkSharedCtx<'a> {
    jobs_id: RdgBufferId,
    jobs_base_bda: u64,
    table_bda: u64,
    table_id: RdgBufferId,
    root_clas_bda: u64,
    stream_clas_bda: u64,
    root_clas_id: Option<RdgBufferId>,
    stream_clas_id: Option<RdgBufferId>,
    bank_ids: &'a [RdgBufferId],
    clas_slab_ids: &'a [RdgBufferId],
    page_tables: RayPageTables,
    pipes: BlasPipelines,
    align: u64,
    scratch_align: u64,
    flight_slot: usize,
}

struct ChunkDispatchSpec {
    offset: usize,
    chunk_len: usize,
    blas_limits: ClusterBuildLimits,
    as_size: u64,
}

impl DagBlasPool {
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
            .min_by_key(|(_, s)| {
                s.capacity_blocks
                    .saturating_sub(s.conservative_used_blocks())
            })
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

    /// Decrement slab occupancy for all CLOD tiers of an unregistered `.ndag` asset and retire
    /// any slabs that become empty behind `retire`.
    pub(crate) fn unregister_asset(
        &mut self,
        aid: u32,
        retire: u64,
        deferred: &DeferredDeletionQueue,
    ) {
        let idx = aid as usize;
        // Meshes can stream out before a ray consumer first allocates the table.
        let Some(revision) = self.built_revisions.get_mut(idx) else {
            return;
        };
        *revision = u32::MAX;
        let base_slot = idx * DAG_CLOD_TIERS as usize;
        let end_slot = base_slot + DAG_CLOD_TIERS as usize;
        let mut freed = false;
        for slot in &mut self.slot_slab[base_slot..end_slot] {
            if let Some(slab_id) = slot.take()
                && let Some(slab) = self.slabs.iter_mut().find(|s| s.id == slab_id)
            {
                slab.live_slots = slab.live_slots.saturating_sub(1);
                freed = true;
            }
        }
        if freed {
            self.retire_empty_slabs(retire, deferred);
        }
    }

    fn collect_dirty_jobs(
        &self,
        geom: &GeometryStreamingSystem,
        active_aids: &[u32],
    ) -> (Vec<(BlasSelectJob, u32, u32, u32)>, usize) {
        let mut jobs = Vec::new();
        let mut total_refs_est: usize = 0;
        for &aid in active_aids {
            let idx = aid as usize;
            if idx >= self.built_revisions.len() {
                continue;
            }
            let Some(info) = geom.asset_ray_info(aid) else {
                continue;
            };
            if !info.root_uploaded || self.built_revisions[idx] == info.revision {
                continue;
            }
            let est_clusters = info
                .resident_clusters
                .clamp(1, MAX_CLUSTERS_PER_SINGLE_BLAS);
            let base_slot = aid * DAG_CLOD_TIERS;
            if !info.multi_tier {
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
        (jobs, total_refs_est)
    }

    fn ensure_scratch(
        &mut self,
        d: &Arc<VulkanDevice>,
        batch_cap: usize,
        batch_refs: usize,
        retire_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> Result<()> {
        if self
            .scratch
            .as_ref()
            .is_some_and(|s| s.capacity >= batch_cap && s.max_refs >= batch_refs)
        {
            return Ok(());
        }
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
        Ok(())
    }

    fn upload_jobs(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        raw_jobs: &[BlasSelectJob],
        up_slot: usize,
        retire_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> Result<(RdgBufferId, u64)> {
        let req_bytes = std::mem::size_of_val(raw_jobs) as u64;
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
        jobs_buf.write_mapped(0, bytemuck::cast_slice(raw_jobs))?;
        Ok((rdg.track_buffer(jobs_buf.handle), jobs_buf.device_address))
    }

    /// Rebuild compacted Cluster-BLASes for all active `.ndag` assets whose pages changed this frame.
    /// Returns `true` if any Cluster-BLAS was rebuilt (forcing clean TLAS `BUILD` instead of refit).
    pub(crate) fn sync_assets(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        input: DagBlasSyncInput<'_>,
    ) -> Result<bool> {
        let Some(ext) = d.mega_device() else {
            return Ok(false);
        };
        let DagBlasSyncInput {
            geom,
            clas_pool,
            active_aids,
            page_tables,
            pipes,
            frame_slot,
            cur_tl,
            deferred,
        } = input;
        self.ensure_table(d, rdg)?;
        let align = ext.blas_alignment;
        let retire_tl = cur_tl + MAX_FRAMES_IN_FLIGHT as u64;

        for slab in &mut self.slabs {
            slab.poll_completed_slot(frame_slot);
        }

        let (jobs, total_refs_est) = self.collect_dirty_jobs(geom, active_aids);
        if jobs.is_empty() {
            self.retire_empty_slabs(retire_tl, deferred);
            return Ok(false);
        }

        self.ensure_scratch(
            d,
            jobs.len().min(MAX_BLAS_BATCH),
            total_refs_est.min(MAX_CLUSTER_REFS_PER_BATCH),
            retire_tl,
            deferred,
        )?;

        let flight_slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        let raw_jobs: Vec<BlasSelectJob> = jobs.iter().map(|(j, _, _, _)| *j).collect();
        let (jobs_id, jobs_base_bda) =
            self.upload_jobs(d, rdg, &raw_jobs, flight_slot, retire_tl, deferred)?;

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

        let shared_ctx = ChunkSharedCtx {
            jobs_id,
            jobs_base_bda,
            table_bda: self.table_bda(),
            table_id: rdg.track_buffer(self.table_handle().unwrap()),
            root_clas_bda: clas_pool.root_clas_bda(),
            stream_clas_bda: clas_pool.stream_clas_bda(),
            root_clas_id: clas_pool.root_clas_handle().map(|h| rdg.track_buffer(h)),
            stream_clas_id: clas_pool.stream_clas_handle().map(|h| rdg.track_buffer(h)),
            bank_ids: &bank_ids,
            clas_slab_ids: &clas_slab_ids,
            page_tables,
            pipes,
            align,
            scratch_align: ext.scratch_alignment,
            flight_slot,
        };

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
            self.slabs[slab_idx].in_flight_upper_blocks[flight_slot] = self.slabs[slab_idx]
                .in_flight_upper_blocks[flight_slot]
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
            record_blas_chunk(
                rdg,
                &shared_ctx,
                sc,
                slab,
                ChunkDispatchSpec {
                    offset,
                    chunk_len,
                    blas_limits,
                    as_size: blas_sizes.acceleration_structure_size,
                },
            );
            offset += chunk_len;
        }

        self.retire_empty_slabs(retire_tl, deferred);
        Ok(true)
    }
}

fn record_blas_chunk(
    rdg: &mut GpuSystemGraph,
    ctx: &ChunkSharedCtx<'_>,
    sc: &BlasScratch,
    slab: &mut BlasSlab,
    spec: ChunkDispatchSpec,
) {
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
    let rb_id = rdg.track_buffer(slab.cursor_readback[ctx.flight_slot].handle);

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
    rdg.fill_buffer_range(
        "DagBlasResetCounters",
        RdgQueue::AsyncCompute,
        counters_id,
        0,
        8,
        0,
    );

    let mut sel_deps = Vec::with_capacity(ctx.bank_ids.len() + 9);
    let (root_table_bda, stream_table_bda) = ctx.page_tables.read(&mut sel_deps);
    for &bid in ctx.bank_ids {
        sel_deps.push((bid, RdgBufferUsage::ComputeStorageRead));
    }
    if let Some(id) = ctx.root_clas_id {
        sel_deps.push((id, RdgBufferUsage::ComputeStorageRead));
    }
    if let Some(id) = ctx.stream_clas_id {
        sel_deps.push((id, RdgBufferUsage::ComputeStorageRead));
    }
    sel_deps.push((ctx.jobs_id, RdgBufferUsage::ComputeStorageRead));
    sel_deps.push((ctx.table_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((blas_infos_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((blas_slots_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((refs_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((counters_id, RdgBufferUsage::ComputeStorageReadWrite));

    let sel_pc = BlasSelectPush {
        jobs_bda: ctx.jobs_base_bda + (spec.offset * size_of::<BlasSelectJob>()) as u64,
        root_table_bda,
        stream_table_bda,
        root_clas_bda: ctx.root_clas_bda,
        stream_clas_bda: ctx.stream_clas_bda,
        asset_blas_table_bda: ctx.table_bda,
        blas_infos_bda: sc.blas_infos.device_address,
        blas_slots_bda: sc.blas_slots.device_address,
        cluster_refs_bda: sc.cluster_refs.device_address,
        counters_bda: sc.counters.device_address,
        job_count: spec.chunk_len as u32,
        max_cluster_refs: sc.max_refs as u32,
    };
    rdg.add_system(
        "DagBlasSelectClusters",
        RdgQueue::AsyncCompute,
        vec![],
        sel_deps,
        GpuCommand::compute(ctx.pipes.select, &sel_pc, [spec.chunk_len as u32, 1, 1]),
        false,
    );

    let mut build_deps = Vec::with_capacity(ctx.clas_slab_ids.len() + 7);
    for &sid in ctx.clas_slab_ids {
        build_deps.push((sid, RdgBufferUsage::AccelerationInput));
    }
    build_deps.push((blas_infos_id, RdgBufferUsage::AccelerationIndirectInput));
    build_deps.push((refs_id, RdgBufferUsage::AccelerationInput));
    build_deps.push((counters_id, RdgBufferUsage::AccelerationIndirectInput));
    build_deps.push((implicit_id, RdgBufferUsage::AccelerationOutput));
    build_deps.push((scratch_id, RdgBufferUsage::AccelerationScratch));
    build_deps.push((tmp_addrs_id, RdgBufferUsage::AccelerationOutput));
    build_deps.push((tmp_sizes_id, RdgBufferUsage::AccelerationOutput));

    let aligned_scratch = sc
        .build_scratch
        .device_address
        .next_multiple_of(ctx.scratch_align);
    let build_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: spec.blas_limits,
        implicit: sc.implicit_tmp.device_address.next_multiple_of(ctx.align),
        implicit_bytes: sc.implicit_bytes,
        scratch: aligned_scratch,
        scratch_bytes: sc.build_scratch_bytes,
        dst_addresses: sc.tmp_addrs.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: (spec.chunk_len * 8) as u64,
        dst_sizes: sc.tmp_sizes.device_address,
        dst_sizes_stride: 4,
        dst_sizes_bytes: (spec.chunk_len * 4) as u64,
        src_infos: sc.blas_infos.device_address,
        src_infos_stride: size_of::<Bottom>() as u64,
        src_infos_bytes: (spec.chunk_len * size_of::<Bottom>()) as u64,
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

    let plan_pc = BlasPlanMovePush {
        counters_bda: sc.counters.device_address,
        tmp_addrs_bda: sc.tmp_addrs.device_address,
        tmp_sizes_bda: sc.tmp_sizes.device_address,
        blas_slots_bda: sc.blas_slots.device_address,
        move_srcs_bda: sc.move_srcs.device_address,
        move_dsts_bda: sc.move_dsts.device_address,
        asset_blas_table_bda: ctx.table_bda,
        slab_cursor_bda: slab.cursor_gpu.device_address,
        readback_cursor_bda: slab.cursor_readback[ctx.flight_slot].device_address,
        slab_base_bda: slab.base_bda,
        slab_capacity_blocks: slab.capacity_blocks,
        align_bytes: ctx.align as u32,
    };
    rdg.add_system(
        "DagBlasPlanMove",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (counters_id, RdgBufferUsage::ComputeStorageReadWrite),
            (tmp_addrs_id, RdgBufferUsage::ComputeStorageRead),
            (tmp_sizes_id, RdgBufferUsage::ComputeStorageRead),
            (blas_slots_id, RdgBufferUsage::ComputeStorageRead),
            (move_srcs_id, RdgBufferUsage::ComputeStorageWrite),
            (move_dsts_id, RdgBufferUsage::ComputeStorageWrite),
            (ctx.table_id, RdgBufferUsage::ComputeStorageWrite),
            (cursor_id, RdgBufferUsage::ComputeStorageReadWrite),
            (rb_id, RdgBufferUsage::ComputeStorageWrite),
        ],
        GpuCommand::compute(ctx.pipes.plan_move, &plan_pc, [1, 1, 1]),
        false,
    );

    let move_limits = ClusterBuildLimits::move_objects(
        ClusterType::ClustersBottomLevel,
        spec.chunk_len as u32,
        spec.as_size,
        true,
    );
    let move_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: move_limits,
        implicit: 0,
        implicit_bytes: 0,
        scratch: aligned_scratch,
        scratch_bytes: sc.build_scratch_bytes,
        dst_addresses: sc.move_dsts.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: (spec.chunk_len * 8) as u64,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: sc.move_srcs.device_address,
        src_infos_stride: size_of::<MoveObjectsInfo>() as u64,
        src_infos_bytes: (spec.chunk_len * size_of::<MoveObjectsInfo>()) as u64,
        count_address: sc.counters.device_address,
        resolution_flags: 0,
    });
    rdg.add_system(
        "DagBlasMoveCompact",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (counters_id, RdgBufferUsage::AccelerationIndirectInput),
            (move_srcs_id, RdgBufferUsage::AccelerationIndirectInput),
            (move_dsts_id, RdgBufferUsage::AccelerationInput),
            (implicit_id, RdgBufferUsage::AccelerationInput),
            (scratch_id, RdgBufferUsage::AccelerationScratch),
            (slab_buf_id, RdgBufferUsage::AccelerationOutput),
        ],
        GpuCommand::acceleration(move_cmd),
        true,
    );
}
