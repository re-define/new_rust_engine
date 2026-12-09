//! Modular Geometry & Visibility Buffer Pass (`RenderModule`) with Full Two-Pass Hi-Z Occlusion Culling!
//!
//! Execution sequence per frame:
//! 1. `GpuCullPass1_FrustumAndPrevHiZ`: 5-plane Reverse-Z Frustum + Previous-Frame Hi-Z Occlusion
//!    (with exact camera-origin rebase) + Dual-Cascade Shadow Frustum Culling + Cluster-LOD feedback!
//!    Unoccluded instances go to `indirect_main_buf`; occluded candidates defer to `deferred_occ_buf`.
//! 2. `VisibilityGeometryPass1`: Parallel Worker Secondary Command Buffers draw Pass-1 unoccluded
//!    geometry (`LOAD_OP_CLEAR`), emitting 8×8 subsampled GPU SVT virtual texture feedback!
//! 3. `HiZBuildMidFrame`: Builds current-frame Reverse-Z furthest-depth Hi-Z mip pyramid from Pass-1 depth.
//! 4. `GpuCullPass2_RecoverDisoccluded`: Re-tests ONLY `deferred_occ_buf` against current-frame Hi-Z
//!    and recovers any newly disoccluded geometry into `indirect_pass2_buf` (zero false occlusion!).
//! 5. `VisibilityGeometryPass2_Recovered`: Parallel Worker Secondary Command Buffers draw recovered
//!    Pass-2 geometry (`LOAD_OP_LOAD`), seamlessly completing the Visibility + GBuffer!
//! 6. `HiZBuildFinalForNextFrame`: Refreshes Hi-Z pyramid from final depth for Frame `N + 1`.

use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuSceneCache, RdgBuilder, RdgImageId, RdgPassKind, RdgUsage, RenderBlackboard, RenderModule,
    RenderStage, gpu_scene::DrawIndexedIndirectCmd, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{
    BufferBarrierDesc, DynamicAttachmentDesc, DynamicRenderingPassDesc, MAX_FRAMES_IN_FLIGHT,
    SecondaryRecorder,
};
use std::sync::Mutex;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct CullPush {
    camera_bda: u64,
    instances_bda: u64,
    indirect_main_bda: u64,
    indirect_near_bda: u64,
    indirect_far_bda: u64,
    visible_main_bda: u64,
    visible_near_bda: u64,
    visible_far_bda: u64,
    hiz_bda: u64,
    deferred_occ_bda: u64,
    stats_bda: u64,
    instance_count: u32,
    hiz_width: u32,
    hiz_height: u32,
    hiz_footer_offset: u32,
    pass_mode: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<CullPush>() == 112);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct HiZPush {
    hiz_bda: u64,
    camera_bda: u64,
    depth_slot: u32,
    src_width: u32,
    src_height: u32,
    src_offset: u32,
    dst_offset: u32,
    footer_offset: u32,
    mode: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<HiZPush>() == 48);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct GeometryPush {
    camera_bda: u64,
    instances_bda: u64,
    materials_bda: u64,
    skin_mats_bda: u64,
    visible_indices_bda: u64,
    feedback_bda: u64,
    base_instance: u32,
    outline_pass: u32,
}
const _: () = assert!(std::mem::size_of::<GeometryPush>() == 56);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ClusterInstPush {
    camera_bda: u64,
    instances_bda: u64,
    bvh_nodes_0_bda: u64,
    shadow_near_buf_bda: u64,
    shadow_far_buf_bda: u64,
    cluster_args_bda: u64,
    instance_count: u32,
    max_bvh_nodes: u32,
    max_shadow_clusters: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<ClusterInstPush>() == 64);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ClusterBvhPush {
    camera_bda: u64,
    instances_bda: u64,
    in_nodes_bda: u64,
    out_nodes_bda: u64,
    out_candidates_bda: u64,
    cluster_args_bda: u64,
    feedback_bda: u64,
    in_args_word: u32,
    out_args_word: u32,
    max_out_nodes: u32,
    max_candidates: u32,
    error_threshold_px: f32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<ClusterBvhPush>() == 80);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ClusterOccPush {
    camera_bda: u64,
    instances_bda: u64,
    in_candidates_bda: u64,
    out_deferred_bda: u64,
    out_vis_tri_bda: u64,
    out_vis_brick_bda: u64,
    hiz_bda: u64,
    cluster_args_bda: u64,
    hiz_width: u32,
    hiz_height: u32,
    hiz_footer_offset: u32,
    max_vis_tri: u32,
    max_vis_brick: u32,
    max_deferred: u32,
    pass_mode: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<ClusterOccPush>() == 96);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ClusterMeshPush {
    camera_bda: u64,
    instances_bda: u64,
    materials_bda: u64,
    skin_mats_bda: u64,
    visible_clusters_bda: u64,
    feedback_bda: u64,
    count_word_idx: u32,
    outline_pass: u32,
    cluster_args_bda: u64,
}
const _: () = assert!(std::mem::size_of::<ClusterMeshPush>() == 64);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct BrickMeshPush {
    camera_bda: u64,
    instances_bda: u64,
    materials_bda: u64,
    skin_mats_bda: u64,
    visible_bricks_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<BrickMeshPush>() == 56);

