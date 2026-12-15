//! Camera and VSM cuts run in separate phases, so the two breadth-first
//! traversals share both ping-pong buffers and the primary range queue.
use super::*;
use RdgBufferUsage::{
    ComputeStorageRead as Read, ComputeStorageReadWrite as Update, ComputeStorageWrite as Write,
};
use engine_render_core::gpu_scene::BvhPass;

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
    count: u32,
    padding: u32,
}
const _: () = assert!(std::mem::size_of::<IndexedShadowPush>() == 88);

pub(super) fn indexed(env: &RenderContext, rdg: &mut GpuSystemGraph) {
    let s = env.gpu_scene;
    let fb = &s.frame_bufs[env.frame_slot % MAX_FRAMES_IN_FLIGHT];
    let pc = IndexedShadowPush {
        camera: fb.camera_buf.device_address,
        instances: s.instances_gpu_buf.device_address,
        frame: fb.vsm_frame_buf.device_address,
        mapping: s.vsm_mapping_buf.device_address,
        wanted: fb.vsm_wanted_buf.device_address,
        near_args: fb.indirect_near_buf.device_address,
        far_args: fb.indirect_far_buf.device_address,
        near_visible: fb.visible_near_buf.device_address,
        far_visible: fb.visible_far_buf.device_address,
        draw_groups: fb.draw_groups_buf.device_address,
        count: s.active_instance_count,
        padding: 0,
    };
    let buffers = [
        (&s.instances_gpu_buf, Read),
        (&s.vsm_mapping_buf, Read),
        (&fb.vsm_wanted_buf, Read),
        (&fb.indirect_near_buf, Update),
        (&fb.indirect_far_buf, Update),
        (&fb.visible_near_buf, Write),
        (&fb.visible_far_buf, Write),
        (&fb.draw_groups_buf, Read),
    ]
    .into_iter()
    .map(|(b, usage)| (rdg.track_buffer(b.handle), usage))
    .collect();
    rdg.add_system(
        "IndexedShadowCull",
        RdgQueue::Graphics,
        vec![],
        buffers,
        GpuCommand::Compute {
            pipeline: s.pipelines.vsm_indexed,
            push_constants: bytemuck::bytes_of(&pc).to_vec(),
            groups: [pc.count.div_ceil(64), 1, 1],
        },
        false,
    );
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
const _: () = assert!(std::mem::size_of::<ShadowWalkPush>() == 104);

pub(super) fn walk(env: &RenderContext, rdg: &mut GpuSystemGraph) -> Result<()> {
    let scene = env.gpu_scene;
    let fb = &scene.frame_bufs[env.frame_slot % MAX_FRAMES_IN_FLIGHT];
    let levels = BvhPass::Shadow.levels(fb, scene.max_scene_bvh_depth)?;
    let args = rdg.track_buffer(fb.cluster_args_buf.handle);
    let common = [
        (rdg.track_buffer(scene.instances_gpu_buf.handle), Read),
        (rdg.track_buffer(scene.material_table_buf.handle), Read),
        (rdg.track_buffer(fb.skins_gpu_buf.handle), Read),
        (rdg.track_buffer(scene.vsm_mapping_buf.handle), Read),
        (args, Update),
    ];
    let mut pc = ShadowWalkPush {
        camera_bda: fb.camera_buf.device_address,
        instances_bda: scene.instances_gpu_buf.device_address,
        skin_mats_bda: fb.skins_gpu_buf.device_address,
        frame_bda: fb.vsm_frame_buf.device_address,
        mapping_bda: scene.vsm_mapping_buf.device_address,
        wanted_bda: fb.vsm_wanted_buf.device_address,
        args_bda: fb.cluster_args_buf.device_address,
        input_bda: fb.dag_indices_buf.device_address,
        output_bda: fb.bvh_nodes_a_buf.device_address,
        ranges_bda: fb.cluster_candidates_buf.device_address,
        instance_count: scene.active_dag_instance_count,
        max_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
        max_ranges: GpuSceneCache::MAX_CLUSTERS as u32,
        in_word: 0,
        out_word: cluster_args::DAG_SHADOW_NODES,
        padding: 0,
    };
    let mut seed = common.to_vec();
    seed.extend([
        (rdg.track_buffer(fb.vsm_wanted_buf.handle), Read),
        (rdg.track_buffer(fb.dag_indices_buf.handle), Read),
        (rdg.track_buffer(fb.bvh_nodes_a_buf.handle), Write),
    ]);
    rdg.add_system(
        "ShadowInstanceSeed",
        RdgQueue::Graphics,
        vec![],
        seed,
        GpuCommand::Compute {
            pipeline: scene.pipelines.vsm_seed,
            push_constants: bytemuck::bytes_of(&pc).to_vec(),
            groups: [pc.instance_count.div_ceil(64), 1, 1],
        },
        false,
    );
    for level in levels {
        pc.input_bda = level.input.device_address;
        pc.output_bda = level.output.map_or(0, |out| out.device_address);
        pc.in_word = level.in_word;
        pc.out_word = level.out_word;
        let mut access = common.to_vec();
        access.push((rdg.track_buffer(level.input.handle), Read));
        access.push((rdg.track_buffer(fb.cluster_candidates_buf.handle), Update));
        if let Some(output) = level.output {
            access.push((rdg.track_buffer(output.handle), Write));
        }
        rdg.add_system(
            level.name,
            RdgQueue::Graphics,
            vec![],
            access,
            GpuCommand::ComputeIndirect {
                pipeline: scene.pipelines.vsm_nodes,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                args_buffer: args,
                args_offset: u64::from(pc.in_word) * 4,
            },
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
const _: () = assert!(std::mem::size_of::<ShadowCullPush>() == 128);

pub(super) fn resolve(stage: &Vsm, env: &RenderContext, rdg: &mut GpuSystemGraph) {
    let scene = env.gpu_scene;
    let fb = &scene.frame_bufs[env.frame_slot % MAX_FRAMES_IN_FLIGHT];
    let args = rdg.track_buffer(fb.cluster_args_buf.handle);
    let mapping = rdg.track_buffer(scene.vsm_mapping_buf.handle);
    let stats = rdg.track_buffer(fb.feedback_buf.handle);
    let retry = matches!(stage, Vsm::Retry | Vsm::CheckRetry);
    let check = matches!(stage, Vsm::Check | Vsm::CheckRetry);
    // Queue validation and direct root retries need the number of instances.
    // Only the indirect full cut indexes the compact candidate ranges.
    let (work, work_count) = if retry || check {
        (&fb.dag_indices_buf, scene.active_dag_instance_count)
    } else {
        (
            &fb.cluster_candidates_buf,
            GpuSceneCache::MAX_CLUSTERS as u32,
        )
    };
    let limit = env.config.page_budgets.shadow_job_limit;
    let [near_clusters, far_clusters] = fb.shadow_triangle_queues();
    let cull = ShadowCullPush {
        camera_bda: fb.camera_buf.device_address,
        instances_bda: scene.instances_gpu_buf.device_address,
        skin_mats_bda: fb.skins_gpu_buf.device_address,
        shadow_near_buf_bda: near_clusters.device_address,
        shadow_far_buf_bda: far_clusters.device_address,
        shadow_near_bricks_bda: fb.shadow_near_bricks_buf.device_address,
        shadow_far_bricks_bda: fb.shadow_far_bricks_buf.device_address,
        cluster_args_bda: fb.cluster_args_buf.device_address,
        frame_bda: fb.vsm_frame_buf.device_address,
        mapping_bda: scene.vsm_mapping_buf.device_address,
        work_count,
        max_shadow_clusters: limit.min(GpuSceneCache::MAX_SHADOW_CLUSTERS as u32),
        max_shadow_brick_jobs: limit.min(GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u32),
        retry: u32::from(retry),
        tags_bda: scene.vsm_tags_buf.device_address,
        stats_bda: fb.feedback_buf.device_address,
        wanted_bda: fb.vsm_wanted_buf.device_address,
        work_bda: work.device_address,
    };
    let push_constants = bytemuck::bytes_of(&cull).to_vec();
    let mut buffers = vec![(args, Update), (stats, Update)];
    if check {
        buffers.push((mapping, Update));
        buffers.push((rdg.track_buffer(scene.vsm_tags_buf.handle), Update));
        rdg.add_system(
            if retry {
                "ShadowCheckRootCut"
            } else {
                "ShadowCheckQueues"
            },
            RdgQueue::Graphics,
            vec![],
            buffers,
            GpuCommand::Compute {
                pipeline: scene.pipelines.vsm_check,
                push_constants,
                groups: [1, 1, 1],
            },
            false,
        );
        return;
    }
    let list_access = if retry { Update } else { Write };
    buffers.extend([
        (rdg.track_buffer(scene.instances_gpu_buf.handle), Read),
        (rdg.track_buffer(work.handle), Read),
        (rdg.track_buffer(fb.skins_gpu_buf.handle), Read),
        (rdg.track_buffer(scene.material_table_buf.handle), Read),
        (mapping, Read),
        (rdg.track_buffer(near_clusters.handle), list_access),
        (rdg.track_buffer(far_clusters.handle), list_access),
        (
            rdg.track_buffer(fb.shadow_near_bricks_buf.handle),
            list_access,
        ),
        (
            rdg.track_buffer(fb.shadow_far_bricks_buf.handle),
            list_access,
        ),
        (rdg.track_buffer(fb.geom_feedback_buf.handle), Update),
        (rdg.track_buffer(fb.geom_page_used_bits_buf.handle), Update),
    ]);
    let (name, pipeline, word) = if retry {
        buffers.push((rdg.track_buffer(fb.vsm_wanted_buf.handle), Read));
        (
            "ShadowRetryRootCut",
            scene.pipelines.vsm_retry,
            cluster_args::SHADOW_RETRY,
        )
    } else {
        (
            "ShadowCullClipmapsAndHorizon",
            scene.pipelines.vsm_cull,
            cluster_args::DAG_SHADOW_RANGES,
        )
    };
    rdg.add_system(
        name,
        RdgQueue::Graphics,
        vec![],
        buffers,
        GpuCommand::ComputeIndirect {
            pipeline,
            push_constants,
            args_buffer: args,
            args_offset: u64::from(word) * 4,
        },
        false,
    );
}
