//! Modular Virtual Shadow Map (VSM) + Far-Horizon Shadow Algorithm (`ShadowAlgorithm`).
//!
//! 1. Renders Near (±100m) & Far (±720m) directional shadow depth cascades using GPU-culled
//!    parallel Worker Secondary Command Buffers.
//! 2. `VsmMarkVisiblePagesPass`: 8×8 shared-memory 320-bit bitmask marking ONLY virtual shadow
//!    pages (5 clipmap levels × 8×8 pages) overlapping visible pixels on screen!
//! 3. `VsmAllocatePhysicalPagesPass`: Cross-frame persistent 128-slot physical shadow page cache
//!    (`vsm_tags_buf[128]` -> `vsm_mapping_buf[320]` + `vsm_dirty_buf[128]`), tracking exact
//!    cache hit rates and dirty update budget (`<= 48` pages/frame)!
//! 4. `VsmPopulateDirtyPagesPass`: Populates ONLY dirty/newly-allocated `128×128` tiles into the
//!    persistent `2048×1024` R32F VSM Physical Page Pool Atlas (`16×8 = 128` tiles).
//! 5. `ShadowMaskResolvePass`: Continuous 5-level VSM clipmap lookup with 9-tap rotated PCF
//!    blending smoothly into Far Cascade 1 (±720m)!

use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    RdgBuilder, RdgImageId, RdgPassKind, RdgUsage, RenderBlackboard, ShadowAlgorithm,
    gpu_scene::{DrawBatch, DrawIndexedIndirectCmd},
    modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{
    BufferBarrierDesc, DynamicAttachmentDesc, DynamicRenderingPassDesc, MAX_FRAMES_IN_FLIGHT,
    SecondaryRecorder,
};
use std::sync::Mutex;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ShadowDepthPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    visible_indices_bda: u64,
    base_instance: u32,
    cascade_idx: u32,
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ClusterShadowPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    shadow_clusters_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    cascade_idx: u32,
}
const _: () = assert!(std::mem::size_of::<ClusterShadowPush>() == 48);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct BrickShadowPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    shadow_bricks_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    shadow_res: u32,
}
const _: () = assert!(std::mem::size_of::<BrickShadowPush>() == 48);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VsmInvalidPush {
    camera_bda: u64,
    instances_bda: u64,
    vsm_frame_bda: u64,
    vsm_dynamic_mask_bda: u64,
    instance_count: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<VsmInvalidPush>() == 40);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VsmMarkPush {
    camera_bda: u64,
    vsm_frame_bda: u64,
    vsm_wanted_bda: u64,
    vis64_bda: u64,
    width: u32,
    height: u32,
}
const _: () = assert!(std::mem::size_of::<VsmMarkPush>() == 40);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VsmAllocPush {
    vsm_frame_bda: u64,
    vsm_wanted_bda: u64,
    vsm_dynamic_mask_bda: u64,
    vsm_tags_bda: u64,
    vsm_mapping_bda: u64,
    vsm_dirty_bda: u64,
    vsm_args_bda: u64,
    stats_bda: u64,
}
const _: () = assert!(std::mem::size_of::<VsmAllocPush>() == 64);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VsmPopPush {
    camera_bda: u64,
    vsm_frame_bda: u64,
    vsm_dirty_bda: u64,
    vsm_args_bda: u64,
    shadow_map_near_slot: u32,
    shadow_map_far_slot: u32,
    out_vsm_pool_slot: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<VsmPopPush>() == 48);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ShadowMaskPush {
    camera_bda: u64,
    vsm_frame_bda: u64,
    vsm_mapping_bda: u64,
    vis64_bda: u64,
    gbuf_nrm_slot: u32,
    shadow_map_slot: u32,
    shadow_map_far_slot: u32,
    vsm_pool_slot: u32,
    out_shadow_mask_slot: u32,
    width: u32,
    height: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<ShadowMaskPush>() == 64);

pub struct DirectionalShadowAlgorithm;