pub struct VisibilityGeometryModule;

impl VisibilityGeometryModule {
    fn emit_hiz_build(
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        dep_id: RdgImageId,
        cam_bda: u64,
        is_final: bool,
    ) {
        let targets = &env.gpu_scene.targets;
        let layout = &targets.hiz_layout;
        let hiz_buf = targets.hiz_pyramid_buf.handle;
        let hiz_bda = targets.hiz_pyramid_buf.device_address;
        let depth_slot = targets.slots.depth_s;
        let hiz_pipe = env.gpu_scene.pipelines.hiz_build;

        // Mip 0: conservative min-depth downsample from full-res Depth_ReverseZ
        if let Some(&(dst_w, dst_h, dst_off)) = layout.mips.first() {
            let pc = HiZPush {
                hiz_bda,
                camera_bda: cam_bda,
                depth_slot,
                src_width: targets.width,
                src_height: targets.height,
                src_offset: 0,
                dst_offset: dst_off,
                footer_offset: layout.footer_offset,
                mode: 0,
                _pad0: 0,
            };
            rdg.add_pass(
                if is_final {
                    "HiZBuildFinal_Mip0"
                } else {
                    "HiZBuildMid_Mip0"
                },
                vec![(dep_id, RdgUsage::DepthAttachmentReadOnly)],
                RdgPassKind::Compute {
                    pipeline: hiz_pipe,
                    push_constants: bytemuck::bytes_of(&pc).to_vec(),
                    groups: [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                },
                true,
            );
        }

        // Mips 1..N down to 1×1 (+ camera view_proj & valid=1.0 footer on final 1×1 mip)
        for m in 1..layout.mips.len() {
            let (src_w, src_h, src_off) = layout.mips[m - 1];
            let (dst_w, dst_h, dst_off) = layout.mips[m];
            rdg.add_pass(
                "HiZMipBarrier",
                vec![],
                RdgPassKind::BufferBarrier {
                    barriers: vec![BufferBarrierDesc {
                        buffer: hiz_buf,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    }],
                },
                true,
            );
            let pc = HiZPush {
                hiz_bda,
                camera_bda: cam_bda,
                depth_slot,
                src_width: src_w,
                src_height: src_h,
                src_offset: src_off,
                dst_offset: dst_off,
                footer_offset: layout.footer_offset,
                mode: 1,
                _pad0: 0,
            };
            rdg.add_pass(
                if is_final {
                    "HiZBuildFinal_Downsample"
                } else {
                    "HiZBuildMid_Downsample"
                },
                vec![],
                RdgPassKind::Compute {
                    pipeline: hiz_pipe,
                    push_constants: bytemuck::bytes_of(&pc).to_vec(),
                    groups: [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                },
                true,
            );
        }

        // Final barrier so subsequent compute culling (Pass 2 or Frame N+1 Pass 1) sees complete Hi-Z + footer
        rdg.add_pass(
            if is_final {
                "HiZFinalReadyBarrier"
            } else {
                "HiZMidReadyBarrier"
            },
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![BufferBarrierDesc {
                    buffer: hiz_buf,
                    offset: 0,
                    size: vk::WHOLE_SIZE,
                    src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                }],
            },
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn record_geometry_pass(
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        pass_name: &'static str,
        vis_id: RdgImageId,
        alb_id: RdgImageId,
        nrm_id: RdgImageId,
        pos_id: RdgImageId,
        mot_id: RdgImageId,
        dep_id: RdgImageId,
        slot: usize,
        cam_bda: u64,
        inst_bda: u64,
        mat_bda: u64,
        skin_bda: u64,
        visible_bda: u64,
        feedback_bda: u64,
        indirect_buf: vk::Buffer,
        clear_targets: bool,
        dag_active: bool,
        cluster_vis_bda: u64,
        brick_vis_bda: u64,
        cluster_args_buf: vk::Buffer,
        cluster_args_bda: u64,
        tri_count_word: u32,
        tri_indirect_offset: u64,
        brick_count_word: u32,
        brick_indirect_offset: u64,
    ) {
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
        let indirect_stride = std::mem::size_of::<DrawIndexedIndirectCmd>() as u32;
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
                    visible_indices_bda: visible_bda,
                    feedback_bda,
                    base_instance: b.base_instance,
                    outline_pass: 0,
                };
                rec.push_constants(&pc);
                rec.bind_index_buffer(b.index_buffer, 0, vk::IndexType::UINT32);
                rec.draw_indexed_indirect(
                    indirect_buf,
                    (b.batch_idx as u64) * (indirect_stride as u64),
                    1,
                    indirect_stride,
                );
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
                        visible_indices_bda: visible_bda,
                        feedback_bda,
                        base_instance: b.base_instance,
                        outline_pass: 1,
                    };
                    rec.push_constants(&pc);
                    rec.bind_index_buffer(b.index_buffer, 0, vk::IndexType::UINT32);
                    rec.draw_indexed_indirect(
                        indirect_buf,
                        (b.batch_idx as u64) * (indirect_stride as u64),
                        1,
                        indirect_stride,
                    );
                }
            }

