//! One dynamic rendering scope per phase for traditional and mesh shader draws.
use super::*;
use engine_render_core::{RdgImageAccess, RdgImageId, RdgUsage, gpu_scene::DrawIndexedIndirectCmd};
use engine_rhi::{CommandBufferHandle, RenderEncoder};

fn indexed_draws(
    env: &RenderContext,
    pipes: &pipelines::GeometryPipelines,
    lists: &RasterLists,
    phase: Phase,
    extent: Extent2D,
) -> Result<Vec<CommandBufferHandle>> {
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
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
    let batches = &scene.world.draw_batches;
    env.record_depth_batches_with_pipeline(
        batches,
        Format::D32Sfloat,
        extent,
        |b| match (b.has_discard, b.two_sided) {
            (false, false) => pipes.geometry_vis_opaque_cull,
            (false, true) => pipes.geometry_vis_opaque,
            (true, false) => pipes.geometry_vis_cull,
            (true, true) => pipes.geometry_vis,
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
    env: &RenderContext,
    pipes: &pipelines::GeometryPipelines,
    lists: &RasterLists,
    phase: Phase,
    extent: Extent2D,
) -> Result<Option<CommandBufferHandle>> {
    let scene = env.gpu_scene;
    if !scene.clusters_active() || !scene.supports_mesh_shader() {
        return Ok(None);
    }
    let fb = env.frame_buffers();
    let cluster_args_buf = fb.cluster_args_buf.handle;
    let [tri_word, brick_word] = lists.hw_words;
    let rec = env.begin_secondary(0, Format::D32Sfloat, extent)?;
    let mut tri_pc = ClusterMeshPush {
        camera_bda: fb.camera_buf.device_address,
        instances_bda: scene.world.instances_gpu_buf.device_address,
        materials_bda: scene.world.material_table_buf.device_address,
        skin_mats_bda: fb.skins_gpu_buf.device_address,
        visible_clusters_bda: lists.triangles.device_address,
        vis64_bda: scene.viewport.targets.vis64_buf.device_address,
        vt_table_bda: scene.world.vt.table_bda(),
        cluster_args_bda: fb.cluster_args_buf.device_address,
        count_word_idx: tri_word + 3,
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
    let (opaque, opaque_twosided, coverage) = if env.config.geometry.raster_audit {
        let audit = pipelines::AuditPipelines::get(env)?;
        (
            audit.cluster_opaque_audit,
            audit.cluster_opaque_twosided_audit,
            audit.cluster_mesh_audit,
        )
    } else {
        (
            pipes.cluster_opaque,
            pipes.cluster_opaque_twosided,
            pipes.cluster_mesh,
        )
    };
    for (word, pipeline) in [
        (tri_word, opaque),
        (twosided_word, opaque_twosided),
        (coverage_word, coverage),
    ] {
        tri_pc.count_word_idx = word + 3;
        rec.bind_graphics_pipeline(pipeline);
        rec.push_constants(&tri_pc);
        rec.draw_mesh_tasks_indirect(cluster_args_buf, u64::from(word) * 4, 1, 16);
    }

    if scene.has_voxel_bricks() {
        let brick_pipes = pipelines::BrickPipelines::get(env)?;
        let brk_pc = BrickMeshPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            visible_bricks_bda: lists.bricks.device_address,
            vis64_bda: scene.viewport.targets.vis64_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: brick_word + 3,
            pass_bit: phase.bit(),
        };
        rec.bind_graphics_pipeline(brick_pipes.brick_mesh);
        rec.push_constants(&brk_pc);
        rec.draw_mesh_tasks_indirect(cluster_args_buf, u64::from(brick_word) * 4, 1, 16);
    }
    Ok(Some(rec.finish()?))
}

pub(super) fn hardware(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    pipes: &pipelines::GeometryPipelines,
    dep_id: RdgImageId,
    phase: Phase,
) -> Result<()> {
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
    let lists = phase.lists(fb);
    let extent = Extent2D {
        width: scene.viewport.targets.width,
        height: scene.viewport.targets.height,
    };
    let indexed_cmds = indexed_draws(env, pipes, &lists, phase, extent)?;
    let dag_cmd = cluster_draws(env, pipes, &lists, phase, extent)?;
    let inst_buf_id = rdg.track_buffer(scene.world.instances_gpu_buf.handle);
    let skin_buf_id = rdg.track_buffer(fb.skins_gpu_buf.handle);
    let camera = (rdg.track_buffer(fb.camera_buf.handle), GraphicsStorageRead);
    let vis64_buf_id = rdg.track_buffer(scene.viewport.targets.vis64_buf.handle);
    let depth_view = rdg.image_info(dep_id).view;
    let clear_depth_rev_z = ClearValue::depth_stencil(0.0, 0);
    // Pass 2 (`Recovery`) is the final consumer of `Depth_ReverseZ`: discard ROP write-back!
    let depth_store_op = if phase == Phase::Recovery {
        StoreOp::DontCare
    } else {
        StoreOp::Store
    };
    let make_rendering = |load_op: LoadOp| DynamicRenderingPassDesc {
        render_area: Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent,
        },
        color_attachments: vec![],
        depth_attachment: Some(DynamicAttachmentDesc {
            view: depth_view,
            layout: ImageLayout::DepthAttachmentOptimal,
            load_op,
            store_op: depth_store_op,
            clear_value: clear_depth_rev_z,
        }),
    };

    let mut depth_cleared = phase == Phase::Recovery;

    // Emit indexed traditional draws and NDAG mesh-shader draws as two decoupled logical RDG
    // passes using `GraphicsAtomicOverlap` on `vis64_buf`. When both are active, RDG's upgraded
    // `MergeRenderPasses` automatically hoists the cluster/brick input barriers ahead of the
    // indexed pass and fuses both back into a SINGLE `vkCmdBeginRendering` on the GPU!
    if !indexed_cmds.is_empty() || dag_cmd.is_none() {
        let mut indexed_accesses = vec![
            (inst_buf_id, GraphicsStorageRead),
            (skin_buf_id, GraphicsStorageRead),
            (vis64_buf_id, GraphicsAtomicOverlap),
        ];
        let mut indexed_images = vec![RdgImageAccess::all(dep_id, RdgUsage::DepthAttachmentWrite)];
        if !indexed_cmds.is_empty() {
            indexed_accesses.push(camera);
            indexed_accesses.push((rdg.track_buffer(lists.indirect.handle), IndirectArgsRead));
            indexed_accesses.push((rdg.track_buffer(lists.visible.handle), GraphicsStorageRead));
            scene.material_reads(rdg, &mut indexed_accesses);
            scene.rvt_read_accesses(
                env.frame_slot(),
                rdg,
                &mut indexed_images,
                &mut indexed_accesses,
                GraphicsStorageRead,
            );
        }
        let load_op = if depth_cleared {
            LoadOp::Load
        } else {
            depth_cleared = true;
            LoadOp::Clear
        };
        rdg.add_system(
            lists.names[0],
            RdgQueue::Graphics,
            indexed_images,
            indexed_accesses,
            GpuCommand::GraphicsSecondary {
                rendering: make_rendering(load_op),
                secondary_cmds: indexed_cmds,
            },
            false,
        );
    }

    if let Some(cluster_cmd) = dag_cmd {
        let mut dag_accesses = vec![
            camera,
            (inst_buf_id, GraphicsStorageRead),
            (skin_buf_id, GraphicsStorageRead),
            (vis64_buf_id, GraphicsAtomicOverlap),
            (
                rdg.track_buffer(fb.cluster_args_buf.handle),
                IndirectAndGraphicsRead,
            ),
        ];
        scene.material_reads(rdg, &mut dag_accesses);
        let mut dag_images = vec![RdgImageAccess::all(dep_id, RdgUsage::DepthAttachmentWrite)];
        scene.rvt_read_accesses(
            env.frame_slot(),
            rdg,
            &mut dag_images,
            &mut dag_accesses,
            GraphicsStorageRead,
        );
        if env.config.geometry.raster_audit {
            dag_accesses.push((
                rdg.track_buffer(fb.vis_frame_buf.handle),
                GraphicsStorageRead,
            ));
            dag_accesses.push((
                rdg.track_buffer(fb.feedback_buf.handle),
                GraphicsStorageReadWrite,
            ));
        }
        dag_accesses.push((
            rdg.track_buffer(lists.triangles.handle),
            GraphicsStorageRead,
        ));
        if scene.has_voxel_bricks() {
            dag_accesses.push((rdg.track_buffer(lists.bricks.handle), GraphicsStorageRead));
        }
        let load_op = if depth_cleared {
            LoadOp::Load
        } else {
            LoadOp::Clear
        };
        let cluster_name = phase.choose("ClusterVisPass1", "ClusterVisPass2");
        rdg.add_system(
            cluster_name,
            RdgQueue::Graphics,
            dag_images,
            dag_accesses,
            GpuCommand::GraphicsSecondary {
                rendering: make_rendering(load_op),
                secondary_cmds: vec![cluster_cmd],
            },
            false,
        );
    }
    Ok(())
}

impl Geometry<'_> {
    pub(super) fn software(&mut self, phase: Phase, bricks: bool) -> Result<()> {
        let (fb, scene) = (self.fb, self.scene);
        let lists = phase.lists(fb);
        let (jobs, pipeline, args) = if bricks {
            let brick_pipes = pipelines::BrickPipelines::get(self.env)?;
            (
                lists.soft_bricks,
                brick_pipes.brick_soft_rast,
                ComputeStorageReadWrite,
            )
        } else {
            let tri_pipe = if self.audit {
                pipelines::AuditPipelines::get(self.env)?.cluster_soft_rast_audit
            } else {
                self.pipes.cluster_soft_rast
            };
            (lists.soft_triangles, tri_pipe, ComputeStorageRead)
        };
        let i = usize::from(bricks);
        let word = lists.sw_words[i];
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
        let mut buffers = vec![
            self.compute_camera_read(),
            (
                self.gpu.track_buffer(scene.world.instances_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.skins_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (self.gpu.track_buffer(jobs.handle), ComputeStorageRead),
            (self.gpu.track_buffer(fb.cluster_args_buf.handle), args),
            (
                self.gpu
                    .track_buffer(scene.viewport.targets.vis64_buf.handle),
                ComputeAtomicOverlap,
            ),
        ];
        if !bricks {
            buffers.push((
                self.gpu.track_buffer(scene.world.material_table_buf.handle),
                ComputeStorageRead,
            ));
            // The foliage deformation path samples RVT even when shading uses no texture.
            scene.rvt_read_accesses(
                self.env.frame_slot(),
                self.gpu,
                &mut images,
                &mut buffers,
                ComputeStorageRead,
            );
            if self.audit {
                buffers.push((
                    self.gpu.track_buffer(fb.vis_frame_buf.handle),
                    ComputeStorageRead,
                ));
                buffers.push((
                    self.gpu.track_buffer(fb.feedback_buf.handle),
                    ComputeAtomicOverlap,
                ));
            }
        }
        self.emit_raw(
            lists.names[1 + i],
            pipeline,
            pc,
            Indirect(word),
            images,
            buffers,
        );
        Ok(())
    }

    pub(super) fn hiz(&mut self, phase: Phase, include_nearest: bool) {
        let targets = &self.scene.viewport.targets;
        let hiz = &targets.hiz_pyramid_buf;
        let hiz_id = self.gpu.track_buffer(hiz.handle);
        let layout = &targets.hiz_layout;
        let mut source = (targets.width, targets.height, 0u32);
        let total_mips = layout.mips.len();
        let mut start = 0usize;
        let mut chunk_idx = 0usize;
        while start < total_mips {
            let end = (start + 5).min(total_mips);
            let mip_count = (end - start) as u32;
            let mut dst_offsets = [0u32; 5];
            for (i, &(_, _, off)) in layout.mips[start..end].iter().enumerate() {
                dst_offsets[i] = off;
            }
            let (first_w, first_h, _) = layout.mips[start];
            let pc = HiZPush {
                hiz_bda: hiz.device_address,
                camera_bda: self.fb.camera_buf.device_address,
                vis64_bda: targets.vis64_buf.device_address,
                src_width: source.0,
                src_height: source.1,
                src_offset: source.2,
                footer_offset: layout.footer_offset,
                mode: u32::from(start != 0),
                nearest_offset: if include_nearest {
                    layout.nearest_offset
                } else {
                    0
                },
                mip_count,
                write_footer: u32::from(end == total_mips),
                dst_offsets,
                _pad: 0,
            };
            let name = mip_chunk_name(phase, chunk_idx);
            let dispatch = Direct([first_w.div_ceil(16), first_h.div_ceil(16), 1]);
            let mut buffers = Vec::with_capacity(3);
            if start == 0 {
                buffers.push((
                    self.gpu.track_buffer(targets.vis64_buf.handle),
                    ComputeStorageRead,
                ));
                buffers.push((hiz_id, ComputeStorageWrite));
            } else {
                buffers.push((hiz_id, ComputeStorageReadWrite));
            }
            // Only the last dispatch writes the view-projection history footer.
            if pc.write_footer != 0 {
                buffers.push(self.compute_camera_read());
            }
            self.emit_ids(name, self.pipes.hiz_build, pc, dispatch, buffers);
            source = layout.mips[end - 1];
            start = end;
            chunk_idx += 1;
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
