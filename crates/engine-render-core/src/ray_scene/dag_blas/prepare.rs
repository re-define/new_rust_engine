//! Dirty `.ndag` asset selection, Cluster-BLAS slab/scratch lifecycle, and chunk scheduling
//! for `DagBlasPool::sync_assets`.

use super::record::{ChunkDispatchSpec, ChunkSharedCtx, record_blas_chunk};
use super::slab::{BlasScratch, BlasSlab};
use super::{
    BlasPipelines, BlasSelectJob, DAG_CLOD_TIERS, DagBlasPool, MAX_BLAS_BATCH,
    MAX_CLUSTER_REFS_PER_BATCH, MAX_CLUSTERS_PER_SINGLE_BLAS,
};
use crate::geometry_streaming::{ClasPagePool, GeometryStreamingSystem};
use crate::ray_scene::RayPageTables;
use crate::{GpuSystemGraph, RdgBufferId, RdgQueue};
use anyhow::{Context, Result};
use engine_rhi::BufferUsage;
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
    mega::{ClusterBuildLimits, ClusterOpMode},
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

#[derive(Clone, Copy)]
struct BlasJobMeta {
    aid: u32,
    tier_start: u8,
    tier_count: u8,
    tier_revisions: [u32; 3],
    est_clusters: u32,
}

