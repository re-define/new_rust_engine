//! Modular Shadow Algorithm (`ShadowAlgorithm`).
//! Renders 2-Cascade Reverse-Z Directional Sun/Moon Shadow Maps (Near ±100m + Far ±720m covering
//! distant detail chunks AND low-poly HLOD proxies!) using parallel Worker Secondary Command Buffers,
//! then computes a pre-shade `[0, 1]` `ShadowMaskSlot` via Compute 12-tap Poisson PCF.

use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    RdgBuilder, RdgImageId, RdgPassKind, RdgUsage, RenderBlackboard, ShadowAlgorithm,
    gpu_scene::{DrawBatch, DrawIndexedIndirectCmd},
    modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{
    DynamicAttachmentDesc, DynamicRenderingPassDesc, MAX_FRAMES_IN_FLIGHT, SecondaryRecorder,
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
struct ShadowMaskPush {
    camera_bda: u64,
    gbuf_pos_slot: u32,
    gbuf_nrm_slot: u32,
    shadow_map_slot: u32,
    shadow_map_far_slot: u32,
    out_shadow_mask_slot: u32,
    width: u32,
    height: u32,
    _pad0: u32,
}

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
                rec.bind_index_buffer(b.index_buffer, 0, vk::IndexType::UINT32);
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
        let secondary_cmds: Vec<vk::CommandBuffer> =
            sec_list.into_iter().map(|(_, c)| c).collect();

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
        "render-shadow::DirectionalShadowAlgorithm"
    }

    fn build_shadow_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let smap_id = bb.shadow_map.expect("shadow_map registered");
        let smap_far_id = bb.shadow_map_far.expect("shadow_map_far registered");
        let smask_id = bb.shadow_mask.expect("shadow_mask registered");
        let pos_id = bb.gbuf_pos.expect("gbuf_pos registered");
        let nrm_id = bb.gbuf_normal.expect("gbuf_normal registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let fb = &env.gpu_scene.frame_bufs[slot];
        let cam_bda = fb.camera_buf.device_address;
        let inst_bda = fb.instances_buf.device_address;
        let skin_bda = fb.skins_buf.device_address;

        // 1. Cascade 0 (Near ±100m): GPU-culled via `indirect_near_buf` + `visible_near_buf`!
        let near_casters: Vec<_> = env
            .gpu_scene
            .draw_batches
            .iter()
            .copied()
            .filter(|b| b.cast_shadow)
            .collect();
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
        );

        // 2. Cascade 1 (Far ±720m): GPU-culled via `indirect_far_buf` + `visible_far_buf` (includes HLOD proxies!)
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
        );

        // 3. Pre-shade 2-Cascade PCF ShadowMaskSlot Compute Pass
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;
        let pc = ShadowMaskPush {
            camera_bda: cam_bda,
            gbuf_pos_slot: rdg.image_info(pos_id).sampled_slot,
            gbuf_nrm_slot: rdg.image_info(nrm_id).sampled_slot,
            shadow_map_slot: rdg.image_info(smap_id).sampled_slot,
            shadow_map_far_slot: rdg.image_info(smap_far_id).sampled_slot,
            out_shadow_mask_slot: rdg.image_info(smask_id).storage_slot,
            width: w,
            height: h,
            _pad0: 0,
        };
        rdg.add_pass(
            "ShadowMaskResolvePass",
            vec![
                (pos_id, RdgUsage::ShaderSampledRead),
                (nrm_id, RdgUsage::ShaderSampledRead),
                (smap_id, RdgUsage::DepthAttachmentReadOnly),
                (smap_far_id, RdgUsage::DepthAttachmentReadOnly),
                (smask_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.shadow_mask,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}