impl DirectionalShadowAlgorithm {
    #[allow(clippy::too_many_arguments)]
    fn record_shadow_cascade(
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        pass_name: &'static str,
        smap_id: RdgImageId,
        cascade_idx: u32,
        casters: &[DrawBatch],
        indirect_buf: vk::Buffer,
        visible_bda: u64,
        slot: usize,
        cam_bda: u64,
        inst_bda: u64,
        skin_bda: u64,
        dag_active: bool,
        shadow_clusters_bda: u64,
        cluster_args_buf: vk::Buffer,
        cluster_args_bda: u64,
        shadow_count_word: u32,
        shadow_indirect_offset: u64,
        far_shadow_bricks: Option<(u64, u32, u64)>,
    ) {
        let sm_ext = vk::Extent2D {
            width: rdg.image_info(smap_id).extent.width,
            height: rdg.image_info(smap_id).extent.height,
        };
        let indirect_stride = std::mem::size_of::<DrawIndexedIndirectCmd>() as u32;
        let worker_chunks = env.workers.total_slots().min(casters.len().max(1));
        let per_chunk = casters.len().div_ceil(worker_chunks.max(1)).max(1);
        let num_chunks = if casters.is_empty() {
            0
        } else {
            casters.len().div_ceil(per_chunk)
        };

        let recorded: Mutex<Vec<(usize, vk::CommandBuffer)>> = Mutex::new(Vec::new());
        env.workers.parallel_for(num_chunks, 1, |chunk_idx, ctx| {
            let start = chunk_idx * per_chunk;
            let end = (start + per_chunk).min(casters.len());
            let Ok(cmd) = env.cmd_pools.acquire_secondary(ctx.worker_index, slot) else {
                return;
            };
            let Ok(rec) = SecondaryRecorder::begin_dynamic_rendering(
                &env.gpu_scene.device.device,
                &env.gpu_scene.bindless,
                cmd,
                &[],
                vk::Format::D32_SFLOAT,
                sm_ext,
            ) else {
                return;
            };
            rec.bind_graphics_pipeline(env.gpu_scene.pipelines.shadow_depth);
            for b in &casters[start..end] {
                let pc = ShadowDepthPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    skin_mats_bda: skin_bda,
                    visible_indices_bda: visible_bda,
                    base_instance: b.base_instance,
                    cascade_idx,
                };
                rec.push_constants(&pc);
                rec.bind_index_buffer(b.index_buffer, 0, b.index_type);
                rec.draw_indexed_indirect(
                    indirect_buf,
                    (b.batch_idx as u64) * (indirect_stride as u64),
                    1,
                    indirect_stride,
                );
            }
            if let Ok(finished) = rec.finish() {
                recorded.lock().unwrap().push((chunk_idx, finished));
            }
        });

        let mut sec_list = recorded.into_inner().unwrap();
        sec_list.sort_by_key(|(idx, _)| *idx);
        let mut secondary_cmds: Vec<vk::CommandBuffer> =
            sec_list.into_iter().map(|(_, c)| c).collect();

        // Append Coarse-LOD `VK_EXT_mesh_shader` Cluster DAG Shadow Casters!
        if dag_active
            && let Some(mesh_fn) = env.gpu_scene.device.mesh_shader_fn.as_ref()
            && let Ok(cmd) = env.cmd_pools.acquire_secondary(0, slot)
            && let Ok(rec) = SecondaryRecorder::begin_dynamic_rendering(
                &env.gpu_scene.device.device,
                &env.gpu_scene.bindless,
                cmd,
                &[],
                vk::Format::D32_SFLOAT,
                sm_ext,
            )
        {
            let pc = ClusterShadowPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                shadow_clusters_bda,
                cluster_args_bda,
                count_word_idx: shadow_count_word,
                cascade_idx,
            };
            rec.bind_graphics_pipeline(env.gpu_scene.pipelines.cluster_shadow_mesh);
            rec.push_constants(&pc);
            rec.draw_mesh_tasks_indirect_ext(mesh_fn, cluster_args_buf, shadow_indirect_offset, 1, 16);

