//! Traditional instance candidates, BVH queues and the cluster cut.
//! The recovery traversal has the same depth budget as the primary traversal.
use super::*;
use engine_render_core::gpu_scene::BvhPass;

impl Geometry<'_> {
    pub(super) fn instances(&mut self, phase: Phase) -> Result<()> {
        let deferred_occ =
            self.transient(buf::VIS_DEFERRED_OCC, GpuSceneCache::MAX_INSTANCES as u64)?;
        let (fb, scene) = (self.fb, self.scene);
        let (t, lists) = (&scene.viewport.targets, phase.lists(fb));
        let layout = &t.hiz_layout;
        let dispatch_span = scene.active_dispatch_span();
        let pc = CullPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            indirect_main_bda: lists.indirect.device_address,
            draw_groups_bda: fb.draw_groups_buf.device_address,
            visible_main_bda: lists.visible.device_address,
            hiz_bda: t.hiz_pyramid_buf.device_address,
            deferred_occ_bda: deferred_occ.address,
            stats_bda: fb.feedback_buf.device_address,
            dyn_count: scene.world.active_dyn_span,
            hiz_width: layout.mip0_width,
            hiz_height: layout.mip0_height,
            hiz_footer_offset: layout.footer_offset,
            pass_mode: phase.bit(),
            static_low: scene.world.active_static_low,
        };
        let buffers = vec![
            (
                self.gpu.track_buffer(scene.world.instances_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(t.hiz_pyramid_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.draw_groups_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(lists.indirect.handle),
                ComputeStorageReadWrite,
            ),
            (
                self.gpu.track_buffer(lists.visible.handle),
                ComputeStorageWrite,
            ),
            (
                deferred_occ.id,
                phase.choose(ComputeStorageWrite, ComputeStorageRead),
            ),
            (
                self.gpu.track_buffer(fb.feedback_buf.handle),
                ComputeStorageReadWrite,
            ),
        ];
        self.emit_ids(
            phase.choose(
                "GpuCullPass1_FrustumAndPrevHiZ",
                "GpuCullPass2_RecoverDisoccluded",
            ),
            self.pipes.cull_frustum,
            pc,
            Direct([dispatch_span.div_ceil(64), 1, 1]),
            buffers,
        );
        Ok(())
    }

    pub(super) fn seed(&mut self) -> Result<()> {
        let bvh_a = self.transient(buf::VIS_BVH_NODES_A, GpuSceneCache::MAX_BVH_QUEUE as u64)?;
        let bvh_deferred =
            self.transient(buf::VIS_BVH_DEFERRED, GpuSceneCache::MAX_BVH_QUEUE as u64)?;
        let candidates = self.transient(
            buf::VIS_CLUSTER_CANDIDATES,
            GpuSceneCache::MAX_CLUSTERS as u64,
        )?;
        let (fb, scene) = (self.fb, self.scene);
        let t = &scene.viewport.targets;
        let layout = &t.hiz_layout;
        let pc = ClusterInstPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            bvh_nodes_0_bda: bvh_a.address,
            out_candidates_bda: candidates.address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            dag_indices_bda: fb.dag_indices_buf.device_address,
            deferred_bda: bvh_deferred.address,
            hiz_bda: t.hiz_pyramid_buf.device_address,
            instance_count: scene.world.active_dag_instance_count,
            max_bvh_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
            max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
            hiz_width: layout.mip0_width,
            hiz_height: layout.mip0_height,
            hiz_footer_offset: layout.footer_offset,
        };
        let buffers = vec![
            (
                self.gpu.track_buffer(scene.world.instances_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.world.material_table_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.dag_indices_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.skins_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.prev_models_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(t.hiz_pyramid_buf.handle),
                ComputeStorageRead,
            ),
            (bvh_a.id, ComputeStorageWrite),
            (bvh_deferred.id, ComputeStorageWrite),
            (candidates.id, ComputeStorageWrite),
            (
                self.gpu.track_buffer(fb.cluster_args_buf.handle),
                ComputeStorageReadWrite,
            ),
        ];
        self.emit_ids(
            "ClusterInstancesSeedPass",
            self.pipes.cluster_instances,
            pc,
            Direct([
                pc.instance_count
                    .div_ceil(engine_render_core::layout::DAG_CELL_WIDTH),
                1,
                1,
            ]),
            buffers,
        );
        Ok(())
    }

    pub(super) fn traverse(&mut self, phase: Phase) -> Result<()> {
        let bvh_a = self.transient(buf::VIS_BVH_NODES_A, GpuSceneCache::MAX_BVH_QUEUE as u64)?;
        let bvh_b = self.transient(buf::VIS_BVH_NODES_B, GpuSceneCache::MAX_BVH_QUEUE as u64)?;
        let bvh_deferred =
            self.transient(buf::VIS_BVH_DEFERRED, GpuSceneCache::MAX_BVH_QUEUE as u64)?;
        let candidates = self.transient(
            phase.choose(buf::VIS_CLUSTER_CANDIDATES, buf::VIS_CLUSTER_DEFERRED),
            GpuSceneCache::MAX_CLUSTERS as u64,
        )?;
        let (fb, scene) = (self.fb, self.scene);
        let t = &scene.viewport.targets;
        let layout = &t.hiz_layout;
        let pass = phase.choose(BvhPass::Main, BvhPass::Recovery);
        let deferred = phase == Phase::Main;
        for level in pass.levels([bvh_a, bvh_b], Some(bvh_deferred), scene.world.max_scene_bvh_depth)? {
            let pc = ClusterBvhPush {
                camera_bda: fb.camera_buf.device_address,
                instances_bda: scene.world.instances_gpu_buf.device_address,
                skin_mats_bda: fb.skins_gpu_buf.device_address,
                in_nodes_bda: level.input.address,
                out_nodes_bda: level.output.map_or(0, |out| out.address),
                out_candidates_bda: candidates.address,
                cluster_args_bda: fb.cluster_args_buf.device_address,
                hiz_bda: t.hiz_pyramid_buf.device_address,
                deferred_nodes_bda: if deferred { bvh_deferred.address } else { 0 },
                in_args_word: level.in_word,
                out_args_word: level.out_word,
                max_out_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
                max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
                hiz_width: layout.mip0_width,
                hiz_height: layout.mip0_height,
                hiz_footer_offset: layout.footer_offset,
                pass_mode: phase.bit(),
            };
            let mut buffers = vec![
                (
                    self.gpu.track_buffer(scene.world.instances_gpu_buf.handle),
                    ComputeStorageRead,
                ),
                (level.input.id, ComputeStorageRead),
                (candidates.id, ComputeStorageReadWrite),
                (
                    self.gpu.track_buffer(fb.cluster_args_buf.handle),
                    ComputeStorageReadWrite,
                ),
                (
                    self.gpu.track_buffer(t.hiz_pyramid_buf.handle),
                    ComputeStorageRead,
                ),
                (
                    self.gpu.track_buffer(fb.skins_gpu_buf.handle),
                    ComputeStorageRead,
                ),
                (
                    self.gpu.track_buffer(fb.prev_models_buf.handle),
                    ComputeStorageRead,
                ),
                (
                    self.gpu.track_buffer(scene.world.material_table_buf.handle),
                    ComputeStorageRead,
                ),
            ];
            if let Some(out) = level.output {
                buffers.push((out.id, ComputeStorageWrite));
            }
            if deferred {
                buffers.push((bvh_deferred.id, ComputeStorageReadWrite));
            }
            self.emit_ids(
                level.name,
                self.pipes.cluster_bvh,
                pc,
                Indirect(level.in_word),
                buffers,
            );
        }
        Ok(())
    }

    pub(super) fn occlusion(&mut self, phase: Phase) -> Result<()> {
        let cluster_deferred =
            self.transient(buf::VIS_CLUSTER_DEFERRED, GpuSceneCache::MAX_CLUSTERS as u64)?;
        let candidates = if phase == Phase::Main {
            self.transient(
                buf::VIS_CLUSTER_CANDIDATES,
                GpuSceneCache::MAX_CLUSTERS as u64,
            )?
        } else {
            cluster_deferred
        };
        let has_voxels = self.scene.has_voxel_bricks();
        let (brick_vis_id, brick_vis_bda, brick_soft_id, brick_soft_bda, max_vis_brick, soft_cap) =
            if has_voxels {
                let hv = self.transient(
                    buf::VIS_BRICK_VIS_UNSORTED,
                    GpuSceneCache::MAX_BRICK_JOBS as u64,
                )?;
                let sw = self.transient(
                    buf::VIS_BRICK_SOFT_UNSORTED,
                    GpuSceneCache::MAX_SOFT_BRICKS as u64,
                )?;
                (
                    hv.id,
                    hv.address,
                    sw.id,
                    sw.address,
                    GpuSceneCache::MAX_BRICK_JOBS as u32,
                    GpuSceneCache::MAX_SOFT_BRICKS as u32,
                )
            } else {
                let dummy = &self.fb.brick_vis_pass1_buf;
                let id = self.gpu.track_buffer(dummy.handle);
                (id, dummy.device_address, id, dummy.device_address, 0, 0)
            };

        let (fb, scene) = (self.fb, self.scene);
        let (t, lists) = (&scene.viewport.targets, phase.lists(fb));
        let layout = &t.hiz_layout;
        let pc = ClusterOccPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            in_candidates_bda: candidates.address,
            out_deferred_bda: cluster_deferred.address,
            out_vis_tri_bda: lists.triangles.device_address,
            out_soft_tri_bda: lists.soft_triangles.device_address,
            out_vis_brick_bda: brick_vis_bda,
            out_soft_brick_bda: brick_soft_bda,
            hiz_bda: t.hiz_pyramid_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            depth_buckets_bda: fb.brick_depth_buckets_buf.device_address,
            materials_bda: scene.world.material_table_buf.device_address,
            hiz_width: layout.mip0_width,
            hiz_height: layout.mip0_height,
            hiz_footer_offset: layout.footer_offset,
            max_ranges: GpuSceneCache::MAX_CLUSTERS as u32,
            max_vis_brick,
            pass_and_soft_cap: (soft_cap << 1) | phase.bit(),
        };
        let mut buffers = vec![
            (
                self.gpu.track_buffer(scene.world.instances_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (candidates.id, ComputeStorageRead),
            (
                self.gpu.track_buffer(fb.geom_feedback_buf.handle),
                ComputeAtomicOverlap,
            ),
            (
                self.gpu.track_buffer(fb.geom_page_used_bits_buf.handle),
                ComputeAtomicOverlap,
            ),
            (
                self.gpu.track_buffer(fb.skins_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.prev_models_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.world.material_table_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(t.hiz_pyramid_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(lists.triangles.handle),
                ComputeStorageWrite,
            ),
            (
                self.gpu.track_buffer(lists.soft_triangles.handle),
                ComputeStorageWrite,
            ),
            (
                self.gpu.track_buffer(fb.brick_depth_buckets_buf.handle),
                ComputeStorageReadWrite,
            ),
            (
                self.gpu.track_buffer(fb.cluster_args_buf.handle),
                ComputeStorageReadWrite,
            ),
        ];
        if has_voxels {
            buffers.push((brick_vis_id, ComputeStorageWrite));
            buffers.push((brick_soft_id, ComputeStorageWrite));
        }
        if phase == Phase::Main {
            buffers.push((cluster_deferred.id, ComputeStorageWrite));
        }
        self.emit_ids(
            phase.choose("ClusterOcclusionPass1", "ClusterOcclusionPass2_Recover"),
            self.pipes.cluster_occlusion,
            pc,
            Indirect(phase.choose(cluster_args::CAND_PASS1, cluster_args::CAND_PASS2)),
            buffers,
        );
        Ok(())
    }
}
