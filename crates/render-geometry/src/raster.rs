//! One dynamic rendering scope per phase for traditional and mesh shader draws.
use super::*;
use engine_render_core::{GpuCommand, RdgImageId, RdgUsage, gpu_scene::DrawIndexedIndirectCmd};
use engine_rhi::{
    ClearValue, CommandBufferHandle, DynamicAttachmentDesc, DynamicRenderingPassDesc, Extent2D,
    Format, ImageLayout, ImageViewHandle, LoadOp, Offset2D, Rect2D, RenderEncoder, StoreOp,
};

struct DepthPass {
    depth_view: ImageViewHandle,
    extent: Extent2D,
    phase: Phase,
    depth_cleared: bool,
}

impl DepthPass {
    fn new(rdg: &GpuSystemGraph, dep_id: RdgImageId, extent: Extent2D, phase: Phase) -> Self {
        Self {
            depth_view: rdg.image_info(dep_id).view,
            extent,
            phase,
            depth_cleared: phase == Phase::Recovery,
        }
    }

    fn emit(
        &mut self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        images: Vec<RdgImageAccess>,
        accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
        secondary_cmds: Vec<CommandBufferHandle>,
        last_in_phase: bool,
    ) {
        let load_op = if std::mem::replace(&mut self.depth_cleared, true) {
            LoadOp::Load
        } else {
            LoadOp::Clear
        };
        // RDG can leave the indexed and mesh draws in separate rendering scopes.
        // The next Load must see their shared depth, including in Recovery.
        let store_op = if self.phase == Phase::Recovery && last_in_phase {
            StoreOp::DontCare
        } else {
            StoreOp::Store
        };
        let rendering = DynamicRenderingPassDesc {
            render_area: Rect2D {
                offset: Offset2D { x: 0, y: 0 },
                extent: self.extent,
            },
            color_attachments: vec![],
            depth_attachment: Some(DynamicAttachmentDesc {
                view: self.depth_view,
                layout: ImageLayout::DepthAttachmentOptimal,
                load_op,
                store_op,
                clear_value: ClearValue::depth_stencil(0.0, 0),
            }),
        };
        rdg.add_system(
            name,
            RdgQueue::Graphics,
            images,
            accesses,
            GpuCommand::GraphicsSecondary {
                rendering,
                secondary_cmds,
            },
            false,
        );
    }
}

