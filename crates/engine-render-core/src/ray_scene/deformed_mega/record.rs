//! RDG recording for unified GPU skinning, `INSTANTIATE_TRIANGLE_CLUSTER`, and `BUILD_CLUSTERS_BOTTOM_LEVEL`.

use super::buffers::DeformedSlotBuffers;
use super::{
    DEFORM_BLAS_TAG_BIT, DeformPipelines, DeformPublishPush, DeformSelectPush, DeformSkinPush,
    DeformedFramePlan, DeformedPoseJob, MAX_DEFORMED_CLUSTERS, MAX_DEFORMED_POSES,
    MAX_DEFORMED_VERTS, POSE_HEADER_BYTES,
};
use crate::geometry_streaming::{ClasPagePool, GeometryStreamingSystem};
use crate::ray_scene::RayPageTables;
use crate::{DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue};
use anyhow::Result;
use engine_gpu_abi::{DAG_MAX_TRIANGLES, DAG_MAX_VERTICES};
use engine_rhi::{BufferHandle, PipelineHandle, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, MAX_FRAMES_IN_FLIGHT, VulkanDevice,
    mega::{
        AccelerationBuild, Bottom, ClusterBuildLimits, ClusterOp, ClusterOpMode, Instantiate,
        NvIndirectBuild,
    },
};
use std::sync::Arc;

/// Frame inputs for [`DeformedMegaPool::record`].
pub(crate) struct DeformRecordInput<'a> {
    pub geom: &'a GeometryStreamingSystem,
    pub clas_pool: &'a ClasPagePool,
    pub plan: &'a DeformedFramePlan,
    pub frame_slot: usize,
    pub page_tables: RayPageTables,
    pub skins_buf: (BufferHandle, u64),
    pub pipes: DeformPipelines,
}

/// Output handles returned by `DeformedMegaPool::record` for `PersistentRayPool` and `MegaGeometryBuildTLAS`.
pub(crate) struct DeformedRecordOutput {
    pub(crate) blas_table_bda: u64,
    pub(crate) blas_table_handle: BufferHandle,
    pub(crate) blas_storage_handle: BufferHandle,
    pub(crate) read_handles: [BufferHandle; 3],
}

#[derive(Default)]
pub(crate) struct DeformedMegaPool {
    slots: [Option<DeformedSlotBuffers>; MAX_FRAMES_IN_FLIGHT],
}

struct DeformIds {
    desc_id: RdgBufferId,
    jobs_id: RdgBufferId,
    counters_id: RdgBufferId,
    headers_id: RdgBufferId,
    blas_tbl_id: RdgBufferId,
    tasks_id: RdgBufferId,
    meta_id: RdgBufferId,
    inst_infos_id: RdgBufferId,
    blas_infos_id: RdgBufferId,
    blas_slots_id: RdgBufferId,
    tmp_clas_id: RdgBufferId,
    tmp_blas_id: RdgBufferId,
    verts_id: RdgBufferId,
    clas_imp_id: RdgBufferId,
    blas_imp_id: RdgBufferId,
    scratch_id: RdgBufferId,
    skins_id: RdgBufferId,
}

struct DeformBuildDims {
    job_count: u32,
    max_per_blas: u32,
    est_clusters: u32,
    est_verts: u32,
    cluster_align: u64,
    blas_align: u64,
    scratch_align: u64,
}

impl DeformedMegaPool {
    #[inline]
    pub(crate) fn encode_indirect_blas(pose_slot: u32) -> u64 {
        DEFORM_BLAS_TAG_BIT | u64::from(pose_slot)
    }

    #[inline]
    pub(crate) fn pose_header_bda(base_bda: u64, pose_slot: u32) -> u64 {
        base_bda + u64::from(pose_slot) * POSE_HEADER_BYTES
    }

