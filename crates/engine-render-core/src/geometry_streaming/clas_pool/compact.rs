//! 4-stage AsyncCompute CLAS / Template build & compaction pass recording.

use super::arena::{ClasSlab, CompactArena, ScratchBuffers, SlabCursorReadbackPool};
use super::{
    CLAS_FIRST_SLAB_BYTES, CLAS_SLAB_BYTES, ClasClusterJob, ClasKindSpec, ClasPlanMovePush,
    ClasPreparePush, MAX_IDX_BYTES_PER_CLUSTER, TPL_FIRST_SLAB_BYTES, TPL_SLAB_BYTES,
    triangle_cluster_limits,
};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue};
use anyhow::{Context, Result};
use engine_rhi::{BufferUsage, PipelineHandle};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
    mega::{
        AccelerationBuild, BuildResources, ClusterBuildLimits, MOVE_OBJECTS_INFO_BYTES,
        NvIndirectBuild,
    },
};
use std::sync::Arc;

struct KindParams {
    spec: ClasKindSpec,
    first_slab_bytes: u64,
    next_slab_bytes: u64,
    arena_tag: &'static str,
    jobs_buf: &'static str,
    init_cursor: &'static str,
    reset_counters: &'static str,
    prepare_pass: &'static str,
    build_pass: &'static str,
    plan_pass: &'static str,
    move_pass: &'static str,
}

impl KindParams {
    fn new(is_template: bool, cluster_align: u64, template_align: u64) -> Self {
        let spec = ClasKindSpec::new(is_template, cluster_align, template_align);
        if is_template {
            Self {
                spec,
                first_slab_bytes: TPL_FIRST_SLAB_BYTES,
                next_slab_bytes: TPL_SLAB_BYTES,
                arena_tag: "TplArena",
                jobs_buf: "TplClusterJobs",
                init_cursor: "TplInitSlabCursor",
                reset_counters: "TplResetCounters",
                prepare_pass: "TplPagePrepare",
                build_pass: "TplPageBuildImplicit",
                plan_pass: "TplPagePlanMove",
                move_pass: "TplPageMoveCompact",
            }
        } else {
            Self {
                spec,
                first_slab_bytes: CLAS_FIRST_SLAB_BYTES,
                next_slab_bytes: CLAS_SLAB_BYTES,
                arena_tag: "ClasArena",
                jobs_buf: "ClasClusterJobs",
                init_cursor: "ClasInitSlabCursor",
                reset_counters: "ClasResetCounters",
                prepare_pass: "ClasPagePrepare",
                build_pass: "ClasPageBuildImplicit",
                plan_pass: "ClasPagePlanMove",
                move_pass: "ClasPageMoveCompact",
            }
        }
    }
}

pub(super) struct CompactTarget<'a> {
    pub is_template: bool,
    pub jobs: &'a [ClasClusterJob],
    pub root_table_bda: u64,
    pub stream_table_bda: u64,
    pub root_table_id: Option<RdgBufferId>,
    pub stream_table_id: Option<RdgBufferId>,
    pub prepare_pipe: PipelineHandle,
    pub plan_move_pipe: PipelineHandle,
}

pub(super) struct CompactFrame<'a> {
    pub device: &'a Arc<VulkanDevice>,
    pub bank_ids: &'a [RdgBufferId],
    pub slot_resources: &'a mut BuildResources,
    pub cursor_rb: &'a mut SlabCursorReadbackPool,
    pub frame_slot: usize,
    pub retire_tl: u64,
    pub deferred: &'a DeferredDeletionQueue,
}