impl Geometry<'_> {
    fn indexed_draws(
        &self,
        lists: &RasterLists,
        phase: Phase,
        extent: Extent2D,
    ) -> Result<Vec<CommandBufferHandle>> {
        let (fb, scene) = (self.fb, self.scene);
        let indirect_stride = std::mem::size_of::<DrawIndexedIndirectCmd>() as u32;
        let base_pc = GeometryPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            materials_bda: scene.world.material_table_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            visible_indices_bda: lists.visible.device_address,
            vis64_bda: scene.viewport.targets.vis64_buf.device_address,
            vt_table_bda: scene.world.vt.table_bda(),
            base_instance: 0,
            pass_bit: phase.bit(),
            visible_stride: 0,
            pad: 0,
        };
        let pipes = &self.pipes;
        let has_cutout_vm = scene.has_interpreted_cutout();
        let vis_none = if has_cutout_vm {
            pipes.geometry_vis
        } else {
            pipes.geometry_vis_no_vm
        };
        let vis_cull = if has_cutout_vm {
            pipes.geometry_vis_cull
        } else {
            pipes.geometry_vis_cull_no_vm
        };
        self.env.record_depth_batches_with_pipeline(
            &scene.world.draw_batches,
            Format::D32Sfloat,
            extent,
            |b| match (b.has_discard, b.two_sided) {
                (false, false) => pipes.geometry_vis_opaque_cull,
                (false, true) => pipes.geometry_vis_opaque,
                (true, false) => vis_cull,
                (true, true) => vis_none,
            },
            |rec, b| {
                let pc = GeometryPush {
                    base_instance: b.base_instance,
                    visible_stride: b.visible_stride(),
                    ..base_pc
                };
                rec.push_constants(&pc);
                rec.bind_index_buffer(b.index_buffer, 0, b.index_type);
                rec.draw_indexed_indirect(
                    lists.indirect.handle,
                    (b.batch_idx as u64) * (indirect_stride as u64),
                    1,
                    indirect_stride,
                );
            },
        )
    }

    fn cluster_draws(
        &self,
        lists: &RasterLists,
        phase: Phase,
        extent: Extent2D,
    ) -> Result<Option<CommandBufferHandle>> {
        let (fb, scene) = (self.fb, self.scene);
        if !scene.clusters_active() || !scene.supports_mesh_shader() {
            return Ok(None);
        }
        let cluster_args_buf = fb.cluster_args_buf.handle;
        let rec = self.env.begin_secondary(0, Format::D32Sfloat, extent)?;
        let mut tri_pc = ClusterMeshPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            materials_bda: scene.world.material_table_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            visible_clusters_bda: lists.triangles.device_address,
            vis64_bda: scene.viewport.targets.vis64_buf.device_address,
            vt_table_bda: scene.world.vt.table_bda(),
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: 0,
            pass_bit: phase.bit(),
        };
        let coverage_word = phase.choose(
            cluster_args::HW_COVERAGE_PASS1,
            cluster_args::HW_COVERAGE_PASS2,
        );
        let twosided_word = phase.choose(
            cluster_args::HW_TWOSIDED_PASS1,
            cluster_args::HW_TWOSIDED_PASS2,
        );
        let cluster = if self.audit {
            pipelines::AuditPipelines::get(self.env)?.cluster
        } else {
            self.pipes.cluster
        };
        let coverage_pipe = cluster.select_coverage(self.audit || scene.has_interpreted_cutout());
        for (word, pipeline) in [
            (lists.hw_tri_word, cluster.opaque),
            (twosided_word, cluster.opaque_twosided),
            (coverage_word, coverage_pipe),
        ] {
            tri_pc.count_word_idx = word + 3;
            rec.bind_graphics_pipeline(pipeline);
            rec.push_constants(&tri_pc);
            rec.draw_mesh_tasks_indirect(cluster_args_buf, u64::from(word) * 4, 1, 16);
        }

        if scene.has_voxel_bricks() {
            let brick_pipes = pipelines::BrickPipelines::get(self.env)?;
            let brk_pc = BrickMeshPush {
                camera_bda: fb.camera_buf.device_address,
                instances_bda: scene.world.instances_gpu_buf.device_address,
                skin_mats_bda: fb.skins_gpu_buf.device_address,
                visible_bricks_bda: lists.bricks.device_address,
                vis64_bda: scene.viewport.targets.vis64_buf.device_address,
                cluster_args_bda: fb.cluster_args_buf.device_address,
                // The scatter counter only includes accepted jobs. The draw counter
                // retains demand beyond capacity for overflow diagnostics.
                count_word_idx: phase.choose(
                    cluster_args::HW_BRICK_SCATTER_P1,
                    cluster_args::HW_BRICK_SCATTER_P2,
                ) + 3,
                pass_bit: phase.bit(),
            };
            rec.bind_graphics_pipeline(brick_pipes.brick_mesh);
            rec.push_constants(&brk_pc);
            rec.draw_mesh_tasks_indirect(
                cluster_args_buf,
                u64::from(lists.hw_brick_word) * 4,
                1,
                16,
            );
        }
        Ok(Some(rec.finish()?))
    }

    pub(super) fn hardware(&mut self, dep_id: RdgImageId, phase: Phase) -> Result<()> {
        let (fb, scene) = (self.fb, self.scene);
        let lists = phase.lists(fb);
        let extent = Extent2D {
            width: scene.viewport.targets.width,
            height: scene.viewport.targets.height,
        };
        let indexed_cmds = self.indexed_draws(&lists, phase, extent)?;
        let dag_cmd = self.cluster_draws(&lists, phase, extent)?;
        let mut depth = DepthPass::new(self.gpu, dep_id, extent, phase);
        let depth_image = RdgImageAccess::all(dep_id, RdgUsage::DepthAttachmentWrite);
        let base_accesses = [
            self.access(&scene.world.instances_gpu_buf, GraphicsStorageRead),
            self.access(&fb.skins_gpu_buf, GraphicsStorageRead),
            self.access(&scene.viewport.targets.vis64_buf, GraphicsAtomicOverlap),
        ];

        // Emit indexed traditional draws and NDAG mesh-shader draws as two decoupled logical RDG
        // passes using `GraphicsAtomicOverlap` on `vis64_buf`. When both are active, RDG render-pass
        // merging hoists cluster/brick input barriers ahead of the indexed pass and fuses both into
        // a single dynamic rendering scope on the GPU.
        if !indexed_cmds.is_empty() || dag_cmd.is_none() {
            let mut accesses = Vec::with_capacity(if indexed_cmds.is_empty() { 3 } else { 12 });
            accesses.extend(base_accesses);
            let mut images = vec![depth_image];
            if !indexed_cmds.is_empty() {
                accesses.extend([
                    self.access(&fb.camera_buf, GraphicsStorageRead),
                    self.access(&scene.world.mesh_table_buf, GraphicsStorageRead),
                    self.access(lists.indirect, IndirectArgsRead),
                    self.access(lists.visible, GraphicsStorageRead),
                ]);
                self.surface_reads(&mut images, &mut accesses, GraphicsStorageRead);
            }
            depth.emit(
                self.gpu,
                lists.hw_name,
                images,
                accesses,
                indexed_cmds,
                dag_cmd.is_none(),
            );
        }
        if let Some(cluster_cmd) = dag_cmd {
            let mut accesses = Vec::with_capacity(16);
            accesses.push(self.access(&fb.camera_buf, GraphicsStorageRead));
            accesses.extend(base_accesses);
            accesses.extend(scene.cluster_tables(self.gpu, GraphicsStorageRead));
            accesses.push(self.access(&fb.cluster_args_buf, IndirectAndGraphicsRead));
            let mut images = vec![depth_image];
            self.surface_reads(&mut images, &mut accesses, GraphicsStorageRead);
            if self.audit {
                accesses.push(self.access(&fb.vis_frame_buf, GraphicsStorageRead));
                accesses.push(self.access(&fb.feedback_buf, GraphicsAtomicOverlap));
            }
            accesses.push(self.access(lists.triangles, GraphicsStorageRead));
            if scene.has_voxel_bricks() {
                accesses.push(self.access(lists.bricks, GraphicsStorageRead));
            }
            depth.emit(
                self.gpu,
                phase.choose("ClusterVisPass1", "ClusterVisPass2"),
                images,
                accesses,
                vec![cluster_cmd],
                true,
            );
        }
        Ok(())
    }
    pub(super) fn software(&mut self, phase: Phase, bricks: bool) -> Result<()> {
        let (fb, scene) = (self.fb, self.scene);
        let lists = phase.lists(fb);
        let (jobs, pipeline, args, word, name) = if bricks {
            let brick_pipes = pipelines::BrickPipelines::get(self.env)?;
            (
                lists.soft_bricks,
                brick_pipes.brick_soft_rast,
                ComputeStorageReadWrite,
                lists.sw_brick_word,
                lists.soft_brick_name,
            )
        } else {
            let tri_pipe = if self.audit {
                pipelines::AuditPipelines::get(self.env)?.cluster_soft_rast_audit
            } else {
                self.pipes.cluster_soft_rast
            };
            (
                lists.soft_triangles,
                tri_pipe,
                ComputeStorageRead,
                lists.sw_tri_word,
                lists.soft_tri_name,
            )
        };
        let pc = SoftRasterPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            jobs_bda: jobs.device_address,
            vis64_bda: scene.viewport.targets.vis64_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: word + 3,
            pass_bit: phase.bit(),
        };
        let mut images = Vec::new();
        let mut buffers = Vec::with_capacity(if bricks { 8 } else { 14 });
        buffers.extend([
            self.compute_read(&fb.camera_buf),
            self.compute_read(&scene.world.instances_gpu_buf),
            self.compute_read(&fb.skins_gpu_buf),
            self.compute_read(jobs),
            self.access(&fb.cluster_args_buf, args),
            self.access(&scene.viewport.targets.vis64_buf, ComputeAtomicOverlap),
        ]);
        buffers.extend(scene.cluster_tables(self.gpu, ComputeStorageRead));
        if !bricks {
            buffers.push(self.compute_read(&scene.world.material_table_buf));
            // The foliage deformation path samples RVT even when shading uses no texture.
            scene.rvt_read_accesses(
                self.env.frame_slot(),
                self.gpu,
                &mut images,
                &mut buffers,
                ComputeStorageRead,
            );
            if self.audit {
                buffers.push(self.compute_read(&fb.vis_frame_buf));
                buffers.push(self.access(&fb.feedback_buf, ComputeAtomicOverlap));
            }
        }
        self.emit_raw(name, pipeline, pc, Indirect(word), images, buffers);
        Ok(())
    }

    pub(super) fn hiz(&mut self, phase: Phase, include_nearest: bool) {
        let (fb, scene) = (self.fb, self.scene);
        let targets = &scene.viewport.targets;
        let hiz = &targets.hiz_pyramid_buf;
        let hiz_id = self.track(hiz);
        let layout = &targets.hiz_layout;
        let mut source = (targets.width, targets.height, 0u32);
        let chunks = layout.mips.chunks(5);
        let total_chunks = chunks.len();
        for (chunk_idx, chunk) in chunks.enumerate() {
            let mut dst_offsets = [0u32; 5];
            for (dst, &(_, _, off)) in dst_offsets.iter_mut().zip(chunk) {
                *dst = off;
            }
            let (first_w, first_h, _) = chunk[0];
            let pc = HiZPush {
                hiz_bda: hiz.device_address,
                camera_bda: fb.camera_buf.device_address,
                vis64_bda: targets.vis64_buf.device_address,
                src_width: source.0,
                src_height: source.1,
                src_offset: source.2,
                footer_offset: layout.footer_offset,
                mode: u32::from(chunk_idx != 0),
                nearest_offset: if include_nearest {
                    layout.nearest_offset
                } else {
                    0
                },
                mip_count: chunk.len() as u32,
                write_footer: u32::from(chunk_idx + 1 == total_chunks),
                dst_offsets,
                _pad: 0,
            };
            let name = mip_chunk_name(phase, chunk_idx);
            let dispatch = Direct([first_w.div_ceil(16), first_h.div_ceil(16), 1]);
            let mut buffers = Vec::with_capacity(3);
            if chunk_idx == 0 {
                buffers.push(self.compute_read(&targets.vis64_buf));
                buffers.push((hiz_id, ComputeStorageWrite));
            } else {
                buffers.push((hiz_id, ComputeStorageReadWrite));
            }
            // Only the last dispatch writes the view-projection history footer.
            if pc.write_footer != 0 {
                buffers.push(self.compute_read(&fb.camera_buf));
            }
            self.emit_ids(name, self.pipes.hiz_build, pc, dispatch, buffers);
            source = *chunk.last().unwrap();
        }
        // In an empty view only the first build runs. It is still the history
        // for the next frame and must survive dead system elimination.
        self.gpu.mark_external_buffer_output(hiz_id);
    }
}