    /// Ensure the active flight slot buffers are large enough for `plan` and return the stable
    /// `pose_headers_base_bda` BEFORE emitting TLAS instances (`RayBinding.batch`).
    pub(crate) fn prepare_slot_headers(
        &mut self,
        d: &Arc<VulkanDevice>,
        frame_slot: usize,
        plan: &DeformedFramePlan,
        cur_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> Result<Option<u64>> {
        if plan.is_empty() || d.mega_device().is_none() {
            return Ok(None);
        }
        let s = frame_slot % MAX_FRAMES_IN_FLIGHT;
        let need_p = plan.jobs.len();
        let need_c = plan.est_clusters.max(1);
        let need_v = plan.est_verts.max(1);
        let must_grow = self.slots[s].as_ref().is_none_or(|b| {
            b.cap_poses < need_p || b.cap_clusters < need_c || b.cap_verts < need_v
        });
        if must_grow {
            let cur_p = self.slots[s].as_ref().map_or(0, |b| b.cap_poses);
            let cur_c = self.slots[s].as_ref().map_or(0, |b| b.cap_clusters);
            let cur_v = self.slots[s].as_ref().map_or(0, |b| b.cap_verts);
            let next_p = cur_p
                .max(need_p.next_power_of_two())
                .min(MAX_DEFORMED_POSES);
            let next_c = cur_c
                .max(need_c.next_power_of_two())
                .min(MAX_DEFORMED_CLUSTERS);
            let next_v = cur_v
                .max(need_v.next_power_of_two())
                .min(MAX_DEFORMED_VERTS);
            let retire = cur_tl + MAX_FRAMES_IN_FLIGHT as u64;
            if let Some(old) =
                self.slots[s].replace(DeformedSlotBuffers::new(d, next_p, next_c, next_v)?)
            {
                deferred.push(retire, old);
            }
        }
        Ok(Some(
            self.slots[s].as_ref().unwrap().pose_headers.device_address,
        ))
    }

    /// Record the unified GPU deformation + `INSTANTIATE_TRIANGLE_CLUSTER` + `BUILD_CLUSTERS_BOTTOM_LEVEL` pipeline.
    pub(crate) fn record(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        input: DeformRecordInput<'_>,
    ) -> Result<Option<DeformedRecordOutput>> {
        if input.plan.is_empty() {
            return Ok(None);
        }
        let Some(ext) = d.mega_device() else {
            return Ok(None);
        };
        let s = input.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let Some(bufs) = self.slots[s].as_mut() else {
            return Ok(None);
        };

        let raw_jobs: Vec<DeformedPoseJob> = input.plan.jobs.iter().map(|(j, _)| *j).collect();
        bufs.jobs_upload
            .write_mapped(0, bytemuck::cast_slice(&raw_jobs))?;

        let job_count = raw_jobs.len() as u32;
        let max_per_blas = input
            .plan
            .jobs
            .iter()
            .map(|(_, c)| *c)
            .max()
            .unwrap_or(1)
            .clamp(1, 4_096);
        let est_clusters = (input.plan.est_clusters as u32).clamp(1, bufs.cap_clusters as u32);
        let est_verts = (input.plan.est_verts as u32).clamp(est_clusters, bufs.cap_verts as u32);

        let ids = DeformIds {
            desc_id: rdg.track_buffer(bufs.slot_desc.handle),
            jobs_id: rdg.track_buffer(bufs.jobs_upload.handle),
            counters_id: rdg.track_buffer(bufs.counters.handle),
            headers_id: rdg.track_buffer(bufs.pose_headers.handle),
            blas_tbl_id: rdg.track_buffer(bufs.deform_blas_table.handle),
            tasks_id: rdg.track_buffer(bufs.tasks.handle),
            meta_id: rdg.track_buffer(bufs.cluster_meta.handle),
            inst_infos_id: rdg.track_buffer(bufs.inst_infos.handle),
            blas_infos_id: rdg.track_buffer(bufs.blas_infos.handle),
            blas_slots_id: rdg.track_buffer(bufs.blas_slots.handle),
            tmp_clas_id: rdg.track_buffer(bufs.tmp_clas_addrs.handle),
            tmp_blas_id: rdg.track_buffer(bufs.tmp_blas_addrs.handle),
            verts_id: rdg.track_buffer(bufs.deformed_verts.handle),
            clas_imp_id: rdg.track_buffer(bufs.clas_implicit.handle),
            blas_imp_id: rdg.track_buffer(bufs.blas_implicit.handle),
            scratch_id: rdg.track_buffer(bufs.scratch.handle),
            skins_id: rdg.track_buffer(input.skins_buf.0),
        };

        let bank_ids: Vec<_> = input
            .geom
            .root_bank_handles()
            .into_iter()
            .chain(input.geom.stream_bank_handles_live())
            .map(|h| rdg.track_buffer(h))
            .collect();
        let tpl_slab_ids: Vec<_> = input
            .clas_pool
            .tpl_slab_handles()
            .map(|h| rdg.track_buffer(h))
            .collect();

        record_select_and_skin(rdg, bufs, &ids, &input, &bank_ids, job_count);
        record_instantiate_and_build(
            rdg,
            bufs,
            &ids,
            &tpl_slab_ids,
            &DeformBuildDims {
                job_count,
                max_per_blas,
                est_clusters,
                est_verts,
                cluster_align: ext.cluster_alignment,
                blas_align: ext.blas_alignment,
                scratch_align: ext.scratch_alignment,
            },
        );
        record_publish(rdg, bufs, &ids, input.pipes.publish, job_count);

        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "DeformedMegaPool", "Graphics");
            frame.audit_buffer(input.skins_buf.0, site, false)?;
            bufs.declare(frame, site)?;
        }