struct DirtyBlasJobs {
    raw: Vec<BlasSelectJob>,
    meta: Vec<BlasJobMeta>,
    total_refs_est: usize,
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
        self.cursor_rb.ensure(d, "DagBlasCursorRb")?;
        self.built_revisions.resize(total_slots, u32::MAX);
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
        let cursor_slot = self.cursor_rb.alloc_slot(d, "DagBlasCursorRb")?;
        let min_bytes = u64::from(upper_blocks) * align;
        self.slabs
            .push(BlasSlab::new(d, id, cursor_slot, align, min_bytes)?);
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
                self.cursor_rb.retire_slot(dead.cursor_slot, retire);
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
        let base_slot = idx * DAG_CLOD_TIERS as usize;
        let end_slot = base_slot + DAG_CLOD_TIERS as usize;
        // Meshes can stream out before a ray consumer first allocates the table.
        if end_slot > self.built_revisions.len() {
            return;
        }
        self.built_revisions[base_slot..end_slot].fill(u32::MAX);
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
    ) -> DirtyBlasJobs {
        let mut raw = Vec::new();
        let mut meta = Vec::new();
        let mut total_refs_est: usize = 0;
        for &aid in active_aids {
            let base_slot_idx = aid as usize * DAG_CLOD_TIERS as usize;
            if base_slot_idx + DAG_CLOD_TIERS as usize > self.built_revisions.len() {
                continue;
            }
            let Some(info) = geom.asset_ray_info(aid) else {
                continue;
            };
            if !info.root_uploaded {
                continue;
            }
            let base_slot = aid * DAG_CLOD_TIERS;
            if !info.multi_tier {
                if self.built_revisions[base_slot_idx] == info.tier_revisions[0] {
                    continue;
                }
                let est_clusters = info.tier_cut_clusters[0].clamp(1, MAX_CLUSTERS_PER_SINGLE_BLAS);
                total_refs_est = total_refs_est.saturating_add(est_clusters as usize);
                raw.push(BlasSelectJob {
                    asset_desc_bda: info.asset_desc_bda,
                    asset_slot: base_slot,
                    error_threshold: info.tier_eff_err[0],
                    min_voxel_error: f32::INFINITY,
                    write_count: DAG_CLOD_TIERS,
                });
                meta.push(BlasJobMeta {
                    aid,
                    tier_start: 0,
                    tier_count: DAG_CLOD_TIERS as u8,
                    tier_revisions: info.tier_revisions,
                    est_clusters,
                });
                continue;
            }

            let dirty = [
                self.built_revisions[base_slot_idx] != info.tier_revisions[0],
                self.built_revisions[base_slot_idx + 1] != info.tier_revisions[1],
                self.built_revisions[base_slot_idx + 2] != info.tier_revisions[2],
            ];
            let mut t = 0usize;
            while t < DAG_CLOD_TIERS as usize {
                if !dirty[t] {
                    t += 1;
                    continue;
                }
                // Coalesce adjacent dirty tiers whose cut is proven bit-identical (`split_count == 0`).
                let mut wcnt = 1usize;
                while t + wcnt < DAG_CLOD_TIERS as usize
                    && dirty[t + wcnt]
                    && (info.tier_split_mask & (1u8 << (t + wcnt - 1))) == 0
                {
                    wcnt += 1;
                }
                let est_clusters = info.tier_cut_clusters[t].clamp(1, MAX_CLUSTERS_PER_SINGLE_BLAS);
                total_refs_est = total_refs_est.saturating_add(est_clusters as usize);
                raw.push(BlasSelectJob {
                    asset_desc_bda: info.asset_desc_bda,
                    asset_slot: base_slot + t as u32,
                    error_threshold: info.tier_eff_err[t],
                    min_voxel_error: f32::INFINITY,
                    write_count: wcnt as u32,
                });
                meta.push(BlasJobMeta {
                    aid,
                    tier_start: t as u8,
                    tier_count: wcnt as u8,
                    tier_revisions: info.tier_revisions,
                    est_clusters,
                });
                t += wcnt;
            }
        }
        DirtyBlasJobs {
            raw,
            meta,
            total_refs_est,
        }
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

    fn commit_chunk_slots(
        &mut self,
        slab_idx: usize,
        flight_slot: usize,
        upper_blocks: u32,
        raw_chunk: &[BlasSelectJob],
        meta_chunk: &[BlasJobMeta],
    ) {
        let slab_id = self.slabs[slab_idx].id;
        self.slabs[slab_idx].in_flight_upper_blocks[flight_slot] =
            self.slabs[slab_idx].in_flight_upper_blocks[flight_slot].saturating_add(upper_blocks);
        for (&job, &meta) in raw_chunk.iter().zip(meta_chunk) {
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
            let base = meta.aid as usize * DAG_CLOD_TIERS as usize;
            for w in 0..usize::from(meta.tier_count) {
                let tier = usize::from(meta.tier_start) + w;
                self.built_revisions[base + tier] = meta.tier_revisions[tier];
            }
        }
    }

    /// Rebuild compacted Cluster-BLASes for all active `.ndag` assets whose pages changed this frame.
    /// Appends every rebuilt runtime asset ID (`aid`) into `rebuilt_aids` so PTLAS can incrementally
    /// dirty only those assets' static partitions instead of rebuilding the entire scene.
    pub(crate) fn sync_assets(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        input: DagBlasSyncInput<'_>,
        rebuilt_aids: &mut Vec<u32>,
    ) -> Result<()> {
        rebuilt_aids.clear();
        let Some(ext) = d.mega_device() else {
            return Ok(());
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

        self.cursor_rb.reclaim(cur_tl);
        for slab in &mut self.slabs {
            slab.poll_completed_slot(frame_slot, &self.cursor_rb);
        }

        let jobs = self.collect_dirty_jobs(geom, active_aids);
        if jobs.raw.is_empty() {
            self.retire_empty_slabs(retire_tl, deferred);
            return Ok(());
        }
        for m in &jobs.meta {
            if rebuilt_aids.last() != Some(&m.aid) {
                rebuilt_aids.push(m.aid);
            }
        }

        self.ensure_scratch(
            d,
            jobs.raw.len().min(MAX_BLAS_BATCH),
            jobs.total_refs_est.min(MAX_CLUSTER_REFS_PER_BATCH),
            retire_tl,
            deferred,
        )?;

        let flight_slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        let (jobs_id, jobs_base_bda) =
            self.upload_jobs(d, rdg, &jobs.raw, flight_slot, retire_tl, deferred)?;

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
            readback_id: rdg.track_buffer(self.cursor_rb.handle(flight_slot)),
            readback_base_bda: self.cursor_rb.base_bda(flight_slot),
        };

        let scratch_max_refs = self.scratch.as_ref().unwrap().max_refs as u32;
        let mut offset = 0usize;
        while offset < jobs.raw.len() {
            let (chunk_len, blas_limits) = next_blas_chunk(&jobs.meta[offset..], scratch_max_refs);
            let blas_sizes = blas_limits.build_sizes(d);
            let upper_blocks = blas_sizes.acceleration_structure_size.div_ceil(align) as u32;
            let slab_idx = self.ensure_active_slab(d, upper_blocks)?;
            self.commit_chunk_slots(
                slab_idx,
                flight_slot,
                upper_blocks,
                &jobs.raw[offset..offset + chunk_len],
                &jobs.meta[offset..offset + chunk_len],
            );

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
        Ok(())
    }
}

fn next_blas_chunk(
    remaining: &[BlasJobMeta],
    scratch_max_refs: u32,
) -> (usize, ClusterBuildLimits) {
    let mut chunk_len = 0usize;
    let mut chunk_refs = 0u32;
    let mut chunk_max_per_asset = 1u32;
    while chunk_len < remaining.len() && chunk_len < MAX_BLAS_BATCH {
        let est = remaining[chunk_len].est_clusters;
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
    (chunk_len, blas_limits)
}