fn mip_chunk_name(phase: Phase, chunk: usize) -> &'static str {
    const MID: [&str; 4] = [
        "HiZBuildMid_Mips0_4",
        "HiZBuildMid_Mips5_9",
        "HiZBuildMid_Mips10_14",
        "HiZBuildMid_Mips15",
    ];
    const FINAL: [&str; 4] = [
        "HiZBuildFinal_Mips0_4",
        "HiZBuildFinal_Mips5_9",
        "HiZBuildFinal_Mips10_14",
        "HiZBuildFinal_Mips15",
    ];
    phase.choose(&MID, &FINAL)[chunk.min(3)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_render_core::{RdgDebugConfig, RenderImageResource};
    use engine_rhi::{CompiledPassSubmit, Extent3D, ImageAspect, ImageHandle};

    #[test]
    fn recovery_keeps_depth_between_indexed_and_cluster_draws_when_unmerged() {
        for merge in [true, false] {
            let mut graph = GpuSystemGraph::new();
            graph.set_debug_config(RdgDebugConfig {
                enable_render_pass_merge: merge,
                ..Default::default()
            });
            let extent = Extent2D {
                width: 16,
                height: 16,
            };
            let depth = graph.register_image(
                RenderImageResource {
                    image: ImageHandle::from_raw(1),
                    view: ImageViewHandle::from_raw(2),
                    format: Format::D32Sfloat,
                    aspect: ImageAspect::DEPTH,
                    extent: Extent3D {
                        width: extent.width,
                        height: extent.height,
                        depth: 1,
                    },
                    mip_levels: 1,
                    array_layers: 1,
                    sampled_slot: u32::MAX,
                    storage_slot: u32::MAX,
                },
                ImageLayout::DepthAttachmentOptimal,
            );
            let mut pass = DepthPass::new(&graph, depth, extent, Phase::Recovery);
            for (name, handle, last) in [("Indexed", 3, false), ("Cluster", 4, true)] {
                pass.emit(
                    &mut graph,
                    name,
                    vec![RdgImageAccess::all(depth, RdgUsage::DepthAttachmentWrite)],
                    vec![],
                    vec![CommandBufferHandle::from_raw(handle)],
                    last,
                );
            }
            graph.mark_external_output(depth);
            let (packet, _) = graph.compile(1, vec![]).unwrap();
            let scopes: Vec<_> = packet
                .batches
                .iter()
                .flat_map(|b| &b.passes)
                .filter_map(|p| match p {
                    CompiledPassSubmit::GraphicsSecondary {
                        rendering,
                        secondary_cmds,
                        ..
                    } => {
                        let attachment = rendering.depth_attachment.unwrap();
                        Some((
                            attachment.load_op,
                            attachment.store_op,
                            secondary_cmds.len(),
                        ))
                    }
                    _ => None,
                })
                .collect();
            if merge {
                assert_eq!(scopes, [(LoadOp::Load, StoreOp::DontCare, 2)]);
            } else {
                assert_eq!(
                    scopes,
                    [
                        (LoadOp::Load, StoreOp::Store, 1),
                        (LoadOp::Load, StoreOp::DontCare, 1),
                    ]
                );
            }
        }
    }
}