struct ChunkIds {
    jobs_id: RdgBufferId,
    jobs_base_bda: u64,
    counters_id: RdgBufferId,
    infos_id: RdgBufferId,
    target_slots_id: RdgBufferId,
    scratch_idx_id: RdgBufferId,
    tmp_addrs_id: RdgBufferId,
    tmp_sizes_id: RdgBufferId,
    move_srcs_id: RdgBufferId,
    move_dsts_id: RdgBufferId,
    implicit_id: RdgBufferId,
    scratch_id: RdgBufferId,
    slab_buf_id: RdgBufferId,
    cursor_id: RdgBufferId,
    rb_id: RdgBufferId,
}

impl ChunkIds {
    fn track(
        rdg: &mut GpuSystemGraph,
        jobs_id: RdgBufferId,
        jobs_base_bda: u64,
        sc: &ScratchBuffers,
        slab: &ClasSlab,
        cursor_rb: &SlabCursorReadbackPool,
        flight_slot: usize,
    ) -> Self {
        Self {
            jobs_id,
            jobs_base_bda,
            counters_id: rdg.track_buffer(sc.counters.handle),
            infos_id: rdg.track_buffer(sc.infos.handle),
            target_slots_id: rdg.track_buffer(sc.target_slots.handle),
            scratch_idx_id: rdg.track_buffer(sc.scratch_indices.handle),
            tmp_addrs_id: rdg.track_buffer(sc.tmp_addrs.handle),
            tmp_sizes_id: rdg.track_buffer(sc.tmp_sizes.handle),
            move_srcs_id: rdg.track_buffer(sc.move_srcs.handle),
            move_dsts_id: rdg.track_buffer(sc.move_dsts.handle),
            implicit_id: rdg.track_buffer(sc.implicit_tmp.handle),
            scratch_id: rdg.track_buffer(sc.build_scratch.handle),
            slab_buf_id: rdg.track_buffer(slab.storage.handle),
            cursor_id: rdg.track_buffer(slab.cursor_gpu.handle),
            rb_id: rdg.track_buffer(cursor_rb.handle(flight_slot)),
        }
    }
}

struct ChunkRequest {
    jobs_id: RdgBufferId,
    jobs_base_bda: u64,
    offset: usize,
    chunk_len: usize,
    flight_slot: usize,
    scratch_align: u64,
}

struct ChunkDispatch {
    offset: usize,
    chunk_len: usize,
    readback_cursor_bda: u64,
    build_limits: ClusterBuildLimits,
    as_size: u64,
    scratch_align: u64,
}

pub(super) fn build_and_compact_jobs(
    rdg: &mut GpuSystemGraph,
    arena: &mut CompactArena,
    target: CompactTarget<'_>,
    frame: &mut CompactFrame<'_>,
) -> Result<()> {
    if target.jobs.is_empty() {
        return Ok(());
    }
    let d = frame.device;
    let ext = d.mega_device().context("NV CLAS unavailable")?;
    let kind = KindParams::new(
        target.is_template,
        ext.cluster_alignment,
        ext.template_alignment,
    );

    let batch_cap = target.jobs.len().min(kind.spec.max_batch);
    if arena
        .scratch
        .as_ref()
        .is_none_or(|s| s.capacity < batch_cap)
        && let Some(old) = arena.scratch.replace(ScratchBuffers::new(
            d,
            batch_cap.next_power_of_two().min(kind.spec.max_batch),
            target.is_template,
        )?)
    {
        frame.deferred.push(frame.retire_tl, old);
    }

    let mut jobs_buf = GpuBuffer::new(
        Arc::clone(d),
        MemoryClass::RayTracing,
        kind.jobs_buf,
        std::mem::size_of_val(target.jobs) as u64,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::CpuToGpu,
    )?;
    jobs_buf.write_mapped(0, bytemuck::cast_slice(target.jobs))?;
    let jobs_id = rdg.track_buffer(jobs_buf.handle);
    let jobs_base_bda = jobs_buf.device_address;
    frame.slot_resources.keep_buffer(jobs_buf);

    let flight_slot = frame.frame_slot % MAX_FRAMES_IN_FLIGHT;
    let mut offset = 0usize;
    while offset < target.jobs.len() {
        let chunk_len = (target.jobs.len() - offset).min(kind.spec.max_batch);
        record_chunk(
            rdg,
            arena,
            &kind,
            &target,
            frame,
            ChunkRequest {
                jobs_id,
                jobs_base_bda,
                offset,
                chunk_len,
                flight_slot,
                scratch_align: ext.scratch_alignment,
            },
        )?;
        offset += chunk_len;
    }
    Ok(())
}

