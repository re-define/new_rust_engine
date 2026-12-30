//! RDG pass recording for `.ndag` Cluster-BLAS selection, implicit build, and slab compaction.

use super::slab::{BlasScratch, BlasSlab};
use super::{BlasPipelines, BlasPlanMovePush, BlasSelectJob, BlasSelectPush};
use crate::geometry_streaming::clas_pool::SlabCursorReadbackPool;
use crate::ray_scene::RayPageTables;
use crate::{GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue};
use engine_rhi_vulkan::mega::{
    AccelerationBuild, CLUSTERS_BOTTOM_LEVEL_INFO_BYTES, ClusterBuildLimits, ClusterType,
    MOVE_OBJECTS_INFO_BYTES, NvIndirectBuild,
};

pub(super) struct ChunkSharedCtx<'a> {
    pub(super) jobs_id: RdgBufferId,
    pub(super) jobs_base_bda: u64,
    pub(super) table_bda: u64,
    pub(super) table_id: RdgBufferId,
    pub(super) root_clas_bda: u64,
    pub(super) stream_clas_bda: u64,
    pub(super) root_clas_id: Option<RdgBufferId>,
    pub(super) stream_clas_id: Option<RdgBufferId>,
    pub(super) bank_ids: &'a [RdgBufferId],
    pub(super) clas_slab_ids: &'a [RdgBufferId],
    pub(super) page_tables: RayPageTables,
    pub(super) pipes: BlasPipelines,
    pub(super) align: u64,
    pub(super) scratch_align: u64,
    pub(super) readback_id: RdgBufferId,
    pub(super) readback_base_bda: u64,
}

pub(super) struct ChunkDispatchSpec {
    pub(super) offset: usize,
    pub(super) chunk_len: usize,
    pub(super) blas_limits: ClusterBuildLimits,
    pub(super) as_size: u64,
}

struct ChunkIds {
    counters: RdgBufferId,
    blas_infos: RdgBufferId,
    blas_slots: RdgBufferId,
    refs: RdgBufferId,
    tmp_addrs: RdgBufferId,
    tmp_sizes: RdgBufferId,
    move_srcs: RdgBufferId,
    move_dsts: RdgBufferId,
    implicit: RdgBufferId,
    scratch: RdgBufferId,
    slab_buf: RdgBufferId,
    cursor: RdgBufferId,
    readback: RdgBufferId,
}

impl ChunkIds {
    fn track(
        rdg: &mut GpuSystemGraph,
        sc: &BlasScratch,
        slab: &BlasSlab,
        readback: RdgBufferId,
    ) -> Self {
        Self {
            counters: rdg.track_buffer(sc.counters.handle),
            blas_infos: rdg.track_buffer(sc.blas_infos.handle),
            blas_slots: rdg.track_buffer(sc.blas_slots.handle),
            refs: rdg.track_buffer(sc.cluster_refs.handle),
            tmp_addrs: rdg.track_buffer(sc.tmp_addrs.handle),
            tmp_sizes: rdg.track_buffer(sc.tmp_sizes.handle),
            move_srcs: rdg.track_buffer(sc.move_srcs.handle),
            move_dsts: rdg.track_buffer(sc.move_dsts.handle),
            implicit: rdg.track_buffer(sc.implicit_tmp.handle),
            scratch: rdg.track_buffer(sc.build_scratch.handle),
            slab_buf: rdg.track_buffer(slab.storage.handle),
            cursor: rdg.track_buffer(slab.cursor_gpu.handle),
            readback,
        }
    }
}

pub(super) fn record_blas_chunk(
    rdg: &mut GpuSystemGraph,
    ctx: &ChunkSharedCtx<'_>,
    sc: &BlasScratch,
    slab: &mut BlasSlab,
    spec: ChunkDispatchSpec,
) {
    let ids = ChunkIds::track(rdg, sc, slab, ctx.readback_id);
    record_select_clusters(rdg, ctx, sc, &ids, slab, &spec);
    record_build_implicit(rdg, ctx, sc, &ids, &spec);
    record_plan_and_move(rdg, ctx, sc, &ids, slab, &spec);
}

