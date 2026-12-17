//! One dynamic rendering scope per phase for traditional and mesh shader draws.
use super::*;
use engine_render_core::{RdgImageAccess, RdgImageId, RdgUsage, gpu_scene::DrawIndexedIndirectCmd};
use engine_rhi_vulkan::{DynamicAttachmentDesc, DynamicRenderingPassDesc};

pub(super) fn hardware(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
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
    let inst_bda = scene.instances_gpu_buf.device_address;
    let skin_bda = fb.skins_gpu_buf.device_address;
    let mat_bda = scene.material_table_buf.device_address;
    let vt_table_bda = scene.vt.table_bda();
    let vis64_bda = scene.targets.vis64_buf.device_address;
    let visible_bda = lists.visible.device_address;
    let indirect_buf = lists.indirect.handle;
    let cluster_args_buf = fb.cluster_args_buf.handle;
    let cluster_args_bda = fb.cluster_args_buf.device_address;

    let inst_buf_id = rdg.track_buffer(scene.instances_gpu_buf.handle);
    let vis64_buf_id = rdg.track_buffer(scene.targets.vis64_buf.handle);
    let cluster_args_buf_id = rdg.track_buffer(cluster_args_buf);
    let mut buffer_accesses = vec![
        (inst_buf_id, RdgBufferUsage::GraphicsStorageRead),
        (vis64_buf_id, RdgBufferUsage::GraphicsStorageReadWrite),
    ];
    if !scene.draw_batches.is_empty() {
        buffer_accesses.push((
            rdg.track_buffer(indirect_buf),
            RdgBufferUsage::IndirectArgsRead,
        ));
        buffer_accesses.push((
            rdg.track_buffer(lists.visible.handle),
            RdgBufferUsage::GraphicsStorageRead,
        ));
    }
    if dag_active {
        buffer_accesses.push((cluster_args_buf_id, RdgBufferUsage::IndirectAndGraphicsRead));
        if env.config.geometry.raster_audit {
            buffer_accesses.push((
                rdg.track_buffer(fb.feedback_buf.handle),
                RdgBufferUsage::GraphicsStorageReadWrite,
            ));
        }
        for buf in [lists.triangles, lists.bricks] {
            buffer_accesses.push((
                rdg.track_buffer(buf.handle),
                RdgBufferUsage::GraphicsStorageRead,
            ));
        }
    }
    let extent = vk::Extent2D {
        width: env.gpu_scene.targets.width,
        height: env.gpu_scene.targets.height,
    };
    let indirect_stride = std::mem::size_of::<DrawIndexedIndirectCmd>() as u32;
    let batches = &env.gpu_scene.draw_batches;
    let mut secondary_cmds = env.record_depth_batches(
        batches,
        vk::Format::D32_SFLOAT,
        extent,
        env.gpu_scene.pipelines.geometry_vis,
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

    if dag_active && let Some(mesh_fn) = env.gpu_scene.device.mesh_shader_fn.as_ref() {
        let [tri_word, brick_word] = lists.hw_words;
        let rec = env.begin_secondary(0, vk::Format::D32_SFLOAT, extent)?;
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
        let p = &scene.pipelines;
        let (opaque, coverage) = if env.config.geometry.raster_audit {
            (p.cluster_opaque_audit, p.cluster_mesh_audit)
        } else {
            (p.cluster_opaque, p.cluster_mesh)
        };
        for (word, pipeline) in [(tri_word, opaque), (coverage_word, coverage)] {
            tri_pc.count_word_idx = word + 3;
            rec.bind_graphics_pipeline(pipeline);
            rec.push_constants(&tri_pc);
            rec.draw_mesh_tasks_indirect_ext(mesh_fn, cluster_args_buf, u64::from(word) * 4, 1, 16);
        }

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
        rec.bind_graphics_pipeline(env.gpu_scene.pipelines.brick_mesh);
        rec.push_constants(&brk_pc);
        rec.draw_mesh_tasks_indirect_ext(
            mesh_fn,
            cluster_args_buf,
            u64::from(brick_word) * 4,
            1,
            16,
        );

        secondary_cmds.push(rec.finish()?);
    }

    let load_op = if clear_targets {
        vk::AttachmentLoadOp::CLEAR
    } else {
        vk::AttachmentLoadOp::LOAD
    };
    let clear_depth_rev_z = vk::ClearValue {
        depth_stencil: vk::ClearDepthStencilValue {
            depth: 0.0,
            stencil: 0,
        },
    };

    let rendering = DynamicRenderingPassDesc {
        render_area: vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent,
        },
        color_attachments: vec![],
        depth_attachment: Some(DynamicAttachmentDesc {
            view: rdg.image_info(dep_id).view,
            layout: vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL,
            load_op,
            store_op: vk::AttachmentStoreOp::STORE,
            clear_value: clear_depth_rev_z,
        }),
    };

    rdg.add_system(
        pass_name,
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(dep_id, RdgUsage::DepthAttachmentWrite)],
        buffer_accesses,
        GpuCommand::GraphicsSecondary {
            rendering,
            secondary_cmds,
        },
        false,
    );
    Ok(())
}

