//! Camera and VSM cuts run in separate phases, so the two breadth-first
//! traversals share both ping-pong buffers and the primary range queue.
use super::*;
use RdgBufferUsage::{
    ComputeStorageRead as Read, ComputeStorageReadWrite as Update, ComputeStorageWrite as Write,
};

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
const LEVELS: [&str; cluster_args::BVH_MAIN.len()] = [
    "ShadowBvhLevel0",
    "ShadowBvhLevel1",
    "ShadowBvhLevel2",
    "ShadowBvhLevel3",
    "ShadowBvhLevel4",
    "ShadowBvhLevel5",
    "ShadowBvhLevel6",
    "ShadowBvhLevel7",
];
const _: () = assert!(
    cluster_args::DAG_SHADOW_NODES + 4 * LEVELS.len() as u32 == cluster_args::DAG_SHADOW_RANGES
);

pub(super) fn walk(env: &RenderContext, rdg: &mut GpuSystemGraph) -> Result<()> {
    let scene = env.gpu_scene;
    let fb = &scene.frame_bufs[env.frame_slot % MAX_FRAMES_IN_FLIGHT];
    let depth = scene.max_scene_bvh_depth as usize;
    anyhow::ensure!(
        (1..=LEVELS.len()).contains(&depth),
        "unsupported shadow BVH depth {depth}"
    );
    let args = rdg.track_buffer(fb.cluster_args_buf.handle);
    let common = [
        (rdg.track_buffer(scene.instances_gpu_buf.handle), Read),
        (rdg.track_buffer(scene.material_table_buf.handle), Read),
        (rdg.track_buffer(fb.skins_gpu_buf.handle), Read),
        (rdg.track_buffer(scene.vsm_mapping_buf.handle), Read),
        (args, Update),
    ];
    let queues = [&fb.bvh_nodes_a_buf, &fb.bvh_nodes_b_buf];
    let mut pc = ShadowWalkPush {
        camera_bda: fb.camera_buf.device_address,
        instances_bda: scene.instances_gpu_buf.device_address,
        skin_mats_bda: fb.skins_gpu_buf.device_address,
        frame_bda: fb.vsm_frame_buf.device_address,
        mapping_bda: scene.vsm_mapping_buf.device_address,
        wanted_bda: fb.vsm_wanted_buf.device_address,
        args_bda: fb.cluster_args_buf.device_address,
        input_bda: fb.dag_indices_buf.device_address,
        output_bda: queues[0].device_address,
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
        (rdg.track_buffer(queues[0].handle), Write),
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
    for (level, &name) in LEVELS[..depth].iter().enumerate() {
        let input = queues[level % 2];
        let output = queues[(level + 1) % 2];
        pc.input_bda = input.device_address;
        pc.output_bda = output.device_address;
        pc.in_word = pc.out_word;
        pc.out_word = if level + 1 < depth {
            pc.in_word + 4
        } else {
            u32::MAX
        };
        let mut access = common.to_vec();
        access.push((rdg.track_buffer(input.handle), Read));
        access.push((rdg.track_buffer(fb.cluster_candidates_buf.handle), Update));
        if level + 1 < depth {
            access.push((rdg.track_buffer(output.handle), Write));
        }
        rdg.add_system(
            name,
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
    let cull = ShadowCullPush {
        camera_bda: fb.camera_buf.device_address,
        instances_bda: scene.instances_gpu_buf.device_address,
        skin_mats_bda: fb.skins_gpu_buf.device_address,
        shadow_near_buf_bda: fb.shadow_near_clusters_buf.device_address,
        shadow_far_buf_bda: fb.shadow_far_clusters_buf.device_address,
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
    buffers.extend([
        (rdg.track_buffer(scene.instances_gpu_buf.handle), Read),
        (rdg.track_buffer(work.handle), Read),
        (rdg.track_buffer(fb.skins_gpu_buf.handle), Read),
        (rdg.track_buffer(scene.material_table_buf.handle), Read),
        (mapping, Read),
        (rdg.track_buffer(fb.shadow_near_clusters_buf.handle), Update),
        (rdg.track_buffer(fb.shadow_far_clusters_buf.handle), Update),
        (rdg.track_buffer(fb.shadow_near_bricks_buf.handle), Update),
        (rdg.track_buffer(fb.shadow_far_bricks_buf.handle), Update),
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
