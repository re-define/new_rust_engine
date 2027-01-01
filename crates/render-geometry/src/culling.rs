//! Traditional instance candidates, BVH queues and the cluster cut.
//! The recovery traversal has the same depth budget as the primary traversal.
use super::*;
use engine_render_core::{RdgBufferRange, gpu_scene::BvhPass};

fn recovery_feedback(id: RdgBufferId) -> [RdgBufferRange; 2] {
    use engine_render_core::layout::feedback;

    // appendDraw adds the triangle count even when invoked by the recovery pass.
    // Keep the read separate so unrelated atomic writers can overlap this pass.
    const WORD: u64 = size_of::<u32>() as u64;
    const _: () = assert!(feedback::INDEXED_TRIS == feedback::HIZ_RECOVERED + 1);
    [
        RdgBufferRange::range(
            id,
            ComputeStorageRead,
            feedback::HIZ_DEFERRED as u64 * WORD,
            WORD,
        ),
        RdgBufferRange::range(
            id,
            ComputeAtomicOverlap,
            feedback::HIZ_RECOVERED as u64 * WORD,
            2 * WORD,
        ),
    ]
}

impl Geometry<'_> {
    // Seed, BVH traversal and cluster selection all project bounds into the same view.
    fn cluster_accesses(&mut self) -> [(RdgBufferId, RdgBufferUsage); 9] {
        let (fb, scene) = (self.fb, self.scene);
        let [meshes, assemblies] = scene.cluster_tables(self.gpu, ComputeStorageRead);
        [
            self.compute_read(&fb.camera_buf),
            self.compute_read(&scene.world.instances_gpu_buf),
            meshes,
            assemblies,
            self.compute_read(&scene.world.material_table_buf),
            self.compute_read(&fb.skins_gpu_buf),
            self.compute_read(&fb.prev_models_buf),
            self.compute_read(&scene.viewport.targets.hiz_pyramid_buf),
            self.access(&fb.cluster_args_buf, ComputeStorageReadWrite),
        ]
    }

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
        let fb_id = self.track(&fb.feedback_buf);
        let cmd = DispatchSize::Groups([dispatch_span.div_ceil(64), 1, 1]).command(
            self.pipes.cull_frustum,
            &pc,
            false,
        );
        let mut ranges = Vec::with_capacity(9);
        ranges.extend([
            RdgBufferRange::whole(self.track(&fb.camera_buf), ComputeStorageRead),
            RdgBufferRange::whole(
                self.track(&scene.world.instances_gpu_buf),
                ComputeStorageRead,
            ),
            RdgBufferRange::whole(self.track(&t.hiz_pyramid_buf), ComputeStorageRead),
            RdgBufferRange::whole(self.track(&fb.draw_groups_buf), ComputeStorageRead),
            RdgBufferRange::whole(self.track(lists.indirect), ComputeStorageReadWrite),
            RdgBufferRange::whole(self.track(lists.visible), ComputeStorageWrite),
            RdgBufferRange::whole(
                deferred_occ.id,
                phase.choose(ComputeStorageWrite, ComputeStorageRead),
            ),
        ]);
        if matches!(phase, Phase::Main) {
            // Only the first phase tests instMesh(...) before appending or deferring a draw.
            ranges.push(RdgBufferRange::whole(
                self.track(&scene.world.mesh_table_buf),
                ComputeStorageRead,
            ));
            ranges.push(RdgBufferRange::whole(fb_id, ComputeAtomicOverlap));
        } else {
            ranges.extend(recovery_feedback(fb_id));
        }
        self.gpu.add_system_ranged(
            phase.choose(
                "GpuCullPass1_FrustumAndPrevHiZ",
                "GpuCullPass2_RecoverDisoccluded",
            ),
            RdgQueue::Graphics,
            vec![],
            ranges,
            cmd,
            false,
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
        let common = self.cluster_accesses();
        let mut buffers = Vec::with_capacity(common.len() + 4);
        buffers.extend(common);
        buffers.extend([
            self.compute_read(&fb.dag_indices_buf),
            (bvh_a.id, ComputeStorageWrite),
            (bvh_deferred.id, ComputeStorageWrite),
            (candidates.id, ComputeStorageWrite),
        ]);
        self.emit_ids(
            "ClusterInstancesSeedPass",
            self.pipes.cluster_instances,
            pc,
            Direct([
                pc.instance_count
                    .div_ceil(engine_render_core::layout::DAG_CELL_WIDTH * 4),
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
        let common = self.cluster_accesses();
        for level in pass.levels(
            [bvh_a, bvh_b],
            Some(bvh_deferred),
            scene.world.max_scene_bvh_depth,
        )? {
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
            let mut buffers = Vec::with_capacity(common.len() + 4);
            buffers.extend(common);
            buffers.push((level.input.id, ComputeStorageRead));
            buffers.push((candidates.id, ComputeStorageReadWrite));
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
        let cluster_deferred = self.transient(
            buf::VIS_CLUSTER_DEFERRED,
            GpuSceneCache::MAX_CLUSTERS as u64,
        )?;
        let candidates = if phase == Phase::Main {
            self.transient(
                buf::VIS_CLUSTER_CANDIDATES,
                GpuSceneCache::MAX_CLUSTERS as u64,
            )?
        } else {
            cluster_deferred
        };
        let brick_bufs = if self.scene.has_voxel_bricks() {
            Some((
                self.transient(
                    buf::VIS_BRICK_VIS_UNSORTED,
                    self.scene.hardware_brick_jobs() as u64,
                )?,
                self.transient(
                    buf::VIS_BRICK_SOFT_UNSORTED,
                    GpuSceneCache::MAX_SOFT_BRICKS as u64,
                )?,
            ))
        } else {
            None
        };
        let (fb, scene) = (self.fb, self.scene);
        let (out_vis_brick_bda, out_soft_brick_bda, depth_buckets_bda, max_vis_brick, soft_cap) =
            match brick_bufs {
                Some((hv, sw)) => (
                    hv.address,
                    sw.address,
                    fb.brick_depth_buckets_buf.device_address,
                    self.scene.hardware_brick_jobs() as u32,
                    GpuSceneCache::MAX_SOFT_BRICKS as u32,
                ),
                None => (0, 0, 0, 0, 0),
            };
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
            out_vis_brick_bda,
            out_soft_brick_bda,
            hiz_bda: t.hiz_pyramid_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            depth_buckets_bda,
            materials_bda: scene.world.material_table_buf.device_address,
            hiz_width: layout.mip0_width,
            hiz_height: layout.mip0_height,
            hiz_footer_offset: layout.footer_offset,
            max_ranges: GpuSceneCache::MAX_CLUSTERS as u32,
            max_vis_brick,
            pass_and_soft_cap: (soft_cap << 1) | phase.bit(),
        };
        let common = self.cluster_accesses();
        let mut buffers = Vec::with_capacity(common.len() + 9);
        buffers.extend(common);
        buffers.extend([
            (candidates.id, ComputeStorageRead),
            self.access(&fb.geom_feedback_buf, ComputeAtomicOverlap),
            self.access(&fb.geom_page_used_bits_buf, ComputeAtomicOverlap),
            self.access(lists.triangles, ComputeStorageWrite),
            self.access(lists.soft_triangles, ComputeStorageWrite),
        ]);
        if let Some((hv, sw)) = brick_bufs {
            buffers.push(self.access(&fb.brick_depth_buckets_buf, ComputeStorageReadWrite));
            buffers.push((hv.id, ComputeStorageWrite));
            buffers.push((sw.id, ComputeStorageWrite));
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine_render_core::{GpuCommand, layout::feedback};
    use engine_rhi::{AccessFlags, BufferHandle, CompiledPassSubmit};

    #[test]
    fn recovery_feedback_synchronizes_both_counters_before_readback() {
        let mut graph = GpuSystemGraph::new();
        let id = graph.track_buffer(BufferHandle::from_raw(1));
        let dispatch = || GpuCommand::compute(PipelineHandle::null(), &(), [1; 3]);
        graph.add_system_ranged(
            "Recover",
            RdgQueue::Graphics,
            vec![],
            recovery_feedback(id).to_vec(),
            dispatch(),
            true,
        );
        let read = |word| RdgBufferRange::range(id, ComputeStorageRead, (word * 4) as u64, 4);
        graph.add_system_ranged(
            "Readback",
            RdgQueue::Graphics,
            vec![],
            vec![
                read(feedback::HIZ_DEFERRED),
                read(feedback::HIZ_RECOVERED),
                read(feedback::INDEXED_TRIS),
                read(feedback::CACHE_MERGED),
            ],
            dispatch(),
            true,
        );
        let (packet, _) = graph.compile(1, vec![]).unwrap();
        let CompiledPassSubmit::ComputeDispatch {
            name: "Readback",
            barriers,
            ..
        } = packet.batches[0].passes.last().unwrap()
        else {
            panic!("missing feedback consumer");
        };
        let synchronized: Vec<_> = barriers
            .buffer_barriers
            .iter()
            .filter(|b| b.src_access.contains(AccessFlags::SHADER_STORAGE_WRITE))
            .map(|b| (b.offset, b.size))
            .collect();
        assert_eq!(
            synchronized,
            [
                (read(feedback::HIZ_RECOVERED).offset, 4),
                (read(feedback::INDEXED_TRIS).offset, 4),
            ]
        );
    }
}
