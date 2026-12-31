//! Shadow traversal uses dedicated transient queues. The RDG can alias them
//! with camera work when their scheduled lifetimes do not overlap.

use crate::{
    Vsm,
    pipelines::shaders,
    vsm_state::{FAR_VISIBLE_SLOTS, NEAR_VISIBLE_SLOTS, VSM_LEVELS, VsmContext},
};
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    BufferKey, DispatchSize, GpuCommand, GpuSystemGraph,
    RdgBufferUsage::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Update, ComputeStorageWrite as Write,
    },
    RdgQueue, RenderContext, buf, cluster_args,
    gpu_scene::{BvhPass, DrawIndexedIndirectCmd, GpuSceneCache},
};

// Pack the clipmap in the low three bits. Each batch owns VSM_LEVELS
// entries per instance in the near list and one in the far list.
const _: () = assert!(VSM_LEVELS <= 8 && GpuSceneCache::MAX_INSTANCES <= 1 << 29);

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
    shaders::VSM_INDEXED_COMP_PUSH_BYTES,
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
    // Vsm::Indexed is enabled only when at least one indexed caster exists.
    let byte_len =
        (s.world.draw_batches.len() * std::mem::size_of::<DrawIndexedIndirectCmd>()) as u64;
    let tmpl = rdg.track_buffer(fb.indirect_template_buf.handle);
    let near_args_id = rdg.track_buffer(fb.indirect_near_buf.handle);
    let far_args_id = rdg.track_buffer(fb.indirect_far_buf.handle);
    rdg.copy_buffer("ResetIndirectNear", tmpl, near_args_id, byte_len);
    rdg.copy_buffer("ResetIndirectFar", tmpl, far_args_id, byte_len);
    let visible_near =
        env.transient_buffer_typed(rdg, buf::VSM_VISIBLE_NEAR, NEAR_VISIBLE_SLOTS)?;
    let visible_far = env.transient_buffer_typed(rdg, buf::VSM_VISIBLE_FAR, FAR_VISIBLE_SLOTS)?;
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
    let buffers = vec![
        (ctx.camera, Read),
        (ctx.frame, Read),
        (rdg.track_buffer(s.world.instances_gpu_buf.handle), Read),
        (rdg.track_buffer(s.world.mesh_table_buf.handle), Read),
        (ctx.mapping, Read),
        (ctx.wanted, Read),
        (near_args_id, Update),
        (far_args_id, Update),
        (rdg.track_buffer(fb.draw_groups_buf.handle), Read),
        (visible_near.id, Write),
        (visible_far.id, Write),
    ];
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
    shaders::VSM_SEED_COMP_PUSH_BYTES,
    shaders::VSM_NODES_COMP_PUSH_BYTES,
);

fn shadow_nodes<T: Copy>(
    depth: u32,
    mut allocate: impl FnMut(BufferKey<[u32; 4]>) -> Result<T>,
) -> Result<[T; 2]> {
    let seed = allocate(buf::VSM_BVH_NODES_A)?;
    // The terminal level never emits another node. For a single level only
    // index zero is used; avoid reserving a second 8 MiB queue for this view.
    let next = if depth == 1 {
        seed
    } else {
        allocate(buf::VSM_BVH_NODES_B)?
    };
    Ok([seed, next])
}

