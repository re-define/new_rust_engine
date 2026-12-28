//! One dynamic rendering scope per phase for traditional and mesh shader draws.
use super::*;
use engine_render_core::{RdgImageAccess, RdgImageId, RdgUsage, gpu_scene::DrawIndexedIndirectCmd};
use engine_rhi::RenderEncoder;

pub(super) fn hardware(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    pipes: &pipelines::GeometryPipelines,
    dep_id: RdgImageId,
    phase: Phase,
    dag_active: bool,
) -> Result<()> {
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
    let lists = phase.lists(fb);
    let pass_name = lists.names[0];
    let clear_targets = phase == Phase::Main;
    let pass_bit = u32::from(!clear_targets);
    let cam_bda = fb.camera_buf.device_address;
    let inst_bda = scene.world.instances_gpu_buf.device_address;
    let skin_bda = fb.skins_gpu_buf.device_address;
    let mat_bda = scene.world.material_table_buf.device_address;
    let vt_table_bda = scene.world.vt.table_bda();
    let vis64_bda = scene.viewport.targets.vis64_buf.device_address;
    let visible_bda = lists.visible.device_address;
    let indirect_buf = lists.indirect.handle;
    let cluster_args_buf = fb.cluster_args_buf.handle;
    let cluster_args_bda = fb.cluster_args_buf.device_address;

    let inst_buf_id = rdg.track_buffer(scene.world.instances_gpu_buf.handle);
    let vis64_buf_id = rdg.track_buffer(scene.viewport.targets.vis64_buf.handle);
    let cluster_args_buf_id = rdg.track_buffer(cluster_args_buf);
    let extent = Extent2D {
        width: env.gpu_scene.viewport.targets.width,
        height: env.gpu_scene.viewport.targets.height,
    };
    let indirect_stride = std::mem::size_of::<DrawIndexedIndirectCmd>() as u32;
    let batches = &env.gpu_scene.world.draw_batches;
    let indexed_cmds = env.record_depth_batches_with_pipeline(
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
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                materials_bda: mat_bda,
                skin_mats_bda: skin_bda,
                visible_indices_bda: visible_bda,
                vis64_bda,
                vt_table_bda,
                base_instance: b.base_instance,
                pass_bit,
                visible_stride: b.visible_stride(),
                pad: 0,
            };
            rec.push_constants(&pc);
            rec.bind_index_buffer(b.index_buffer, 0, b.index_type);
            rec.draw_indexed_indirect(
                indirect_buf,
                (b.batch_idx as u64) * (indirect_stride as u64),
                1,
                indirect_stride,
            );
        },
    )?;

    let dag_cmd = if dag_active && env.gpu_scene.supports_mesh_shader() {
        let [tri_word, brick_word] = lists.hw_words;
        let rec = env.begin_secondary(0, Format::D32Sfloat, extent)?;
        let mut tri_pc = ClusterMeshPush {
            camera_bda: cam_bda,
            instances_bda: inst_bda,
            materials_bda: mat_bda,
            skin_mats_bda: skin_bda,
            visible_clusters_bda: lists.triangles.device_address,
            vis64_bda,
            vt_table_bda,
            cluster_args_bda,
            count_word_idx: tri_word + 3,
            pass_bit,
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
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                visible_bricks_bda: lists.bricks.device_address,
                vis64_bda,
                cluster_args_bda,
                count_word_idx: brick_word + 3,
                pass_bit,
            };
            rec.bind_graphics_pipeline(brick_pipes.brick_mesh);
            rec.push_constants(&brk_pc);
            rec.draw_mesh_tasks_indirect(cluster_args_buf, u64::from(brick_word) * 4, 1, 16);
        }
        Some(rec.finish()?)
    } else {
        None
    };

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

    let mut depth_cleared = !clear_targets;

    // Emit indexed traditional draws and NDAG mesh-shader draws as two decoupled logical RDG
    // passes using `GraphicsAtomicOverlap` on `vis64_buf`. When both are active, RDG's upgraded
    // `MergeRenderPasses` automatically hoists the cluster/brick input barriers ahead of the
    // indexed pass and fuses both back into a SINGLE `vkCmdBeginRendering` on the GPU!
    if !indexed_cmds.is_empty() || dag_cmd.is_none() {
        let mut indexed_accesses = vec![
            (inst_buf_id, RdgBufferUsage::GraphicsStorageRead),
            (
                rdg.track_buffer(fb.skins_gpu_buf.handle),
                RdgBufferUsage::GraphicsStorageRead,
            ),
            (vis64_buf_id, RdgBufferUsage::GraphicsAtomicOverlap),
        ];
        if !batches.is_empty() {
            indexed_accesses.push((
                rdg.track_buffer(indirect_buf),
                RdgBufferUsage::IndirectArgsRead,
            ));
            indexed_accesses.push((
                rdg.track_buffer(lists.visible.handle),
                RdgBufferUsage::GraphicsStorageRead,
            ));
        }
        let mut indexed_images = vec![RdgImageAccess::all(dep_id, RdgUsage::DepthAttachmentWrite)];
        scene.rvt_read_accesses(
            env.frame_slot(),
            rdg,
            &mut indexed_images,
            &mut indexed_accesses,
            RdgBufferUsage::GraphicsStorageRead,
        );
        let load_op = if depth_cleared {
            LoadOp::Load
        } else {
            depth_cleared = true;
            LoadOp::Clear
        };
        rdg.add_system(
            pass_name,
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
            (inst_buf_id, RdgBufferUsage::GraphicsStorageRead),
            (
                rdg.track_buffer(fb.skins_gpu_buf.handle),
                RdgBufferUsage::GraphicsStorageRead,
            ),
            (vis64_buf_id, RdgBufferUsage::GraphicsAtomicOverlap),
            (cluster_args_buf_id, RdgBufferUsage::IndirectAndGraphicsRead),
        ];
        scene.material_reads(rdg, &mut dag_accesses);
        let mut dag_images = vec![RdgImageAccess::all(dep_id, RdgUsage::DepthAttachmentWrite)];
        scene.rvt_read_accesses(
            env.frame_slot(),
            rdg,
            &mut dag_images,
            &mut dag_accesses,
            RdgBufferUsage::GraphicsStorageRead,
        );
        if env.config.geometry.raster_audit {
            dag_accesses.push((
                rdg.track_buffer(fb.feedback_buf.handle),
                RdgBufferUsage::GraphicsStorageReadWrite,
            ));
        }
        dag_accesses.push((
            rdg.track_buffer(lists.triangles.handle),
            RdgBufferUsage::GraphicsStorageRead,
        ));
        if scene.has_voxel_bricks() {
            dag_accesses.push((
                rdg.track_buffer(lists.bricks.handle),
                RdgBufferUsage::GraphicsStorageRead,
            ));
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
        self.emit(
            lists.names[1 + i],
            pipeline,
            pc,
            Indirect(word),
            [
                (
                    BufferRef::from(&scene.world.instances_gpu_buf),
                    ComputeStorageRead,
                ),
                (BufferRef::from(&fb.skins_gpu_buf), ComputeStorageRead),
                (jobs, ComputeStorageRead),
                (BufferRef::from(&fb.cluster_args_buf), args),
                (
                    BufferRef::from(&scene.viewport.targets.vis64_buf),
                    ComputeAtomicOverlap,
                ),
            ]
            .into_iter()
            .chain((!bricks).then_some((
                BufferRef::from(&scene.world.material_table_buf),
                ComputeStorageRead,
            )))
            .chain((self.audit && !bricks).then_some((
                BufferRef::from(&fb.feedback_buf),
                ComputeAtomicOverlap,
            ))),
        );
        Ok(())
    }

    pub(super) fn hiz(&mut self, phase: Phase, include_nearest: bool) {
        let targets = &self.scene.viewport.targets;
        let hiz = &targets.hiz_pyramid_buf;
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
            if start == 0 {
                self.emit(
                    name,
                    self.pipes.hiz_build,
                    pc,
                    dispatch,
                    [
                        (&targets.vis64_buf, ComputeStorageRead),
                        (hiz, ComputeStorageWrite),
                    ],
                );
            } else {
                self.emit(
                    name,
                    self.pipes.hiz_build,
                    pc,
                    dispatch,
                    [(hiz, ComputeStorageReadWrite)],
                );
            }
            source = layout.mips[end - 1];
            start = end;
            chunk_idx += 1;
        }
        // In an empty view only the first build runs. It is still the history
        // for the next frame and must survive dead system elimination.
        let id = self.gpu.track_buffer(hiz.handle);
        self.gpu.mark_external_buffer_output(id);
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