fn record_chunk(
    rdg: &mut GpuSystemGraph,
    arena: &mut CompactArena,
    kind: &KindParams,
    target: &CompactTarget<'_>,
    frame: &mut CompactFrame<'_>,
    req: ChunkRequest,
) -> Result<()> {
    let build_limits = triangle_cluster_limits(kind.spec.op, req.chunk_len as u32);
    let build_sizes = build_limits.build_sizes(frame.device);
    let upper_blocks = build_sizes
        .acceleration_structure_size
        .div_ceil(kind.spec.align) as u32;
    let slab_idx = arena.ensure_slab(
        frame.device,
        frame.cursor_rb,
        kind.spec.align,
        upper_blocks,
        [kind.first_slab_bytes, kind.next_slab_bytes],
        kind.arena_tag,
    )?;
    let slab_id = arena.slabs[slab_idx].id;
    arena.slabs[slab_idx].in_flight_upper_blocks[req.flight_slot] =
        arena.slabs[slab_idx].in_flight_upper_blocks[req.flight_slot].saturating_add(upper_blocks);

    register_slab_owners(
        arena,
        slab_idx,
        slab_id,
        &target.jobs[req.offset..req.offset + req.chunk_len],
    );

    let sc = arena.scratch.as_ref().unwrap();
    let slab = &mut arena.slabs[slab_idx];
    let ids = ChunkIds::track(
        rdg,
        req.jobs_id,
        req.jobs_base_bda,
        sc,
        slab,
        frame.cursor_rb,
        req.flight_slot,
    );
    if slab.needs_init {
        rdg.fill_buffer_range(
            kind.init_cursor,
            RdgQueue::AsyncCompute,
            ids.cursor_id,
            0,
            16,
            0,
        );
        slab.needs_init = false;
    }
    rdg.fill_buffer_range(
        kind.reset_counters,
        RdgQueue::AsyncCompute,
        ids.counters_id,
        0,
        8,
        0,
    );

    let dispatch = ChunkDispatch {
        offset: req.offset,
        chunk_len: req.chunk_len,
        readback_cursor_bda: frame.cursor_rb.slot_bda(req.flight_slot, slab.cursor_slot),
        build_limits,
        as_size: build_sizes.acceleration_structure_size,
        scratch_align: req.scratch_align,
    };
    record_prepare_and_build(rdg, kind, sc, &ids, target, frame.bank_ids, &dispatch);
    record_plan_and_move(rdg, kind, sc, slab, &ids, target, &dispatch);
    Ok(())
}

fn register_slab_owners(
    arena: &mut CompactArena,
    slab_idx: usize,
    slab_id: u32,
    chunk: &[ClasClusterJob],
) {
    let mut last_owner: Option<(bool, u32)> = None;
    for job in chunk {
        let is_root = (job.packed_cluster & engine_assets::PHYS_PAGE_ROOT_BIT) != 0;
        let phys_slot = (job.packed_cluster & !engine_assets::PHYS_PAGE_ROOT_BIT)
            >> engine_assets::CLUSTER_INDEX_BITS;
        let owner = (is_root, phys_slot);
        if last_owner == Some(owner) {
            continue;
        }
        last_owner = Some(owner);
        let list = arena.slot_slabs.entry(owner).or_default();
        if !list.contains(&slab_id) {
            list.push(slab_id);
            arena.slabs[slab_idx].live_refs += 1;
        }
    }
}

