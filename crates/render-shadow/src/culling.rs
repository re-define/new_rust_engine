//! Camera and VSM cuts run in separate phases, so the two breadth-first
//! traversals share both ping-pong buffers and the primary range queue.
use super::*;
use RdgBufferUsage::{
    ComputeStorageRead as Read, ComputeStorageReadWrite as Update, ComputeStorageWrite as Write,
};
use engine_render_core::{buf, gpu_scene::BvhPass};

// Pack the clipmap in the low three bits. Each batch owns VSM_LEVELS
// entries per instance in the near list and one in the far list.
const _: () = assert!(
    engine_render_core::layout::VSM_PAGE_WIDTHS.len() <= 8
        && GpuSceneCache::MAX_INSTANCES <= 1 << 29
);
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct IndexedShadowPush {
    camera: u64,
    instances: u64,
    frame: u64,
    mapping: u64,
    wanted: u64,
    near_args: u64,
    far_args: u64,
    near_visible: u64,
    far_visible: u64,
    draw_groups: u64,
    dyn_count: u32,
    static_low: u32,
}
engine_render_core::assert_push_abi!(IndexedShadowPush =>
    crate::pipelines::shaders::VSM_INDEXED_COMP_PUSH_BYTES,
);

pub(super) fn indexed(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    ctx: &VsmContext,
) -> Result<()> {
    let s = env.gpu_scene;
    let vsm = &ctx.vsm;
    let pipes = &ctx.pipes;
    let fb = env.frame_buffers();
    if !s.world.draw_batches.is_empty() {
        let byte_len =
            (s.world.draw_batches.len() * std::mem::size_of::<DrawIndexedIndirectCmd>()) as u64;
        let tmpl = rdg.track_buffer(fb.indirect_template_buf.handle);
        for (name, dst) in [
            ("ResetIndirectNear", &fb.indirect_near_buf),
            ("ResetIndirectFar", &fb.indirect_far_buf),
        ] {
            let dst_id = rdg.track_buffer(dst.handle);
            rdg.copy_buffer(name, tmpl, dst_id, byte_len);
        }
    }
    let far_slots = GpuSceneCache::INDEXED_DRAW_SLOT_BYTES / 4;
    let near_slots = far_slots * engine_render_core::layout::VSM_PAGE_WIDTHS.len() as u64;
    let visible_near = env.transient_buffer_typed(rdg, buf::VSM_VISIBLE_NEAR, near_slots)?;
    let visible_far = env.transient_buffer_typed(rdg, buf::VSM_VISIBLE_FAR, far_slots)?;
    let dispatch_span = s.active_dispatch_span();
    let pc = IndexedShadowPush {
        camera: fb.camera_buf.device_address,
        instances: s.world.instances_gpu_buf.device_address,
        frame: fb.vsm_frame_buf.device_address,
        mapping: vsm.mapping_buf.device_address,
        wanted: vsm.wanted_buf.device_address,
        near_args: fb.indirect_near_buf.device_address,
        far_args: fb.indirect_far_buf.device_address,
        near_visible: visible_near.address,
        far_visible: visible_far.address,
        draw_groups: fb.draw_groups_buf.device_address,
        dyn_count: s.world.active_dyn_span,
        static_low: s.world.active_static_low,
    };
    let mut buffers: Vec<_> = [
        (s.world.instances_gpu_buf.handle, Read),
        (vsm.mapping_buf.handle, Read),
        (vsm.wanted_buf.handle, Read),
        (fb.indirect_near_buf.handle, Update),
        (fb.indirect_far_buf.handle, Update),
        (fb.draw_groups_buf.handle, Read),
    ]
    .into_iter()
    .map(|(h, usage)| (rdg.track_buffer(h), usage))
    .collect();
    buffers.push((visible_near.id, Write));
    buffers.push((visible_far.id, Write));
    rdg.add_system(
        "IndexedShadowCull",
        RdgQueue::Graphics,
        vec![],
        buffers,
        GpuCommand::compute(pipes.vsm_indexed, &pc, [dispatch_span.div_ceil(64), 1, 1]),
        false,
    );
    Ok(())
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ShadowWalkPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    frame_bda: u64,
    mapping_bda: u64,
    wanted_bda: u64,
    args_bda: u64,
    input_bda: u64,
    output_bda: u64,
    ranges_bda: u64,
    instance_count: u32,
    max_nodes: u32,
    max_ranges: u32,
    in_word: u32,
    out_word: u32,
    padding: u32,
}
engine_render_core::assert_push_abi!(ShadowWalkPush =>
    crate::pipelines::shaders::VSM_SEED_COMP_PUSH_BYTES,
    crate::pipelines::shaders::VSM_NODES_COMP_PUSH_BYTES,
);