pub(super) fn walk(env: &RenderContext, rdg: &mut GpuSystemGraph, ctx: &VsmContext) -> Result<()> {
    let scene = env.gpu_scene;
    let vsm = &ctx.vsm;
    let pipes = &ctx.pipes;
    let fb = env.frame_buffers();
    let depth = scene.world.max_scene_bvh_depth;
    let levels = BvhPass::Shadow.levels([0, 1], None, depth)?;
    let nodes = shadow_nodes(depth, |key| {
        env.transient_buffer_typed(rdg, key, GpuSceneCache::MAX_BVH_QUEUE as u64)
    })?;
    let candidates = env.transient_buffer_typed(
        rdg,
        buf::VSM_CLUSTER_CANDIDATES,
        GpuSceneCache::MAX_CLUSTERS as u64,
    )?;
    let args = rdg.track_buffer(fb.cluster_args_buf.handle);
    let [meshes, assemblies] = scene.cluster_tables(rdg, Read);
    let common = [
        (ctx.camera, Read),
        (ctx.frame, Read),
        (rdg.track_buffer(scene.world.instances_gpu_buf.handle), Read),
        meshes,
        assemblies,
        (
            rdg.track_buffer(scene.world.material_table_buf.handle),
            Read,
        ),
        (rdg.track_buffer(fb.skins_gpu_buf.handle), Read),
        (ctx.mapping, Read),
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
        output_bda: nodes[0].address,
        ranges_bda: candidates.address,
        instance_count: scene.world.active_dag_instance_count,
        max_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
        max_ranges: GpuSceneCache::MAX_CLUSTERS as u32,
        in_word: 0,
        out_word: cluster_args::DAG_SHADOW_NODES,
        padding: 0,
    };
    let mut seed = Vec::with_capacity(common.len() + 3);
    seed.extend(common);
    seed.extend([
        (ctx.wanted, Read),
        (rdg.track_buffer(fb.dag_indices_buf.handle), Read),
        (nodes[0].id, Write),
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
        let input = nodes[level.input];
        let output = level.output.map(|i| nodes[i]);
        pc.input_bda = input.address;
        pc.output_bda = output.map_or(0, |out| out.address);
        pc.in_word = level.in_word;
        pc.out_word = level.out_word;
        let mut access = Vec::with_capacity(common.len() + 3);
        access.extend(common);
        access.push((input.id, Read));
        access.push((candidates.id, Update));
        if let Some(output) = output {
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
    shaders::VSM_CHECK_COMP_PUSH_BYTES,
    shaders::VSM_RETRY_COMP_PUSH_BYTES,
    shaders::VSM_CULL_COMP_PUSH_BYTES,
);

impl ShadowCullPush {
    /// Both validation passes compare job counts against the exact limits used by
    /// their producer. The check kernel never dereferences either output list.
    fn for_stage(stage: Vsm, limit: u32, has_voxels: bool) -> Self {
        Self {
            retry: u32::from(matches!(stage, Vsm::Retry | Vsm::CheckRetry)),
            max_shadow_clusters: limit.min(GpuSceneCache::MAX_SHADOW_CLUSTERS as u32),
            max_shadow_brick_jobs: if has_voxels {
                limit.min(GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u32)
            } else {
                0
            },
            ..Self::zeroed()
        }
    }

    fn base(stage: Vsm, env: &RenderContext, ctx: &VsmContext) -> Self {
        let scene = env.gpu_scene;
        let fb = env.frame_buffers();
        Self {
            cluster_args_bda: fb.cluster_args_buf.device_address,
            mapping_bda: ctx.vsm.mapping_buf.device_address,
            stats_bda: fb.feedback_buf.device_address,
            work_count: scene.world.active_dag_instance_count,
            ..Self::for_stage(
                stage,
                env.config.page_budgets.shadow_job_limit,
                scene.has_voxel_bricks(),
            )
        }
    }
}

pub(super) fn check(stage: Vsm, env: &RenderContext, rdg: &mut GpuSystemGraph, ctx: &VsmContext) {
    let fb = env.frame_buffers();
    let mut cull = ShadowCullPush::base(stage, env, ctx);
    cull.tags_bda = ctx.vsm.tags_buf.device_address;
    let buffers = vec![
        (rdg.track_buffer(fb.cluster_args_buf.handle), Update),
        (rdg.track_buffer(fb.feedback_buf.handle), Update),
        (ctx.mapping, Update),
        (ctx.tags, Update),
    ];
    rdg.add_system(
        if cull.retry != 0 {
            "ShadowCheckRootCut"
        } else {
            "ShadowCheckQueues"
        },
        RdgQueue::Graphics,
        vec![],
        buffers,
        GpuCommand::compute(ctx.pipes.vsm_check, &cull, [1, 1, 1]),
        false,
    );
}

pub(super) fn cull(
    stage: Vsm,
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    ctx: &VsmContext,
) -> Result<()> {
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
    let args = rdg.track_buffer(fb.cluster_args_buf.handle);
    let stats = rdg.track_buffer(fb.feedback_buf.handle);
    let mut cull = ShadowCullPush::base(stage, env, ctx);
    let retry = cull.retry != 0;
    cull.camera_bda = fb.camera_buf.device_address;
    cull.instances_bda = scene.world.instances_gpu_buf.device_address;
    cull.skin_mats_bda = fb.skins_gpu_buf.device_address;
    cull.frame_bda = fb.vsm_frame_buf.device_address;
    cull.wanted_bda = ctx.vsm.wanted_buf.device_address;
    let work_id = if retry {
        cull.work_bda = fb.dag_indices_buf.device_address;
        rdg.track_buffer(fb.dag_indices_buf.handle)
    } else {
        let candidates = env.transient_buffer_typed(
            rdg,
            buf::VSM_CLUSTER_CANDIDATES,
            GpuSceneCache::MAX_CLUSTERS as u64,
        )?;
        cull.work_count = GpuSceneCache::MAX_CLUSTERS as u32;
        cull.work_bda = candidates.address;
        candidates.id
    };
    // A retry keeps the untruncated cascade, so its lists must remain live.
    let list_access = if retry { Update } else { Write };
    let capacity = GpuSceneCache::MAX_SHADOW_CLUSTERS as u64;
    let near = env.transient_buffer_typed(rdg, buf::VSM_NEAR_TRIANGLES, capacity)?;
    let far = env.transient_buffer_typed(rdg, buf::VSM_FAR_TRIANGLES, capacity)?;
    cull.shadow_near_buf_bda = near.address;
    cull.shadow_far_buf_bda = far.address;
    let mut buffers = Vec::with_capacity(18);
    let [meshes, assemblies] = scene.cluster_tables(rdg, Read);
    buffers.extend([
        (args, Update),
        (stats, Update),
        (ctx.camera, Read),
        (ctx.frame, Read),
        (rdg.track_buffer(scene.world.instances_gpu_buf.handle), Read),
        meshes,
        assemblies,
        (work_id, Read),
        (ctx.wanted, Read),
        (rdg.track_buffer(fb.skins_gpu_buf.handle), Read),
        (
            rdg.track_buffer(scene.world.material_table_buf.handle),
            Read,
        ),
        (ctx.mapping, Read),
        (near.id, list_access),
        (far.id, list_access),
        (rdg.track_buffer(fb.geom_feedback_buf.handle), Update),
        (rdg.track_buffer(fb.geom_page_used_bits_buf.handle), Update),
    ]);
    if scene.has_voxel_bricks() {
        let capacity = GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u64;
        let near = env.transient_buffer_typed(rdg, buf::VSM_NEAR_BRICKS, capacity)?;
        let far = env.transient_buffer_typed(rdg, buf::VSM_FAR_BRICKS, capacity)?;
        cull.shadow_near_bricks_bda = near.address;
        cull.shadow_far_bricks_bda = far.address;
        buffers.extend([(near.id, list_access), (far.id, list_access)]);
    }
    let (name, pipeline, word) = if retry {
        (
            "ShadowRetryRootCut",
            ctx.pipes.vsm_retry,
            cluster_args::SHADOW_RETRY,
        )
    } else {
        (
            "ShadowCullClipmapsAndHorizon",
            ctx.pipes.vsm_cull,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_walk_requests_only_referenced_node_queues() -> Result<()> {
        for depth in 1..=cluster_args::BVH_LEVELS as u32 {
            let mut requested = Vec::new();
            let nodes = shadow_nodes(depth, |key| {
                requested.push(key.name);
                Ok(key.name)
            })?;
            let levels = BvhPass::Shadow.levels([0, 1], None, depth)?;
            let mut input = nodes[0];
            let mut count = 0;
            for level in levels {
                assert_eq!(nodes[level.input], input);
                count += 1;
                if let Some(output) = level.output {
                    assert_ne!(nodes[output], input);
                    input = nodes[output];
                } else {
                    assert_eq!(count, depth);
                }
            }
            assert_eq!(count, depth);
            assert_eq!(requested.len(), depth.min(2) as usize);
        }
        Ok(())
    }

    #[test]
    fn check_passes_validate_voxel_jobs_even_without_binding_output_lists() {
        for (producer, check) in [(Vsm::Cull, Vsm::Check), (Vsm::Retry, Vsm::CheckRetry)] {
            for limit in [17, u32::MAX] {
                let emit = ShadowCullPush::for_stage(producer, limit, true);
                let validate = ShadowCullPush::for_stage(check, limit, true);
                assert!(validate.max_shadow_brick_jobs > 0);
                assert_eq!(validate.max_shadow_brick_jobs, emit.max_shadow_brick_jobs);
                assert_eq!(validate.max_shadow_clusters, emit.max_shadow_clusters);
                assert_eq!(validate.retry, emit.retry);
                assert_eq!(validate.shadow_near_bricks_bda, 0);
                assert_eq!(validate.shadow_far_bricks_bda, 0);
            }
            let without_bricks = ShadowCullPush::for_stage(check, 17, false);
            assert_eq!(without_bricks.max_shadow_brick_jobs, 0);
            assert_eq!(without_bricks.max_shadow_clusters, 17);
        }
    }
}