            // UE 5.7 VSM Nanite Voxels: Near & Far Cascade `4×4×4` Sparse Voxel Brick Shadow DDA!
            if let Some((bricks_bda, brick_count_word, brick_indirect_off)) = far_shadow_bricks {
                let bpc = BrickShadowPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    skin_mats_bda: skin_bda,
                    shadow_bricks_bda: bricks_bda,
                    cluster_args_bda,
                    count_word_idx: brick_count_word,
                    shadow_res: sm_ext.width | (cascade_idx << 16),
                };
                rec.bind_graphics_pipeline(env.gpu_scene.pipelines.brick_shadow_mesh);
                rec.push_constants(&bpc);
                rec.draw_mesh_tasks_indirect_ext(
                    mesh_fn,
                    cluster_args_buf,
                    brick_indirect_off,
                    1,
                    16,
                );
            }
            if let Ok(finished) = rec.finish() {
                secondary_cmds.push(finished);
            }
        }

        rdg.add_pass(
            pass_name,
            vec![(smap_id, RdgUsage::DepthAttachmentWrite)],
            RdgPassKind::GraphicsSecondary {
                rendering: DynamicRenderingPassDesc {
                    render_area: vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: sm_ext,
                    },
                    color_attachments: vec![],
                    depth_attachment: Some(DynamicAttachmentDesc {
                        view: rdg.image_info(smap_id).view,
                        layout: vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL,
                        load_op: vk::AttachmentLoadOp::CLEAR,
                        store_op: vk::AttachmentStoreOp::STORE,
                        clear_value: vk::ClearValue {
                            depth_stencil: vk::ClearDepthStencilValue {
                                depth: 0.0,
                                stencil: 0,
                            },
                        },
                    }),
                },
                secondary_cmds,
            },
            false,
        );
    }
}