pub(super) fn walk(env: &RenderContext, rdg: &mut GpuSystemGraph, ctx: &VsmContext) -> Result<()> {
    let scene = env.gpu_scene;
    let vsm = &ctx.vsm;
    let pipes = &ctx.pipes;
    let fb = env.frame_buffers();
    let bvh_a = env.transient_buffer_typed(
        rdg,
        buf::VSM_BVH_NODES_A,
        GpuSceneCache::MAX_BVH_QUEUE as u64,
    )?;
    let bvh_b = env.transient_buffer_typed(
        rdg,
        buf::VSM_BVH_NODES_B,
        GpuSceneCache::MAX_BVH_QUEUE as u64,
    )?;
    let candidates = env.transient_buffer_typed(
        rdg,
        buf::VSM_CLUSTER_CANDIDATES,
        GpuSceneCache::MAX_CLUSTERS as u64,
    )?;
    let levels = BvhPass::Shadow.levels([bvh_a, bvh_b], None, scene.world.max_scene_bvh_depth)?;
    let args = rdg.track_buffer(fb.cluster_args_buf.handle);
    let common = [
        (rdg.track_buffer(scene.world.instances_gpu_buf.handle), Read),
        (rdg.track_buffer(scene.world.material_table_buf.handle), Read),
        (rdg.track_buffer(fb.skins_gpu_buf.handle), Read),
        (rdg.track_buffer(vsm.mapping_buf.handle), Read),
        (args, Update),
    ];
    let mut pc = ShadowWalkPush {
        camera_bda: fb.camera_buf.device_address,
        instances_bda: scene.world.instances_gpu_buf.device_address,
        skin_mats_bda: fb.skins_gpu_buf.device_address,
        frame_bda: fb.vsm_frame_buf.device_address,
        mapping_bda: vsm.mapping_buf.device_address,
        wanted_bda: vsm.wanted_buf.device_address,
        args_bda: fb.cluster_args_buf.device_address,
        input_bda: fb.dag_indices_buf.device_address,
        output_bda: bvh_a.address,
        ranges_bda: candidates.address,
        instance_count: scene.world.active_dag_instance_count,
        max_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
        max_ranges: GpuSceneCache::MAX_CLUSTERS as u32,
        in_word: 0,
        out_word: cluster_args::DAG_SHADOW_NODES,
        padding: 0,
    };
    let mut seed = common.to_vec();
    seed.extend([
        (rdg.track_buffer(vsm.wanted_buf.handle), Read),
        (rdg.track_buffer(fb.dag_indices_buf.handle), Read),
        (bvh_a.id, Write),
    ]);
    rdg.add_system(
        "ShadowInstanceSeed",
        RdgQueue::Graphics,
        vec![],
        seed,
        GpuCommand::compute(pipes.vsm_seed, &pc, [pc.instance_count.div_ceil(64), 1, 1]),
        false,
    );
    for level in levels {
        pc.input_bda = level.input.address;
        pc.output_bda = level.output.map_or(0, |out| out.address);
        pc.in_word = level.in_word;
        pc.out_word = level.out_word;
        let mut access = common.to_vec();
        access.push((level.input.id, Read));
        access.push((candidates.id, Update));
        if let Some(output) = level.output {
            access.push((output.id, Write));
        }
        rdg.add_system(
            level.name,
            RdgQueue::Graphics,
            vec![],
            access,
            DispatchSize::Indirect {
                args_buffer: args,
                args_offset: u64::from(pc.in_word) * 4,
            }
            .command(pipes.vsm_nodes, &pc, false),
            false,
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ShadowCullPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    shadow_near_buf_bda: u64,
    shadow_far_buf_bda: u64,
    shadow_near_bricks_bda: u64,
    shadow_far_bricks_bda: u64,
    cluster_args_bda: u64,
    frame_bda: u64,
    mapping_bda: u64,
    work_count: u32,
    max_shadow_clusters: u32,
    max_shadow_brick_jobs: u32,
    retry: u32,
    tags_bda: u64,
    stats_bda: u64,
    wanted_bda: u64,
    work_bda: u64,
}
engine_render_core::assert_push_abi!(ShadowCullPush =>
    crate::pipelines::shaders::VSM_CHECK_COMP_PUSH_BYTES,
    crate::pipelines::shaders::VSM_RETRY_COMP_PUSH_BYTES,
    crate::pipelines::shaders::VSM_CULL_COMP_PUSH_BYTES,
);

pub(super) fn resolve(
    stage: &Vsm,
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    ctx: &VsmContext,
) -> Result<()> {
    let scene = env.gpu_scene;
    let vsm = &ctx.vsm;
    let pipes = &ctx.pipes;
    let fb = env.frame_buffers();
    let args = rdg.track_buffer(fb.cluster_args_buf.handle);
    let mapping = rdg.track_buffer(vsm.mapping_buf.handle);
    let stats = rdg.track_buffer(fb.feedback_buf.handle);
    let retry = matches!(stage, Vsm::Retry | Vsm::CheckRetry);
    let check = matches!(stage, Vsm::Check | Vsm::CheckRetry);
    let (near_clusters, far_clusters) = if check {
        (None, None)
    } else {
        (
            Some(env.transient_buffer_typed(
                rdg,
                buf::VSM_NEAR_TRIANGLES,
                GpuSceneCache::MAX_SHADOW_CLUSTERS as u64,
            )?),
            Some(env.transient_buffer_typed(
                rdg,
                buf::VSM_FAR_TRIANGLES,
                GpuSceneCache::MAX_SHADOW_CLUSTERS as u64,
            )?),
        )
    };
    // Queue validation and direct root retries need the number of instances.
    // Only the indirect full cut indexes the compact candidate ranges.
    let (work_id, work_bda, work_count) = if retry || check {
        (
            rdg.track_buffer(fb.dag_indices_buf.handle),
            fb.dag_indices_buf.device_address,
            scene.world.active_dag_instance_count,
        )
    } else {
        let candidates = env.transient_buffer_typed(
            rdg,
            buf::VSM_CLUSTER_CANDIDATES,
            GpuSceneCache::MAX_CLUSTERS as u64,
        )?;
        (
            candidates.id,
            candidates.address,
            GpuSceneCache::MAX_CLUSTERS as u32,
        )
    };
    let has_voxels = !check && scene.has_voxel_bricks();
    let (near_bricks, far_bricks) = if has_voxels {
        let cap = GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u64;
        (
            Some(env.transient_buffer_typed(rdg, buf::VSM_NEAR_BRICKS, cap)?),
            Some(env.transient_buffer_typed(rdg, buf::VSM_FAR_BRICKS, cap)?),
        )
    } else {
        (None, None)
    };
    let limit = env.config.page_budgets.shadow_job_limit;
    let cull = ShadowCullPush {
        camera_bda: fb.camera_buf.device_address,
        instances_bda: scene.world.instances_gpu_buf.device_address,
        skin_mats_bda: fb.skins_gpu_buf.device_address,
        shadow_near_buf_bda: near_clusters.map_or(0, |b| b.address),
        shadow_far_buf_bda: far_clusters.map_or(0, |b| b.address),
        shadow_near_bricks_bda: near_bricks.map_or(0, |b| b.address),
        shadow_far_bricks_bda: far_bricks.map_or(0, |b| b.address),
        cluster_args_bda: fb.cluster_args_buf.device_address,
        frame_bda: fb.vsm_frame_buf.device_address,
        mapping_bda: vsm.mapping_buf.device_address,
        work_count,
        max_shadow_clusters: limit.min(GpuSceneCache::MAX_SHADOW_CLUSTERS as u32),
        max_shadow_brick_jobs: if scene.has_voxel_bricks() {
            limit.min(GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u32)
        } else {
            0
        },
        retry: u32::from(retry),
        tags_bda: vsm.tags_buf.device_address,
        stats_bda: fb.feedback_buf.device_address,
        wanted_bda: vsm.wanted_buf.device_address,
        work_bda,
    };
    let mut buffers = vec![(args, Update), (stats, Update)];
    if check {
        buffers.push((mapping, Update));
        buffers.push((rdg.track_buffer(vsm.tags_buf.handle), Update));
        rdg.add_system(
            if retry {
                "ShadowCheckRootCut"
            } else {
                "ShadowCheckQueues"
            },
            RdgQueue::Graphics,
            vec![],
            buffers,
            GpuCommand::compute(pipes.vsm_check, &cull, [1, 1, 1]),
            false,
        );
        return Ok(());
    }
    let (near_clusters, far_clusters) = (near_clusters.unwrap(), far_clusters.unwrap());
    let list_access = if retry { Update } else { Write };
    buffers.extend([
        (rdg.track_buffer(scene.world.instances_gpu_buf.handle), Read),
        (work_id, Read),
        (rdg.track_buffer(vsm.wanted_buf.handle), Read),
        (rdg.track_buffer(fb.skins_gpu_buf.handle), Read),
        (rdg.track_buffer(scene.world.material_table_buf.handle), Read),
        (mapping, Read),
        (near_clusters.id, list_access),
        (far_clusters.id, list_access),
    ]);
    if let (Some(nb), Some(fb_bricks)) = (near_bricks, far_bricks) {
        buffers.push((nb.id, list_access));
        buffers.push((fb_bricks.id, list_access));
    }
    buffers.push((rdg.track_buffer(fb.geom_feedback_buf.handle), Update));
    buffers.push((rdg.track_buffer(fb.geom_page_used_bits_buf.handle), Update));
    let (name, pipeline, word) = if retry {
        (
            "ShadowRetryRootCut",
            pipes.vsm_retry,
            cluster_args::SHADOW_RETRY,
        )
    } else {
        (
            "ShadowCullClipmapsAndHorizon",
            pipes.vsm_cull,
            cluster_args::DAG_SHADOW_RANGES,
        )
    };
    rdg.add_system(
        name,
        RdgQueue::Graphics,
        vec![],
        buffers,
        DispatchSize::Indirect {
            args_buffer: args,
            args_offset: u64::from(word) * 4,
        }
        .command(pipeline, &cull, false),
        false,
    );
    Ok(())
}
