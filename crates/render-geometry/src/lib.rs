//! Modular Geometry & Visibility Buffer Pass (`RenderModule`).
//! Splits all scene draw batches across `WorkerPool` threads and records Vulkan 1.3
//! Secondary Command Buffers directly in parallel via `SecondaryRecorder`, then submits
//! them into RDG for RHI Thread `vkCmdExecuteCommands` stitching.

use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    RdgBuilder, RdgPassKind, RdgUsage, RenderBlackboard, RenderModule, RenderStage,
    modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{
    DynamicAttachmentDesc, DynamicRenderingPassDesc, MAX_FRAMES_IN_FLIGHT, SecondaryRecorder,
};
use std::sync::Mutex;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct GeometryPush {
    camera_bda: u64,
    instances_bda: u64,
    materials_bda: u64,
    skin_mats_bda: u64,
    base_instance: u32,
    outline_pass: u32,
    _p0: u32,
    _p1: u32,
}

pub struct VisibilityGeometryModule;

impl RenderModule for VisibilityGeometryModule {
    fn name(&self) -> &'static str {
        "render-geometry::VisibilityGeometryModule"
    }

    fn stage(&self) -> RenderStage {
        RenderStage::VisibilityGeometry
    }

    fn build_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let vis_id = bb.visibility_buffer.expect("visibility_buffer registered");
        let alb_id = bb.gbuf_albedo.expect("gbuf_albedo registered");
        let nrm_id = bb.gbuf_normal.expect("gbuf_normal registered");
        let pos_id = bb.gbuf_pos.expect("gbuf_pos registered");
        let mot_id = bb.motion_vectors.expect("motion_vectors registered");
        let dep_id = bb.depth_reverse_z.expect("depth_reverse_z registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let fb = &env.gpu_scene.frame_bufs[slot];
        let cam_bda = fb.camera_buf.device_address;
        let inst_bda = fb.instances_buf.device_address;
        let mat_bda = fb.materials_buf.device_address;
        let skin_bda = fb.skins_buf.device_address;

        let extent = vk::Extent2D {
            width: env.gpu_scene.targets.width,
            height: env.gpu_scene.targets.height,
        };
        let color_formats = [
            vk::Format::R32G32_UINT,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::Format::R32G32B32A32_SFLOAT,
            vk::Format::R16G16_SFLOAT,
        ];

        // Partition draw batches across Task Workers -> parallel Vulkan Secondary Command Buffers!
        let batches = &env.gpu_scene.draw_batches;
        let worker_chunks = env.workers.total_slots().min(batches.len().max(1));
        let per_chunk = batches.len().div_ceil(worker_chunks.max(1)).max(1);
        let num_chunks = if batches.is_empty() {
            0
        } else {
            batches.len().div_ceil(per_chunk)
        };

        let recorded: Mutex<Vec<(usize, vk::CommandBuffer)>> = Mutex::new(Vec::new());
        let enable_outlines = env.config.enable_outlines;

        env.workers.parallel_for(num_chunks, 1, |chunk_idx, ctx| {
            let start = chunk_idx * per_chunk;
            let end = (start + per_chunk).min(batches.len());
            let Ok(cmd) = env.cmd_pools.acquire_secondary(ctx.worker_index, slot) else {
                return;
            };
            let Ok(rec) = SecondaryRecorder::begin_dynamic_rendering(
                &env.gpu_scene.device.device,
                &env.gpu_scene.bindless,
                cmd,
                &color_formats,
                vk::Format::D32_SFLOAT,
                extent,
            ) else {
                return;
            };

            rec.bind_graphics_pipeline(env.gpu_scene.pipelines.geometry_vis);
            for b in &batches[start..end] {
                let pc = GeometryPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    materials_bda: mat_bda,
                    skin_mats_bda: skin_bda,
                    base_instance: b.base_instance,
                    outline_pass: 0,
                    _p0: 0,
                    _p1: 0,
                };
                rec.push_constants(&pc);
                rec.bind_index_buffer(b.index_buffer, 0, vk::IndexType::UINT32);
                rec.draw_indexed(b.index_count, b.instance_count, 0, 0, 0);
            }

            if enable_outlines {
                let mut bound_outline = false;
                for b in &batches[start..end] {
                    if !b.outline_hull {
                        continue;
                    }
                    if !bound_outline {
                        rec.bind_graphics_pipeline(env.gpu_scene.pipelines.geometry_outline_hull);
                        bound_outline = true;
                    }
                    let pc = GeometryPush {
                        camera_bda: cam_bda,
                        instances_bda: inst_bda,
                        materials_bda: mat_bda,
                        skin_mats_bda: skin_bda,
                        base_instance: b.base_instance,
                        outline_pass: 1,
                        _p0: 0,
                        _p1: 0,
                    };
                    rec.push_constants(&pc);
                    rec.bind_index_buffer(b.index_buffer, 0, vk::IndexType::UINT32);
                    rec.draw_indexed(b.index_count, b.instance_count, 0, 0, 0);
                }
            }

            if let Ok(finished) = rec.finish() {
                recorded.lock().unwrap().push((chunk_idx, finished));
            }
        });

        let mut sec_list = recorded.into_inner().unwrap();
        sec_list.sort_by_key(|(idx, _)| *idx);
        let secondary_cmds: Vec<vk::CommandBuffer> =
            sec_list.into_iter().map(|(_, c)| c).collect();

        let clear_zero = vk::ClearValue {
            color: vk::ClearColorValue {
                float32: [0.0, 0.0, 0.0, 0.0],
            },
        };
        let clear_uint = vk::ClearValue {
            color: vk::ClearColorValue { uint32: [0, 0, 0, 0] },
        };
        let clear_depth_rev_z = vk::ClearValue {
            depth_stencil: vk::ClearDepthStencilValue {
                depth: 0.0, // Reverse-Z clear to far = 0.0
                stencil: 0,
            },
        };

        let rendering = DynamicRenderingPassDesc {
            render_area: vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent,
            },
            color_attachments: vec![
                DynamicAttachmentDesc {
                    view: rdg.image_info(vis_id).view,
                    layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    load_op: vk::AttachmentLoadOp::CLEAR,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_uint,
                },
                DynamicAttachmentDesc {
                    view: rdg.image_info(alb_id).view,
                    layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    load_op: vk::AttachmentLoadOp::CLEAR,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_zero,
                },
                DynamicAttachmentDesc {
                    view: rdg.image_info(nrm_id).view,
                    layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    load_op: vk::AttachmentLoadOp::CLEAR,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_zero,
                },
                DynamicAttachmentDesc {
                    view: rdg.image_info(pos_id).view,
                    layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    load_op: vk::AttachmentLoadOp::CLEAR,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_zero,
                },
                DynamicAttachmentDesc {
                    view: rdg.image_info(mot_id).view,
                    layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    load_op: vk::AttachmentLoadOp::CLEAR,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_zero,
                },
            ],
            depth_attachment: Some(DynamicAttachmentDesc {
                view: rdg.image_info(dep_id).view,
                layout: vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL,
                load_op: vk::AttachmentLoadOp::CLEAR,
                store_op: vk::AttachmentStoreOp::STORE,
                clear_value: clear_depth_rev_z,
            }),
        };

        rdg.add_pass(
            "VisibilityGeometryPass",
            vec![
                (vis_id, RdgUsage::ColorAttachmentWrite),
                (alb_id, RdgUsage::ColorAttachmentWrite),
                (nrm_id, RdgUsage::ColorAttachmentWrite),
                (pos_id, RdgUsage::ColorAttachmentWrite),
                (mot_id, RdgUsage::ColorAttachmentWrite),
                (dep_id, RdgUsage::DepthAttachmentWrite),
            ],
            RdgPassKind::GraphicsSecondary {
                rendering,
                secondary_cmds,
            },
            false,
        );
        Ok(())
    }
}