impl ShadowAlgorithm for DirectionalShadowAlgorithm {
    fn name(&self) -> &'static str {
        "render-shadow::VirtualShadowMapAlgorithm"
    }

    fn build_shadow_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let smap_id = bb.shadow_map.expect("shadow_map registered");
        let smap_far_id = bb.shadow_map_far.expect("shadow_map_far registered");
        let vsm_pool_id = bb.vsm_pool.expect("vsm_pool registered");
        let smask_id = bb.shadow_mask.expect("shadow_mask registered");
        let nrm_id = bb.gbuf_normal.expect("gbuf_normal registered");
        let vis64_bda = env.gpu_scene.targets.vis64_buf.device_address;

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let fb = &env.gpu_scene.frame_bufs[slot];
        let cam_bda = fb.camera_buf.device_address;
        let inst_bda = env.gpu_scene.instances_gpu_buf.device_address;
        let skin_bda = fb.skins_gpu_buf.device_address;
        let dag_active = env.gpu_scene.device.supports_mesh_shader
            && env.gpu_scene.active_dag_instance_count > 0;
        let c_args_handle = fb.cluster_args_buf.handle;
        let c_args_bda = fb.cluster_args_buf.device_address;

        // 1. Cascade 0 (Near ±100m) + Cascade 1 (Far ±720m) backing directional depth maps
        let near_casters: Vec<_> = env
            .gpu_scene
            .draw_batches
            .iter()
            .copied()
            .filter(|b| b.cast_shadow)
            .collect();
        let near_bricks_bda = fb.shadow_far_bricks_buf.device_address
            + ((engine_render_core::GpuSceneCache::MAX_BRICK_JOBS as u64) / 2) * 16;
        Self::record_shadow_cascade(
            env,
            rdg,
            "ShadowDepthPass_Near",
            smap_id,
            0,
            &near_casters,
            fb.indirect_near_buf.handle,
            fb.visible_near_buf.device_address,
            slot,
            cam_bda,
            inst_bda,
            skin_bda,
            dag_active,
            fb.shadow_near_clusters_buf.device_address,
            c_args_handle,
            c_args_bda,
            43,
            160,
            Some((near_bricks_bda, 131, 512)),
        );

        let far_casters: Vec<_> = env
            .gpu_scene
            .draw_batches
            .iter()
            .copied()
            .filter(|b| b.far_shadow_caster)
            .collect();
        Self::record_shadow_cascade(
            env,
            rdg,
            "ShadowDepthPass_Far",
            smap_far_id,
            1,
            &far_casters,
            fb.indirect_far_buf.handle,
            fb.visible_far_buf.device_address,
            slot,
            cam_bda,
            inst_bda,
            skin_bda,
            dag_active,
            fb.shadow_far_clusters_buf.device_address,
            c_args_handle,
            c_args_bda,
            47,
            176,
            Some((fb.shadow_far_bricks_buf.device_address, 75, 288)),
        );

        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        // 2A. VSM Stage A0: Clear & compute GPU Dynamic Instance VSM Invalidation Mask (`vsm_dynamic_mask_buf`)!
        rdg.add_pass(
            "ClearVsmDynamicMask",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: fb.vsm_dynamic_mask_buf.handle,
                value: 0,
            },
            true,
        );
        rdg.add_pass(
            "ClearVsmDynToInvalidBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![BufferBarrierDesc {
                    buffer: fb.vsm_dynamic_mask_buf.handle,
                    offset: 0,
                    size: vk::WHOLE_SIZE,
                    src_stage: vk::PipelineStageFlags2::CLEAR,
                    src_access: vk::AccessFlags2::TRANSFER_WRITE,
                    dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    dst_access: vk::AccessFlags2::SHADER_STORAGE_READ
                        | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                }],
            },
            true,
        );
        let inst_count = env.gpu_scene.active_instance_count;
        if inst_count > 0 {
            let inv_pc = VsmInvalidPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                vsm_frame_bda: fb.vsm_frame_buf.device_address,
                vsm_dynamic_mask_bda: fb.vsm_dynamic_mask_buf.device_address,
                instance_count: inst_count,
                _pad0: 0,
            };
            rdg.add_pass(
                "VsmInvalidateDynamicPass",
                vec![],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.vsm_invalidate,
                    push_constants: bytemuck::bytes_of(&inv_pc).to_vec(),
                    groups: [inst_count.div_ceil(64), 1, 1],
                },
                true,
            );
        }

        // 2B. VSM Stage A: Mark visible screen-space virtual shadow pages directly from canonical `vis64_buf`!
        let mark_pc = VsmMarkPush {
            camera_bda: cam_bda,
            vsm_frame_bda: fb.vsm_frame_buf.device_address,
            vsm_wanted_bda: fb.vsm_wanted_buf.device_address,
            vis64_bda,
            width: w,
            height: h,
        };
        rdg.add_pass(
            "VsmMarkVisiblePagesPass",
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.vsm_mark,
                push_constants: bytemuck::bytes_of(&mark_pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            true,
        );
        rdg.add_pass(
            "VsmMarkToAllocBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    BufferBarrierDesc {
                        buffer: fb.vsm_wanted_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                    BufferBarrierDesc {
                        buffer: fb.vsm_dynamic_mask_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                ],
            },
            true,
        );

        // 3. VSM Stage B: Dual-Slice Static/Dynamic Physical Page Cache Allocator (`256` tiles × 2 slices!)
        let alloc_pc = VsmAllocPush {
            vsm_frame_bda: fb.vsm_frame_buf.device_address,
            vsm_wanted_bda: fb.vsm_wanted_buf.device_address,
            vsm_dynamic_mask_bda: fb.vsm_dynamic_mask_buf.device_address,
            vsm_tags_bda: env.gpu_scene.vsm_tags_buf.device_address,
            vsm_mapping_bda: env.gpu_scene.vsm_mapping_buf.device_address,
            vsm_dirty_bda: env.gpu_scene.vsm_dirty_buf.device_address,
            vsm_args_bda: env.gpu_scene.vsm_args_buf.device_address,
            stats_bda: fb.feedback_buf.device_address,
        };
        rdg.add_pass(
            "VsmAllocatePhysicalPagesPass",
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.vsm_allocate,
                push_constants: bytemuck::bytes_of(&alloc_pc).to_vec(),
                groups: [1, 1, 1],
            },
            true,
        );
        let compute_rw_bar = |buf: vk::Buffer| BufferBarrierDesc {
            buffer: buf,
            offset: 0,
            size: vk::WHOLE_SIZE,
            src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
            src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
            dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
            dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
        };
        rdg.add_pass(
            "VsmAllocToPopulateBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    compute_rw_bar(env.gpu_scene.vsm_mapping_buf.handle),
                    compute_rw_bar(env.gpu_scene.vsm_dirty_buf.handle),
                    BufferBarrierDesc {
                        buffer: env.gpu_scene.vsm_args_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::DRAW_INDIRECT
                            | vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::INDIRECT_COMMAND_READ
                            | vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                ],
            },
            true,
        );

        // 4. VSM Stage C: Indirect Dirty Page Populate (`vkCmdDispatchIndirect(16, 16, dirty_count)` -> ZERO wasted workgroups!)
        let pop_pc = VsmPopPush {
            camera_bda: cam_bda,
            vsm_frame_bda: fb.vsm_frame_buf.device_address,
            vsm_dirty_bda: env.gpu_scene.vsm_dirty_buf.device_address,
            vsm_args_bda: env.gpu_scene.vsm_args_buf.device_address,
            shadow_map_near_slot: rdg.image_info(smap_id).sampled_slot,
            shadow_map_far_slot: rdg.image_info(smap_far_id).sampled_slot,
            out_vsm_pool_slot: rdg.image_info(vsm_pool_id).storage_slot,
            _pad0: 0,
        };
        rdg.add_pass(
            "VsmPopulateDirtyPagesPass",
            vec![
                (smap_id, RdgUsage::DepthAttachmentReadOnly),
                (smap_far_id, RdgUsage::DepthAttachmentReadOnly),
                (vsm_pool_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::ComputeIndirect {
                pipeline: env.gpu_scene.pipelines.vsm_populate,
                push_constants: bytemuck::bytes_of(&pop_pc).to_vec(),
                args_buffer: env.gpu_scene.vsm_args_buf.handle,
                args_offset: 0,
            },
            false,
        );

        // 5. VSM Stage D: Continuous 5-Level VSM Physical Pool + Far-Horizon ShadowMask Resolve!
        let mask_pc = ShadowMaskPush {
            camera_bda: cam_bda,
            vsm_frame_bda: fb.vsm_frame_buf.device_address,
            vsm_mapping_bda: env.gpu_scene.vsm_mapping_buf.device_address,
            vis64_bda,
            gbuf_nrm_slot: rdg.image_info(nrm_id).sampled_slot,
            shadow_map_slot: rdg.image_info(smap_id).sampled_slot,
            shadow_map_far_slot: rdg.image_info(smap_far_id).sampled_slot,
            vsm_pool_slot: rdg.image_info(vsm_pool_id).sampled_slot,
            out_shadow_mask_slot: rdg.image_info(smask_id).storage_slot,
            width: w,
            height: h,
            _pad0: 0,
        };
        rdg.add_pass(
            "ShadowMaskResolvePass",
            vec![
                (nrm_id, RdgUsage::ShaderSampledRead),
                (smap_id, RdgUsage::DepthAttachmentReadOnly),
                (smap_far_id, RdgUsage::DepthAttachmentReadOnly),
                (vsm_pool_id, RdgUsage::ShaderSampledRead),
                (smask_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.shadow_mask,
                push_constants: bytemuck::bytes_of(&mask_pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}