            if let Ok(finished) = rec.finish() {
                recorded.lock().unwrap().push((chunk_idx, finished));
            }
        });

        let mut sec_list = recorded.into_inner().unwrap();
        sec_list.sort_by_key(|(idx, _)| *idx);
        let mut secondary_cmds: Vec<vk::CommandBuffer> =
            sec_list.into_iter().map(|(_, c)| c).collect();

        // Append hardware `VK_EXT_mesh_shader` Cluster DAG Triangle Meshlets + Sparse `4×4×4` Voxel Bricks!
        if dag_active
            && let Some(mesh_fn) = env.gpu_scene.device.mesh_shader_fn.as_ref()
            && let Ok(cmd) = env.cmd_pools.acquire_secondary(0, slot)
            && let Ok(rec) = SecondaryRecorder::begin_dynamic_rendering(
                &env.gpu_scene.device.device,
                &env.gpu_scene.bindless,
                cmd,
                &color_formats,
                vk::Format::D32_SFLOAT,
                extent,
            )
        {
            // 1. Triangle Meshlet Clusters (`cluster_mesh.slang` -> `geometry_vis.slang::fs_main`)
            let tri_pc = ClusterMeshPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                materials_bda: mat_bda,
                skin_mats_bda: skin_bda,
                visible_clusters_bda: cluster_vis_bda,
                feedback_bda,
                count_word_idx: tri_count_word,
                outline_pass: 0,
                cluster_args_bda,
            };
            rec.bind_graphics_pipeline(env.gpu_scene.pipelines.cluster_mesh);
            rec.push_constants(&tri_pc);
            rec.draw_mesh_tasks_indirect_ext(mesh_fn, cluster_args_buf, tri_indirect_offset, 1, 16);

            // 2. UE 5.7 Sparse `4×4×4` 64-Bit Foliage Voxel Bricks (`brick_mesh.slang` -> `brick_frag.slang` DDA!)
            let brk_pc = BrickMeshPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                materials_bda: mat_bda,
                skin_mats_bda: skin_bda,
                visible_bricks_bda: brick_vis_bda,
                cluster_args_bda,
                count_word_idx: brick_count_word,
                _pad0: 0,
            };
            rec.bind_graphics_pipeline(env.gpu_scene.pipelines.brick_mesh);
            rec.push_constants(&brk_pc);
            rec.draw_mesh_tasks_indirect_ext(mesh_fn, cluster_args_buf, brick_indirect_offset, 1, 16);

            if let Ok(finished) = rec.finish() {
                secondary_cmds.push(finished);
            }
        }

        let load_op = if clear_targets {
            vk::AttachmentLoadOp::CLEAR
        } else {
            vk::AttachmentLoadOp::LOAD
        };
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
                depth: 0.0,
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
                    load_op,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_uint,
                },
                DynamicAttachmentDesc {
                    view: rdg.image_info(alb_id).view,
                    layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    load_op,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_zero,
                },
                DynamicAttachmentDesc {
                    view: rdg.image_info(nrm_id).view,
                    layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    load_op,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_zero,
                },
                DynamicAttachmentDesc {
                    view: rdg.image_info(pos_id).view,
                    layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    load_op,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_zero,
                },
                DynamicAttachmentDesc {
                    view: rdg.image_info(mot_id).view,
                    layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    load_op,
                    store_op: vk::AttachmentStoreOp::STORE,
                    clear_value: clear_zero,
                },
            ],
            depth_attachment: Some(DynamicAttachmentDesc {
                view: rdg.image_info(dep_id).view,
                layout: vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL,
                load_op,
                store_op: vk::AttachmentStoreOp::STORE,
                clear_value: clear_depth_rev_z,
            }),
        };

        rdg.add_pass(
            pass_name,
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
            true,
        );
    }
}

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
        let hiz_bda = env.gpu_scene.targets.hiz_pyramid_buf.device_address;
        let hiz_layout = &env.gpu_scene.targets.hiz_layout;
        let deferred_bda = fb.deferred_occ_buf.device_address;
        let feedback_bda = fb.feedback_buf.device_address;
        let inst_count = env.gpu_scene.active_instance_count;
        let dag_active = env.gpu_scene.device.supports_mesh_shader
            && env.gpu_scene.active_dag_instance_count > 0;
        let has_trad = !env.gpu_scene.draw_batches.is_empty();
        let c_args_handle = fb.cluster_args_buf.handle;
        let c_args_bda = fb.cluster_args_buf.device_address;

        let make_bar = |buf: vk::Buffer, dst_stage, dst_access| BufferBarrierDesc {
            buffer: buf,
            offset: 0,
            size: vk::WHOLE_SIZE,
            src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
            src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
            dst_stage,
            dst_access,
        };

        // 0. Fast GPU-side zero-clear (`vkCmdFillBuffer`) of `GpuOnly` VRAM atomic/args buffers!
        rdg.add_pass(
            "ClearGpuFeedbackBuf",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: fb.feedback_buf.handle,
                value: 0,
            },
            true,
        );
        rdg.add_pass(
            "ClearClusterArgsBuf",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: c_args_handle,
                value: 0,
            },
            true,
        );
        rdg.add_pass(
            "ClearVsmWantedBuf",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: fb.vsm_wanted_buf.handle,
                value: 0,
            },
            true,
        );
        let clear_bar = |buf: vk::Buffer| BufferBarrierDesc {
            buffer: buf,
            offset: 0,
            size: vk::WHOLE_SIZE,
            src_stage: vk::PipelineStageFlags2::CLEAR,
            src_access: vk::AccessFlags2::TRANSFER_WRITE,
            dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER
                | vk::PipelineStageFlags2::DRAW_INDIRECT
                | vk::PipelineStageFlags2::FRAGMENT_SHADER
                | vk::PipelineStageFlags2::MESH_SHADER_EXT,
            dst_access: vk::AccessFlags2::SHADER_STORAGE_READ
                | vk::AccessFlags2::SHADER_STORAGE_WRITE
                | vk::AccessFlags2::INDIRECT_COMMAND_READ,
        };
        rdg.add_pass(
            "ClearGpuAtomicsBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    clear_bar(fb.feedback_buf.handle),
                    clear_bar(c_args_handle),
                    clear_bar(fb.vsm_wanted_buf.handle),
                ],
            },
            true,
        );

        // 1A. Traditional Instances Pass-1 GPU Culling (Terrain, Water, Proxies, Outlined Hulls)
        if inst_count > 0 && has_trad {
            let cull_p1 = CullPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                indirect_main_bda: fb.indirect_main_buf.device_address,
                indirect_near_bda: fb.indirect_near_buf.device_address,
                indirect_far_bda: fb.indirect_far_buf.device_address,
                visible_main_bda: fb.visible_main_buf.device_address,
                visible_near_bda: fb.visible_near_buf.device_address,
                visible_far_bda: fb.visible_far_buf.device_address,
                hiz_bda,
                deferred_occ_bda: deferred_bda,
                stats_bda: feedback_bda,
                instance_count: inst_count,
                hiz_width: hiz_layout.mip0_width,
                hiz_height: hiz_layout.mip0_height,
                hiz_footer_offset: hiz_layout.footer_offset,
                pass_mode: 0,
                _pad0: 0,
            };
            rdg.add_pass(
                "GpuCullPass1_FrustumAndPrevHiZ",
                vec![],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.cull_frustum,
                    push_constants: bytemuck::bytes_of(&cull_p1).to_vec(),
                    groups: [inst_count.div_ceil(64), 1, 1],
                },
                true,
            );
            rdg.add_pass(
                "GpuCullPass1ToIndirectBarrier",
                vec![],
                RdgPassKind::BufferBarrier {
                    barriers: vec![
                        make_bar(
                            fb.indirect_main_buf.handle,
                            vk::PipelineStageFlags2::DRAW_INDIRECT,
                            vk::AccessFlags2::INDIRECT_COMMAND_READ,
                        ),
                        make_bar(
                            fb.indirect_near_buf.handle,
                            vk::PipelineStageFlags2::DRAW_INDIRECT,
                            vk::AccessFlags2::INDIRECT_COMMAND_READ,
                        ),
                        make_bar(
                            fb.indirect_far_buf.handle,
                            vk::PipelineStageFlags2::DRAW_INDIRECT,
                            vk::AccessFlags2::INDIRECT_COMMAND_READ,
                        ),
                        make_bar(
                            fb.visible_main_buf.handle,
                            vk::PipelineStageFlags2::VERTEX_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.visible_near_buf.handle,
                            vk::PipelineStageFlags2::VERTEX_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.visible_far_buf.handle,
                            vk::PipelineStageFlags2::VERTEX_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.deferred_occ_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.feedback_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER
                                | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ
                                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        ),
                    ],
                },
                true,
            );
        }

        // 1B. Nanite Cluster DAG + 8-Way Level-by-Level Indirect BVH + Per-Cluster Hi-Z Pass 1!
        if inst_count > 0 && dag_active {
            // Stage 0: Seed BVH root nodes + Coarse-LOD Near/Far Shadow Meshlet Queues
            let seed_pc = ClusterInstPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                bvh_nodes_0_bda: fb.bvh_nodes_a_buf.device_address,
                shadow_near_buf_bda: fb.shadow_near_clusters_buf.device_address,
                shadow_far_buf_bda: fb.shadow_far_clusters_buf.device_address,
                cluster_args_bda: c_args_bda,
                instance_count: inst_count,
                max_bvh_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
                max_shadow_clusters: GpuSceneCache::MAX_SHADOW_CLUSTERS as u32,
                _pad0: 0,
            };
            rdg.add_pass(
                "ClusterInstancesSeedPass",
                vec![],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.cluster_instances,
                    push_constants: bytemuck::bytes_of(&seed_pc).to_vec(),
                    groups: [inst_count.div_ceil(64), 1, 1],
                },
                true,
            );
            rdg.add_pass(
                "ClusterSeedToBvhBarrier",
                vec![],
                RdgPassKind::BufferBarrier {
                    barriers: vec![
                        make_bar(
                            fb.bvh_nodes_a_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.shadow_near_clusters_buf.handle,
                            vk::PipelineStageFlags2::MESH_SHADER_EXT,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.shadow_far_clusters_buf.handle,
                            vk::PipelineStageFlags2::MESH_SHADER_EXT,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            c_args_handle,
                            vk::PipelineStageFlags2::DRAW_INDIRECT
                                | vk::PipelineStageFlags2::COMPUTE_SHADER
                                | vk::PipelineStageFlags2::MESH_SHADER_EXT,
                            vk::AccessFlags2::INDIRECT_COMMAND_READ
                                | vk::AccessFlags2::SHADER_STORAGE_READ
                                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        ),
                    ],
                },
                true,
            );

            // Stage 1: Deadlock-Free 4-Level 8-Way Indirect BVH Traversal (`8^4 = 4,096` groups/mesh!)
            let bvh_pass_names = [
                "ClusterBvhLevel0",
                "ClusterBvhLevel1",
                "ClusterBvhLevel2",
                "ClusterBvhLevel3",
            ];
            for lvl in 0..4u32 {
                let (in_buf, out_buf) = if lvl % 2 == 0 {
                    (&fb.bvh_nodes_a_buf, &fb.bvh_nodes_b_buf)
                } else {
                    (&fb.bvh_nodes_b_buf, &fb.bvh_nodes_a_buf)
                };
                let bvh_pc = ClusterBvhPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    in_nodes_bda: in_buf.device_address,
                    out_nodes_bda: out_buf.device_address,
                    out_candidates_bda: fb.cluster_candidates_buf.device_address,
                    cluster_args_bda: c_args_bda,
                    feedback_bda,
                    in_args_word: lvl * 4,
                    out_args_word: if lvl < 3 { (lvl + 1) * 4 } else { u32::MAX },
                    max_out_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
                    max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
                    error_threshold_px: 1.65,
                    _pad0: 0,
                };
                rdg.add_pass(
                    bvh_pass_names[lvl as usize],
                    vec![],
                    RdgPassKind::ComputeIndirect {
                        pipeline: env.gpu_scene.pipelines.cluster_bvh,
                        push_constants: bytemuck::bytes_of(&bvh_pc).to_vec(),
                        args_buffer: c_args_handle,
                        args_offset: (lvl as u64) * 16,
                    },
                    true,
                );
                let mut lvl_bars = vec![make_bar(
                    c_args_handle,
                    vk::PipelineStageFlags2::DRAW_INDIRECT | vk::PipelineStageFlags2::COMPUTE_SHADER,
                    vk::AccessFlags2::INDIRECT_COMMAND_READ
                        | vk::AccessFlags2::SHADER_STORAGE_READ
                        | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                )];
                if lvl < 3 {
                    lvl_bars.push(make_bar(
                        out_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ));
                } else {
                    lvl_bars.push(make_bar(
                        fb.cluster_candidates_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ));
                    lvl_bars.push(make_bar(
                        fb.feedback_buf.handle,
                        vk::PipelineStageFlags2::FRAGMENT_SHADER
                            | vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ
                            | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    ));
                }
                rdg.add_pass(
                    "ClusterBvhLevelBarrier",
                    vec![],
                    RdgPassKind::BufferBarrier { barriers: lvl_bars },
                    true,
                );
            }

            // Stage 2 Pass 1: Per-Cluster Frustum + Prev-Hi-Z Occlusion & Dual-Route (Tri Meshlets + 4×4×4 Voxel Bricks)
            let occ_p1 = ClusterOccPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                in_candidates_bda: fb.cluster_candidates_buf.device_address,
                out_deferred_bda: fb.cluster_deferred_buf.device_address,
                out_vis_tri_bda: fb.cluster_vis_pass1_buf.device_address,
                out_vis_brick_bda: fb.brick_vis_pass1_buf.device_address,
                hiz_bda,
                cluster_args_bda: c_args_bda,
                hiz_width: hiz_layout.mip0_width,
                hiz_height: hiz_layout.mip0_height,
                hiz_footer_offset: hiz_layout.footer_offset,
                max_vis_tri: GpuSceneCache::MAX_CLUSTERS as u32,
                max_vis_brick: GpuSceneCache::MAX_BRICK_JOBS as u32,
                max_deferred: GpuSceneCache::MAX_CLUSTERS as u32,
                pass_mode: 0,
                _pad0: 0,
            };
            rdg.add_pass(
                "ClusterOcclusionPass1",
                vec![],
                RdgPassKind::ComputeIndirect {
                    pipeline: env.gpu_scene.pipelines.cluster_occlusion,
                    push_constants: bytemuck::bytes_of(&occ_p1).to_vec(),
                    args_buffer: c_args_handle,
                    args_offset: 64,
                },
                true,
            );
            rdg.add_pass(
                "ClusterOccPass1ToMeshBarrier",
                vec![],
                RdgPassKind::BufferBarrier {
                    barriers: vec![
                        make_bar(
                            c_args_handle,
                            vk::PipelineStageFlags2::DRAW_INDIRECT
                                | vk::PipelineStageFlags2::MESH_SHADER_EXT
                                | vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::INDIRECT_COMMAND_READ
                                | vk::AccessFlags2::SHADER_STORAGE_READ
                                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        ),
                        make_bar(
                            fb.cluster_vis_pass1_buf.handle,
                            vk::PipelineStageFlags2::MESH_SHADER_EXT,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.brick_vis_pass1_buf.handle,
                            vk::PipelineStageFlags2::MESH_SHADER_EXT,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.cluster_deferred_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                    ],
                },
                true,
            );
        }

        // 2. PASS 1 Visibility + GBuffer Rasterization (CLEAR: Traditional + MeshShader Clusters + 4×4×4 Voxel Bricks!)
        Self::record_geometry_pass(
            env,
            rdg,
            "VisibilityGeometryPass1",
            vis_id,
            alb_id,
            nrm_id,
            pos_id,
            mot_id,
            dep_id,
            slot,
            cam_bda,
            inst_bda,
            mat_bda,
            skin_bda,
            fb.visible_main_buf.device_address,
            feedback_bda,
            fb.indirect_main_buf.handle,
            true,
            dag_active,
            fb.cluster_vis_pass1_buf.device_address,
            fb.brick_vis_pass1_buf.device_address,
            c_args_handle,
            c_args_bda,
            27,
            96,
            35,
            128,
        );

        // 3. Mid-Frame Reverse-Z Hi-Z Pyramid Build from Pass-1 Occluders!
        Self::emit_hiz_build(env, rdg, dep_id, cam_bda, false);

        // 4. PASS 2 Disocclusion Recovery: Re-test ONLY deferred occluded candidates against CURRENT Hi-Z!
        if inst_count > 0 && (has_trad || dag_active) {
            if has_trad {
                let cull_p2 = CullPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    indirect_main_bda: fb.indirect_pass2_buf.device_address,
                    indirect_near_bda: fb.indirect_near_buf.device_address,
                    indirect_far_bda: fb.indirect_far_buf.device_address,
                    visible_main_bda: fb.visible_pass2_buf.device_address,
                    visible_near_bda: fb.visible_near_buf.device_address,
                    visible_far_bda: fb.visible_far_buf.device_address,
                    hiz_bda,
                    deferred_occ_bda: deferred_bda,
                    stats_bda: feedback_bda,
                    instance_count: inst_count,
                    hiz_width: hiz_layout.mip0_width,
                    hiz_height: hiz_layout.mip0_height,
                    hiz_footer_offset: hiz_layout.footer_offset,
                    pass_mode: 1,
                    _pad0: 0,
                };
                rdg.add_pass(
                    "GpuCullPass2_RecoverDisoccluded",
                    vec![],
                    RdgPassKind::Compute {
                        pipeline: env.gpu_scene.pipelines.cull_frustum,
                        push_constants: bytemuck::bytes_of(&cull_p2).to_vec(),
                        groups: [inst_count.div_ceil(64), 1, 1],
                    },
                    true,
                );
                rdg.add_pass(
                    "GpuCullPass2ToIndirectBarrier",
                    vec![],
                    RdgPassKind::BufferBarrier {
                        barriers: vec![
                            make_bar(
                                fb.indirect_pass2_buf.handle,
                                vk::PipelineStageFlags2::DRAW_INDIRECT,
                                vk::AccessFlags2::INDIRECT_COMMAND_READ,
                            ),
                            make_bar(
                                fb.visible_pass2_buf.handle,
                                vk::PipelineStageFlags2::VERTEX_SHADER,
                                vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                        ],
                    },
                    true,
                );
            }

            if dag_active {
                let occ_p2 = ClusterOccPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    in_candidates_bda: fb.cluster_deferred_buf.device_address,
                    out_deferred_bda: fb.cluster_deferred_buf.device_address,
                    out_vis_tri_bda: fb.cluster_vis_pass2_buf.device_address,
                    out_vis_brick_bda: fb.brick_vis_pass2_buf.device_address,
                    hiz_bda,
                    cluster_args_bda: c_args_bda,
                    hiz_width: hiz_layout.mip0_width,
                    hiz_height: hiz_layout.mip0_height,
                    hiz_footer_offset: hiz_layout.footer_offset,
                    max_vis_tri: GpuSceneCache::MAX_CLUSTERS as u32,
                    max_vis_brick: GpuSceneCache::MAX_BRICK_JOBS as u32,
                    max_deferred: GpuSceneCache::MAX_CLUSTERS as u32,
                    pass_mode: 1,
                    _pad0: 0,
                };
                rdg.add_pass(
                    "ClusterOcclusionPass2_Recover",
                    vec![],
                    RdgPassKind::ComputeIndirect {
                        pipeline: env.gpu_scene.pipelines.cluster_occlusion,
                        push_constants: bytemuck::bytes_of(&occ_p2).to_vec(),
                        args_buffer: c_args_handle,
                        args_offset: 80,
                    },
                    true,
                );
                rdg.add_pass(
                    "ClusterOccPass2ToMeshBarrier",
                    vec![],
                    RdgPassKind::BufferBarrier {
                        barriers: vec![
                            make_bar(
                                c_args_handle,
                                vk::PipelineStageFlags2::DRAW_INDIRECT
                                    | vk::PipelineStageFlags2::MESH_SHADER_EXT,
                                vk::AccessFlags2::INDIRECT_COMMAND_READ
                                    | vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                            make_bar(
                                fb.cluster_vis_pass2_buf.handle,
                                vk::PipelineStageFlags2::MESH_SHADER_EXT,
                                vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                            make_bar(
                                fb.brick_vis_pass2_buf.handle,
                                vk::PipelineStageFlags2::MESH_SHADER_EXT,
                                vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                        ],
                    },
                    true,
                );
            }

            // 5. PASS 2 Recovered Geometry Rasterization (LOAD - zero popping!)
            Self::record_geometry_pass(
                env,
                rdg,
                "VisibilityGeometryPass2_Recovered",
                vis_id,
                alb_id,
                nrm_id,
                pos_id,
                mot_id,
                dep_id,
                slot,
                cam_bda,
                inst_bda,
                mat_bda,
                skin_bda,
                fb.visible_pass2_buf.device_address,
                feedback_bda,
                fb.indirect_pass2_buf.handle,
                false,
                dag_active,
                fb.cluster_vis_pass2_buf.device_address,
                fb.brick_vis_pass2_buf.device_address,
                c_args_handle,
                c_args_bda,
                31,
                112,
                39,
                144,
            );

            // 6. Final Hi-Z Refresh from complete depth buffer (Pass 1 + Pass 2) for Frame `N + 1`!
            Self::emit_hiz_build(env, rdg, dep_id, cam_bda, true);
        }

        Ok(())
    }
}