fn record_prepare_and_build(
    rdg: &mut GpuSystemGraph,
    kind: &KindParams,
    sc: &ScratchBuffers,
    ids: &ChunkIds,
    target: &CompactTarget<'_>,
    bank_ids: &[RdgBufferId],
    dispatch: &ChunkDispatch,
) {
    let mut prep_deps = Vec::with_capacity(bank_ids.len() + 5);
    for &bid in bank_ids {
        prep_deps.push((bid, RdgBufferUsage::ComputeStorageRead));
    }
    prep_deps.push((ids.jobs_id, RdgBufferUsage::ComputeStorageRead));
    prep_deps.push((ids.infos_id, RdgBufferUsage::ComputeStorageWrite));
    prep_deps.push((ids.target_slots_id, RdgBufferUsage::ComputeStorageWrite));
    prep_deps.push((ids.scratch_idx_id, RdgBufferUsage::ComputeStorageWrite));
    prep_deps.push((ids.counters_id, RdgBufferUsage::ComputeStorageReadWrite));

    let prep_pc = ClasPreparePush {
        jobs_bda: ids.jobs_base_bda + (dispatch.offset * size_of::<ClasClusterJob>()) as u64,
        tri_infos_bda: sc.infos.device_address,
        target_slots_bda: sc.target_slots.device_address,
        scratch_idx_bda: sc.scratch_indices.device_address,
        counters_bda: sc.counters.device_address,
        job_count: dispatch.chunk_len as u32,
        max_scratch_idx_bytes: (sc.capacity as u64 * MAX_IDX_BYTES_PER_CLUSTER) as u32,
    };
    rdg.add_system(
        kind.prepare_pass,
        RdgQueue::AsyncCompute,
        vec![],
        prep_deps,
        GpuCommand::compute(
            target.prepare_pipe,
            &prep_pc,
            [dispatch.chunk_len as u32, 1, 1],
        ),
        false,
    );

    let mut build_deps = Vec::with_capacity(bank_ids.len() + 7);
    for &bid in bank_ids {
        build_deps.push((bid, RdgBufferUsage::AccelerationInput));
    }
    build_deps.push((ids.infos_id, RdgBufferUsage::AccelerationIndirectInput));
    build_deps.push((ids.scratch_idx_id, RdgBufferUsage::AccelerationInput));
    build_deps.push((ids.counters_id, RdgBufferUsage::AccelerationIndirectInput));
    build_deps.push((ids.implicit_id, RdgBufferUsage::AccelerationOutput));
    build_deps.push((ids.scratch_id, RdgBufferUsage::AccelerationScratch));
    build_deps.push((ids.tmp_addrs_id, RdgBufferUsage::AccelerationOutput));
    build_deps.push((ids.tmp_sizes_id, RdgBufferUsage::AccelerationOutput));

    let build_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: dispatch.build_limits,
        implicit: sc
            .implicit_tmp
            .device_address
            .next_multiple_of(kind.spec.align),
        implicit_bytes: sc.implicit_bytes,
        scratch: sc
            .build_scratch
            .device_address
            .next_multiple_of(dispatch.scratch_align),
        scratch_bytes: sc.build_scratch_bytes,
        dst_addresses: sc.tmp_addrs.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: (dispatch.chunk_len * 8) as u64,
        dst_sizes: sc.tmp_sizes.device_address,
        dst_sizes_stride: 4,
        dst_sizes_bytes: (dispatch.chunk_len * 4) as u64,
        src_infos: sc.infos.device_address,
        src_infos_stride: kind.spec.info_stride as u64,
        src_infos_bytes: (dispatch.chunk_len * kind.spec.info_stride) as u64,
        count_address: sc.counters.device_address,
        resolution_flags: 0,
    });
    rdg.add_system(
        kind.build_pass,
        RdgQueue::AsyncCompute,
        vec![],
        build_deps,
        GpuCommand::acceleration(build_cmd),
        true,
    );
}