        Ok(Some(DeformedRecordOutput {
            blas_table_bda: bufs.deform_blas_table.device_address,
            blas_table_handle: bufs.deform_blas_table.handle,
            blas_storage_handle: bufs.blas_implicit.handle,
            read_handles: [
                bufs.pose_headers.handle,
                bufs.cluster_meta.handle,
                bufs.deformed_verts.handle,
            ],
        }))
    }
}

fn record_select_and_skin(
    rdg: &mut GpuSystemGraph,
    bufs: &DeformedSlotBuffers,
    ids: &DeformIds,
    input: &DeformRecordInput<'_>,
    bank_ids: &[RdgBufferId],
    job_count: u32,
) {
    // 1. Reset 32-byte counters.
    rdg.fill_buffer_range(
        "DeformResetCounters",
        RdgQueue::AsyncCompute,
        ids.counters_id,
        0,
        32,
        0,
    );

    // 2. Select watertight resident triangle cuts & templates for all unique poses on GPU.
    let mut sel_deps = Vec::with_capacity(bank_ids.len() + 13);
    let (root_table_bda, stream_table_bda) = input.page_tables.read(&mut sel_deps);
    for &bid in bank_ids {
        sel_deps.push((bid, RdgBufferUsage::ComputeStorageRead));
    }
    if let Some(h) = input.clas_pool.root_tpl_handle() {
        sel_deps.push((rdg.track_buffer(h), RdgBufferUsage::ComputeStorageRead));
    }
    if let Some(h) = input.clas_pool.stream_tpl_handle() {
        sel_deps.push((rdg.track_buffer(h), RdgBufferUsage::ComputeStorageRead));
    }
    sel_deps.push((ids.desc_id, RdgBufferUsage::ComputeStorageRead));
    sel_deps.push((ids.jobs_id, RdgBufferUsage::ComputeStorageRead));
    sel_deps.push((ids.headers_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.blas_tbl_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.tasks_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.meta_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.inst_infos_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.blas_infos_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.blas_slots_id, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.counters_id, RdgBufferUsage::ComputeStorageReadWrite));

    let sel_pc = DeformSelectPush {
        slot_desc_bda: bufs.slot_desc.device_address,
        jobs_bda: bufs.jobs_upload.device_address,
        root_table_bda,
        stream_table_bda,
        root_tpl_bda: input.clas_pool.root_tpl_bda(),
        stream_tpl_bda: input.clas_pool.stream_tpl_bda(),
        job_count,
        _pad0: 0,
    };
    rdg.add_system(
        "DeformSelectClusters",
        RdgQueue::AsyncCompute,
        vec![],
        sel_deps,
        GpuCommand::compute(input.pipes.select, &sel_pc, [job_count, 1, 1]),
        false,
    );

    // 3. Indirect GPU vertex skinning directly from `.ndag` pages.
    let mut skin_deps = Vec::with_capacity(bank_ids.len() + 5);
    for &bid in bank_ids {
        skin_deps.push((bid, RdgBufferUsage::ComputeStorageRead));
    }
    skin_deps.push((ids.tasks_id, RdgBufferUsage::ComputeStorageRead));
    skin_deps.push((ids.jobs_id, RdgBufferUsage::ComputeStorageRead));
    skin_deps.push((ids.skins_id, RdgBufferUsage::ComputeStorageRead));
    skin_deps.push((ids.counters_id, RdgBufferUsage::IndirectAndComputeRead));
    skin_deps.push((ids.verts_id, RdgBufferUsage::ComputeStorageWrite));

    let skin_pc = DeformSkinPush {
        tasks_bda: bufs.tasks.device_address,
        jobs_bda: bufs.jobs_upload.device_address,
        skins_bda: input.skins_buf.1,
        deformed_verts_bda: bufs.deformed_verts.device_address,
        counters_bda: bufs.counters.device_address,
        max_inst_clusters: bufs.cap_clusters as u32,
        _pad0: 0,
    };
    rdg.add_system(
        "DeformSkinVertices",
        RdgQueue::AsyncCompute,
        vec![],
        skin_deps,
        DispatchSize::Indirect {
            args_buffer: ids.counters_id,
            args_offset: 16,
        }
        .command(input.pipes.skin, &skin_pc, false),
        false,
    );
}

