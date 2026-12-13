//! Traditional instance candidates, BVH queues and the cluster cut.
//! The main traversal appends only subtrees the recovery traversal can finish.
use super::*;
use cluster_args::{BVH_MAIN, BVH_RECOVERY};

const MAIN: [&str; BVH_MAIN.len()] = [
    "ClusterBvhLevel0",
    "ClusterBvhLevel1",
    "ClusterBvhLevel2",
    "ClusterBvhLevel3",
    "ClusterBvhLevel4",
    "ClusterBvhLevel5",
    "ClusterBvhLevel6",
    "ClusterBvhLevel7",
];
const RECOVERY: [&str; BVH_RECOVERY.len()] = [
    "ClusterBvhRecover0",
    "ClusterBvhRecover1",
    "ClusterBvhRecover2",
];

impl Geometry<'_> {
    pub(super) fn instances(&mut self, phase: Phase) {
        let (fb, scene) = (self.fb, self.scene);
        let (t, lists) = (&scene.targets, phase.lists(fb));
        let layout = &t.hiz_layout;
        let pc = CullPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.instances_gpu_buf.device_address,
            indirect_main_bda: lists.indirect.device_address,
            indirect_near_bda: fb.indirect_near_buf.device_address,
            indirect_far_bda: fb.indirect_far_buf.device_address,
            visible_main_bda: lists.visible.device_address,
            visible_near_bda: fb.visible_near_buf.device_address,
            visible_far_bda: fb.visible_far_buf.device_address,
            hiz_bda: t.hiz_pyramid_buf.device_address,
            deferred_occ_bda: fb.deferred_occ_buf.device_address,
            stats_bda: fb.feedback_buf.device_address,
            instance_count: scene.active_instance_count,
            hiz_width: layout.mip0_width,
            hiz_height: layout.mip0_height,
            hiz_footer_offset: layout.footer_offset,
            pass_mode: phase.bit(),
            _pad0: 0,
        };
        let shadow_lists = [
            (&fb.indirect_near_buf, ComputeStorageReadWrite),
            (&fb.indirect_far_buf, ComputeStorageReadWrite),
            (&fb.visible_near_buf, ComputeStorageWrite),
            (&fb.visible_far_buf, ComputeStorageWrite),
        ];
        self.emit(
            phase.choose(
                "GpuCullPass1_FrustumAndPrevHiZ",
                "GpuCullPass2_RecoverDisoccluded",
            ),
            scene.pipelines.cull_frustum,
            pc,
            Direct([pc.instance_count.div_ceil(64), 1, 1]),
            [
                (&scene.instances_gpu_buf, ComputeStorageRead),
                (&t.hiz_pyramid_buf, ComputeStorageRead),
                (lists.indirect, ComputeStorageReadWrite),
                (lists.visible, ComputeStorageWrite),
                (
                    &fb.deferred_occ_buf,
                    phase.choose(ComputeStorageWrite, ComputeStorageRead),
                ),
                (&fb.feedback_buf, ComputeStorageReadWrite),
            ]
            .into_iter()
            .chain(shadow_lists.into_iter().take(phase.choose(4, 0))),
        );
    }
    pub(super) fn seed(&mut self) {
        let (fb, scene) = (self.fb, self.scene);
        let pc = ClusterInstPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.instances_gpu_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            bvh_nodes_0_bda: fb.bvh_nodes_a_buf.device_address,
            out_candidates_bda: fb.cluster_candidates_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            instance_count: scene.active_instance_count,
            max_bvh_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
            max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
            error_threshold_px: self.error_threshold(),
        };
        self.emit(
            "ClusterInstancesSeedPass",
            scene.pipelines.cluster_instances,
            pc,
            Direct([pc.instance_count.div_ceil(64), 1, 1]),
            [
                (&scene.instances_gpu_buf, ComputeStorageRead),
                (&fb.bvh_nodes_a_buf, ComputeStorageWrite),
                (&fb.cluster_candidates_buf, ComputeStorageWrite),
                (&fb.cluster_args_buf, ComputeStorageReadWrite),
                (&fb.geom_feedback_buf, ComputeAtomicOverlap),
                (&fb.geom_page_used_bits_buf, ComputeAtomicOverlap),
            ],
        );
    }
    fn error_threshold(&self) -> f32 {
        engine_render_core::GeometryStreamingSystem::BASE_ERROR_PX * self.scene.geometry_error_scale
    }

    pub(super) fn traverse(&mut self, phase: Phase) -> Result<()> {
        let (fb, scene) = (self.fb, self.scene);
        let t = &scene.targets;
        let layout = &t.hiz_layout;
        let depth = scene.max_scene_bvh_depth as usize;
        anyhow::ensure!(
            (1..=BVH_MAIN.len()).contains(&depth),
            "unsupported scene BVH depth {depth}"
        );
        let recovery_depth = depth.min(BVH_RECOVERY.len());
        let queues = [&fb.bvh_nodes_a_buf, &fb.bvh_nodes_b_buf];
        let mut input = phase.choose(queues[0], &fb.bvh_deferred_buf);
        let candidates = phase.choose(&fb.cluster_candidates_buf, &fb.cluster_deferred_buf);
        let (words, names) = match phase {
            Phase::Main => (&BVH_MAIN[..depth], &MAIN[..depth]),
            Phase::Recovery => (&BVH_RECOVERY[..recovery_depth], &RECOVERY[..recovery_depth]),
        };
        for (level, &word) in words.iter().enumerate() {
            let output = queues[(level + phase.choose(1, 0)) % 2];
            let next = words.get(level + 1);
            let deferred = phase == Phase::Main && depth - level <= recovery_depth;
            let test_hiz = deferred || phase == Phase::Recovery;
            let pc = ClusterBvhPush {
                camera_bda: fb.camera_buf.device_address,
                instances_bda: scene.instances_gpu_buf.device_address,
                skin_mats_bda: fb.skins_gpu_buf.device_address,
                in_nodes_bda: input.device_address,
                out_nodes_bda: output.device_address,
                out_candidates_bda: candidates.device_address,
                cluster_args_bda: fb.cluster_args_buf.device_address,
                hiz_bda: if test_hiz {
                    t.hiz_pyramid_buf.device_address
                } else {
                    0
                },
                deferred_nodes_bda: if deferred {
                    fb.bvh_deferred_buf.device_address
                } else {
                    0
                },
                in_args_word: word,
                out_args_word: next.copied().unwrap_or(u32::MAX),
                max_out_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
                max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
                error_threshold_px: self.error_threshold(),
                hiz_width: layout.mip0_width,
                hiz_height: layout.mip0_height,
                hiz_footer_offset: layout.footer_offset,
                pass_mode: phase.bit(),
                _pad0: 0,
            };
            self.emit(
                names[level],
                scene.pipelines.cluster_bvh,
                pc,
                Indirect(word),
                [
                    (&scene.instances_gpu_buf, ComputeStorageRead),
                    (input, ComputeStorageRead),
                    (candidates, ComputeStorageReadWrite),
                    (&fb.cluster_args_buf, ComputeStorageReadWrite),
                    (&fb.geom_feedback_buf, ComputeAtomicOverlap),
                    (&fb.geom_page_used_bits_buf, ComputeAtomicOverlap),
                ]
                .into_iter()
                .chain(next.map(|_| (output, ComputeStorageWrite)))
                .chain(test_hiz.then_some((&t.hiz_pyramid_buf, ComputeStorageRead)))
                .chain(deferred.then_some((&fb.bvh_deferred_buf, ComputeStorageReadWrite))),
            );
            input = output;
        }
        Ok(())
    }

    pub(super) fn occlusion(&mut self, phase: Phase) {
        let (fb, scene) = (self.fb, self.scene);
        let (t, lists) = (&scene.targets, phase.lists(fb));
        let layout = &t.hiz_layout;
        let candidates = phase.choose(&fb.cluster_candidates_buf, &fb.cluster_deferred_buf);
        let pc = ClusterOccPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.instances_gpu_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            in_candidates_bda: candidates.device_address,
            out_deferred_bda: fb.cluster_deferred_buf.device_address,
            out_vis_tri_bda: lists.triangles.device_address,
            out_soft_tri_bda: lists.soft_triangles.device_address,
            out_vis_brick_bda: fb.brick_vis_unsorted_buf.device_address,
            out_soft_brick_bda: fb.brick_soft_unsorted_buf.device_address,
            hiz_bda: t.hiz_pyramid_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            depth_buckets_bda: fb.brick_depth_buckets_buf.device_address,
            materials_bda: scene.material_table_buf.device_address,
            hiz_width: layout.mip0_width,
            hiz_height: layout.mip0_height,
            hiz_footer_offset: layout.footer_offset,
            max_vis_tri: GpuSceneCache::MAX_CLUSTERS as u32,
            max_vis_brick: GpuSceneCache::MAX_BRICK_JOBS as u32,
            pass_and_soft_cap: ((GpuSceneCache::MAX_SOFT_BRICKS as u32) << 1) | phase.bit(),
        };
        self.emit(
            phase.choose("ClusterOcclusionPass1", "ClusterOcclusionPass2_Recover"),
            scene.pipelines.cluster_occlusion,
            pc,
            Indirect(phase.choose(cluster_args::CAND_PASS1, cluster_args::CAND_PASS2)),
            [
                (&scene.instances_gpu_buf, ComputeStorageRead),
                (candidates, ComputeStorageRead),
                (&t.hiz_pyramid_buf, ComputeStorageRead),
                (lists.triangles, ComputeStorageWrite),
                (lists.soft_triangles, ComputeStorageWrite),
                (&fb.brick_vis_unsorted_buf, ComputeStorageWrite),
                (&fb.brick_soft_unsorted_buf, ComputeStorageWrite),
                (&fb.brick_depth_buckets_buf, ComputeStorageReadWrite),
                (&fb.cluster_args_buf, ComputeStorageReadWrite),
            ]
            .into_iter()
            .chain(
                (phase == Phase::Main).then_some((&fb.cluster_deferred_buf, ComputeStorageWrite)),
            ),
        );
    }
}