impl Geometry<'_> {
    pub(super) fn software(&mut self, phase: Phase, bricks: bool) {
        let (fb, scene) = (self.fb, self.scene);
        let lists = phase.lists(fb);
        let pipes = &scene.pipelines;
        let (jobs, pipeline, args) = if bricks {
            (
                lists.soft_bricks,
                pipes.brick_soft_rast,
                ComputeStorageReadWrite,
            )
        } else {
            (
                lists.soft_triangles,
                if self.audit {
                    pipes.cluster_soft_rast_audit
                } else {
                    pipes.cluster_soft_rast
                },
                ComputeStorageRead,
            )
        };
        let i = usize::from(bricks);
        let word = lists.sw_words[i];
        let pc = SoftRasterPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.instances_gpu_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            jobs_bda: jobs.device_address,
            vis64_bda: scene.targets.vis64_buf.device_address,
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
                (&scene.instances_gpu_buf, ComputeStorageRead),
                (jobs, ComputeStorageRead),
                (&fb.cluster_args_buf, args),
                (&scene.targets.vis64_buf, ComputeAtomicOverlap),
            ]
            .into_iter()
            .chain((self.audit && !bricks).then_some((&fb.feedback_buf, ComputeAtomicOverlap))),
        );
    }

    pub(super) fn hiz(&mut self, phase: Phase, include_nearest: bool) {
        let targets = &self.scene.targets;
        let hiz = &targets.hiz_pyramid_buf;
        let layout = &targets.hiz_layout;
        let mut source = (targets.width, targets.height, 0);
        for (level, &(w, h, offset)) in layout.mips.iter().enumerate() {
            let pc = HiZPush {
                hiz_bda: hiz.device_address,
                camera_bda: self.fb.camera_buf.device_address,
                vis64_bda: targets.vis64_buf.device_address,
                src_width: source.0,
                src_height: source.1,
                src_offset: source.2,
                dst_offset: offset,
                footer_offset: layout.footer_offset,
                mode: u32::from(level != 0),
                nearest_offset: if include_nearest {
                    layout.nearest_offset
                } else {
                    0
                },
                _pad1: 0,
            };
            let name = mip_name(phase, level);
            let dispatch = Direct([w.div_ceil(8), h.div_ceil(8), 1]);
            if level == 0 {
                self.emit(
                    name,
                    self.scene.pipelines.hiz_build,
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
                    self.scene.pipelines.hiz_build,
                    pc,
                    dispatch,
                    [(hiz, ComputeStorageReadWrite)],
                );
            }
            source = (w, h, offset);
        }
        // In an empty view only the first build runs. It is still the history
        // for the next frame and must survive dead system elimination.
        let id = self.gpu.track_buffer(hiz.handle);
        self.gpu.mark_external_buffer_output(id);
    }
}

// A u32 extent has at most 32 nonempty levels. Keep the names static so the
// profiler can distinguish every mip without allocating strings each frame.
fn mip_name(phase: Phase, level: usize) -> &'static str {
    macro_rules! names {
        ($prefix:literal, $($n:literal),+) => { [$(concat!($prefix, stringify!($n))),+] };
    }
    macro_rules! levels {
        ($prefix:literal) => {
            names!(
                $prefix, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20,
                21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31
            )
        };
    }
    const MID: [&str; 32] = levels!("HiZBuildMid_Mip");
    const FINAL: [&str; 32] = levels!("HiZBuildFinal_Mip");
    phase.choose(&MID, &FINAL)[level]
}