fn record_instantiate_and_build(
    rdg: &mut GpuSystemGraph,
    bufs: &DeformedSlotBuffers,
    ids: &DeformIds,
    tpl_slab_ids: &[RdgBufferId],
    dims: &DeformBuildDims,
) {
    let aligned_scratch = bufs
        .scratch
        .device_address
        .next_multiple_of(dims.scratch_align);

    // 4. Batched `INSTANTIATE_TRIANGLE_CLUSTER (IMPLICIT_DESTINATIONS, count_address)`.
    let inst_limits = ClusterBuildLimits::triangle_clusters(
        ClusterOp::InstantiateTriangleCluster,
        ClusterOpMode::ImplicitDestinations,
        dims.est_clusters,
        [DAG_MAX_TRIANGLES, DAG_MAX_VERTICES],
        [
            dims.est_clusters.saturating_mul(DAG_MAX_TRIANGLES),
            dims.est_verts,
        ],
        true,
    );
    let mut inst_deps = Vec::with_capacity(tpl_slab_ids.len() + 6);
    for &sid in tpl_slab_ids {
        inst_deps.push((sid, RdgBufferUsage::AccelerationInput));
    }
    inst_deps.push((ids.inst_infos_id, RdgBufferUsage::AccelerationIndirectInput));
    inst_deps.push((ids.verts_id, RdgBufferUsage::AccelerationInput));
    inst_deps.push((ids.counters_id, RdgBufferUsage::AccelerationIndirectInput));
    inst_deps.push((ids.clas_imp_id, RdgBufferUsage::AccelerationOutput));
    inst_deps.push((ids.scratch_id, RdgBufferUsage::AccelerationScratch));
    inst_deps.push((ids.tmp_clas_id, RdgBufferUsage::AccelerationOutput));

    let inst_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: inst_limits,
        implicit: bufs
            .clas_implicit
            .device_address
            .next_multiple_of(dims.cluster_align),
        implicit_bytes: bufs.clas_implicit_bytes,
        scratch: aligned_scratch,
        scratch_bytes: bufs.scratch_bytes,
        dst_addresses: bufs.tmp_clas_addrs.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: u64::from(dims.est_clusters) * 8,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: bufs.inst_infos.device_address,
        src_infos_stride: size_of::<Instantiate>() as u64,
        src_infos_bytes: u64::from(dims.est_clusters) * (size_of::<Instantiate>() as u64),
        count_address: bufs.counters.device_address + 16,
        resolution_flags: 0,
    });
    rdg.add_system(
        "DeformInstantiateCLAS",
        RdgQueue::AsyncCompute,
        vec![],
        inst_deps,
        GpuCommand::acceleration(inst_cmd),
        true,
    );

    // 5. Batched `BUILD_CLUSTERS_BOTTOM_LEVEL (IMPLICIT_DESTINATIONS, count_address)`.
    let blas_limits = ClusterBuildLimits::bottom_level(
        ClusterOpMode::ImplicitDestinations,
        dims.job_count,
        dims.max_per_blas,
        dims.est_clusters,
        true,
    );
    let blas_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: blas_limits,
        implicit: bufs
            .blas_implicit
            .device_address
            .next_multiple_of(dims.blas_align),
        implicit_bytes: bufs.blas_implicit_bytes,
        scratch: aligned_scratch,
        scratch_bytes: bufs.scratch_bytes,
        dst_addresses: bufs.tmp_blas_addrs.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: u64::from(dims.job_count) * 8,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: bufs.blas_infos.device_address,
        src_infos_stride: size_of::<Bottom>() as u64,
        src_infos_bytes: u64::from(dims.job_count) * (size_of::<Bottom>() as u64),
        count_address: bufs.counters.device_address + 8,
        resolution_flags: 0,
    });
    rdg.add_system(
        "DeformBuildBLAS",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (ids.clas_imp_id, RdgBufferUsage::AccelerationInput),
            (ids.tmp_clas_id, RdgBufferUsage::AccelerationInput),
            (ids.blas_infos_id, RdgBufferUsage::AccelerationIndirectInput),
            (ids.counters_id, RdgBufferUsage::AccelerationIndirectInput),
            (ids.blas_imp_id, RdgBufferUsage::AccelerationOutput),
            (ids.scratch_id, RdgBufferUsage::AccelerationScratch),
            (ids.tmp_blas_id, RdgBufferUsage::AccelerationOutput),
        ],
        GpuCommand::acceleration(blas_cmd),
        true,
    );
}