fn record_select_clusters(
    rdg: &mut GpuSystemGraph,
    ctx: &ChunkSharedCtx<'_>,
    sc: &BlasScratch,
    ids: &ChunkIds,
    slab: &mut BlasSlab,
    spec: &ChunkDispatchSpec,
) {
    if slab.needs_init {
        rdg.fill_buffer_range(
            "DagBlasInitSlabCursor",
            RdgQueue::AsyncCompute,
            ids.cursor,
            0,
            16,
            0,
        );
        slab.needs_init = false;
    }
    rdg.fill_buffer_range(
        "DagBlasResetCounters",
        RdgQueue::AsyncCompute,
        ids.counters,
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
    sel_deps.push((ids.blas_infos, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.blas_slots, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.refs, RdgBufferUsage::ComputeStorageWrite));
    sel_deps.push((ids.counters, RdgBufferUsage::ComputeStorageReadWrite));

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
}

fn record_build_implicit(
    rdg: &mut GpuSystemGraph,
    ctx: &ChunkSharedCtx<'_>,
    sc: &BlasScratch,
    ids: &ChunkIds,
    spec: &ChunkDispatchSpec,
) {
    let mut build_deps = Vec::with_capacity(ctx.clas_slab_ids.len() + 7);
    for &sid in ctx.clas_slab_ids {
        build_deps.push((sid, RdgBufferUsage::AccelerationInput));
    }
    build_deps.push((ids.blas_infos, RdgBufferUsage::AccelerationIndirectInput));
    build_deps.push((ids.refs, RdgBufferUsage::AccelerationInput));
    build_deps.push((ids.counters, RdgBufferUsage::AccelerationIndirectInput));
    build_deps.push((ids.implicit, RdgBufferUsage::AccelerationOutput));
    build_deps.push((ids.scratch, RdgBufferUsage::AccelerationScratch));
    build_deps.push((ids.tmp_addrs, RdgBufferUsage::AccelerationOutput));
    build_deps.push((ids.tmp_sizes, RdgBufferUsage::AccelerationOutput));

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
        src_infos_stride: CLUSTERS_BOTTOM_LEVEL_INFO_BYTES as u64,
        src_infos_bytes: (spec.chunk_len * CLUSTERS_BOTTOM_LEVEL_INFO_BYTES) as u64,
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
}

fn record_plan_and_move(
    rdg: &mut GpuSystemGraph,
    ctx: &ChunkSharedCtx<'_>,
    sc: &BlasScratch,
    ids: &ChunkIds,
    slab: &BlasSlab,
    spec: &ChunkDispatchSpec,
) {
    let plan_pc = BlasPlanMovePush {
        counters_bda: sc.counters.device_address,
        tmp_addrs_bda: sc.tmp_addrs.device_address,
        tmp_sizes_bda: sc.tmp_sizes.device_address,
        blas_slots_bda: sc.blas_slots.device_address,
        move_srcs_bda: sc.move_srcs.device_address,
        move_dsts_bda: sc.move_dsts.device_address,
        asset_blas_table_bda: ctx.table_bda,
        slab_cursor_bda: slab.cursor_gpu.device_address,
        readback_cursor_bda: ctx.readback_base_bda
            + u64::from(slab.cursor_slot) * SlabCursorReadbackPool::STRIDE_BYTES,
        slab_base_bda: slab.base_bda,
        slab_capacity_blocks: slab.capacity_blocks,
        align_bytes: ctx.align as u32,
    };
    rdg.add_system(
        "DagBlasPlanMove",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (ids.counters, RdgBufferUsage::ComputeStorageReadWrite),
            (ids.tmp_addrs, RdgBufferUsage::ComputeStorageRead),
            (ids.tmp_sizes, RdgBufferUsage::ComputeStorageRead),
            (ids.blas_slots, RdgBufferUsage::ComputeStorageRead),
            (ids.move_srcs, RdgBufferUsage::ComputeStorageWrite),
            (ids.move_dsts, RdgBufferUsage::ComputeStorageWrite),
            (ctx.table_id, RdgBufferUsage::ComputeStorageWrite),
            (ids.cursor, RdgBufferUsage::ComputeStorageReadWrite),
            (ids.readback, RdgBufferUsage::ComputeStorageWrite),
        ],
        GpuCommand::compute(ctx.pipes.plan_move, &plan_pc, [1, 1, 1]),
        false,
    );

    let aligned_scratch = sc
        .build_scratch
        .device_address
        .next_multiple_of(ctx.scratch_align);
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
        src_infos_stride: MOVE_OBJECTS_INFO_BYTES as u64,
        src_infos_bytes: (spec.chunk_len * MOVE_OBJECTS_INFO_BYTES) as u64,
        count_address: sc.counters.device_address,
        resolution_flags: 0,
    });
    rdg.add_system(
        "DagBlasMoveCompact",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (ids.counters, RdgBufferUsage::AccelerationIndirectInput),
            (ids.move_srcs, RdgBufferUsage::AccelerationIndirectInput),
            (ids.move_dsts, RdgBufferUsage::AccelerationInput),
            (ids.implicit, RdgBufferUsage::AccelerationInput),
            (ids.scratch, RdgBufferUsage::AccelerationScratch),
            (ids.slab_buf, RdgBufferUsage::AccelerationOutput),
        ],
        GpuCommand::acceleration(move_cmd),
        true,
    );
}