fn record_plan_and_move(
    rdg: &mut GpuSystemGraph,
    kind: &KindParams,
    sc: &ScratchBuffers,
    slab: &ClasSlab,
    ids: &ChunkIds,
    target: &CompactTarget<'_>,
    dispatch: &ChunkDispatch,
) {
    let mut plan_deps = vec![
        (ids.counters_id, RdgBufferUsage::ComputeStorageReadWrite),
        (ids.tmp_addrs_id, RdgBufferUsage::ComputeStorageRead),
        (ids.tmp_sizes_id, RdgBufferUsage::ComputeStorageRead),
        (ids.target_slots_id, RdgBufferUsage::ComputeStorageRead),
        (ids.move_srcs_id, RdgBufferUsage::ComputeStorageWrite),
        (ids.move_dsts_id, RdgBufferUsage::ComputeStorageWrite),
        (ids.cursor_id, RdgBufferUsage::ComputeStorageReadWrite),
        (ids.rb_id, RdgBufferUsage::ComputeStorageWrite),
    ];
    if let Some(id) = target.root_table_id {
        plan_deps.push((id, RdgBufferUsage::ComputeStorageWrite));
    }
    if let Some(id) = target.stream_table_id {
        plan_deps.push((id, RdgBufferUsage::ComputeStorageWrite));
    }
    let plan_pc = ClasPlanMovePush {
        counters_bda: sc.counters.device_address,
        tmp_addrs_bda: sc.tmp_addrs.device_address,
        tmp_sizes_bda: sc.tmp_sizes.device_address,
        target_slots_bda: sc.target_slots.device_address,
        move_srcs_bda: sc.move_srcs.device_address,
        move_dsts_bda: sc.move_dsts.device_address,
        root_clas_bda: target.root_table_bda,
        stream_clas_bda: target.stream_table_bda,
        slab_cursor_bda: slab.cursor_gpu.device_address,
        readback_cursor_bda: dispatch.readback_cursor_bda,
        slab_base_bda: slab.base_bda,
        slab_capacity_blocks: slab.capacity_blocks,
        align_bytes: kind.spec.align as u32,
    };
    rdg.add_system(
        kind.plan_pass,
        RdgQueue::AsyncCompute,
        vec![],
        plan_deps,
        GpuCommand::compute(target.plan_move_pipe, &plan_pc, [1, 1, 1]),
        false,
    );

    let move_limits = ClusterBuildLimits::move_objects(
        kind.spec.ctype,
        dispatch.chunk_len as u32,
        dispatch.as_size,
        true,
    );
    let move_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: move_limits,
        implicit: 0,
        implicit_bytes: 0,
        scratch: sc
            .build_scratch
            .device_address
            .next_multiple_of(dispatch.scratch_align),
        scratch_bytes: sc.build_scratch_bytes,
        dst_addresses: sc.move_dsts.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: (dispatch.chunk_len * 8) as u64,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: sc.move_srcs.device_address,
        src_infos_stride: MOVE_OBJECTS_INFO_BYTES as u64,
        src_infos_bytes: (dispatch.chunk_len * MOVE_OBJECTS_INFO_BYTES) as u64,
        count_address: sc.counters.device_address,
        resolution_flags: 0,
    });
    rdg.add_system(
        kind.move_pass,
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (ids.counters_id, RdgBufferUsage::AccelerationIndirectInput),
            (ids.move_srcs_id, RdgBufferUsage::AccelerationIndirectInput),
            (ids.move_dsts_id, RdgBufferUsage::AccelerationInput),
            (ids.implicit_id, RdgBufferUsage::AccelerationInput),
            (ids.scratch_id, RdgBufferUsage::AccelerationScratch),
            (ids.slab_buf_id, RdgBufferUsage::AccelerationOutput),
        ],
        GpuCommand::acceleration(move_cmd),
        true,
    );
}