fn record_publish(
    rdg: &mut GpuSystemGraph,
    bufs: &DeformedSlotBuffers,
    ids: &DeformIds,
    publish_pipe: PipelineHandle,
    job_count: u32,
) {
    // 6. Scatter built BLAS BDAs into `deform_blas_table[pose_slot]` for `cs_compact_tlas`.
    let pub_pc = DeformPublishPush {
        counters_bda: bufs.counters.device_address,
        tmp_blas_addrs_bda: bufs.tmp_blas_addrs.device_address,
        blas_slots_bda: bufs.blas_slots.device_address,
        deform_blas_table_bda: bufs.deform_blas_table.device_address,
        max_poses: bufs.cap_poses as u32,
        _pad0: 0,
    };
    rdg.add_system(
        "DeformPublishBlasTable",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (ids.counters_id, RdgBufferUsage::ComputeStorageRead),
            (ids.tmp_blas_id, RdgBufferUsage::ComputeStorageRead),
            (ids.blas_slots_id, RdgBufferUsage::ComputeStorageRead),
            (ids.blas_tbl_id, RdgBufferUsage::ComputeStorageWrite),
        ],
        GpuCommand::compute(publish_pipe, &pub_pc, [job_count.div_ceil(64), 1, 1]),
        false,
    );
}
