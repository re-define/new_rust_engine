//! Official UE 5.7+ Per-Pixel Material Shading Binning Module (`RenderModule`).
//!
//! P0/P1 Upgrades:
//! - Slim 16 B/px Deferred GBuffer (`GBuf_Albedo` + `GBuf_Normal` with Octahedral Normal & SGGX alpha,
//!   zero `GBuf_WorldPos` -> 60% bandwidth reduction!).
//! - Cached 4-bit/pixel `ShadingMask` (`0.5 B/px`, 8 uints / 8×8 tile) written in `MaterialBinCountPass`
//!   so `MaterialBinScatterPass` runs in O(1) without re-chasing VisBuffer/Instance/Material pointers!
//! - 6× Compile-Time Specialized Per-Bin SPIR-V PSOs (`material_resolve_bins[0..6]`) eliminating cross-bin
//!   branch bloat & VGPR register pressure!
//! - GPU Hash-Table Deduplicated SVT Feedback (`svt_feedback_hash_buf` -> `svt_feedback_compact_buf`)!

use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuSceneCache, RdgBuilder, RdgPassKind, RdgUsage, RenderBlackboard, RenderModule, RenderStage,
    modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{BufferBarrierDesc, MAX_FRAMES_IN_FLIGHT};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialBinPush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    max_shaded_pixels: u32,
    out_albedo_u: u32,
    out_normal_u: u32,
    out_motion_u: u32,
    tiles_x: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<MaterialBinPush>() == 40);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialReservePush {
    vis_frame_bda: u64,
    max_shaded_pixels: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<MaterialReservePush>() == 16);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialResolvePush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    max_shaded_pixels: u32,
    bin_id: u32,
    out_albedo_u: u32,
    out_normal_u: u32,
    out_motion_u: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<MaterialResolvePush>() == 40);

#[derive(Clone, Copy, Debug)]
pub struct MaterialFrameSummary {
    pub draw_batches: usize,
    pub virtual_textures: usize,
}

pub struct SurfaceMaterialModule;

impl RenderModule for SurfaceMaterialModule {
    fn name(&self) -> &'static str {
        "render-material::SurfaceMaterialModule"
    }

    fn stage(&self) -> RenderStage {
        RenderStage::MaterialShading
    }

    fn build_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let alb_id = bb.gbuf_albedo.expect("gbuf_albedo registered");
        let nrm_id = bb.gbuf_normal.expect("gbuf_normal registered");
        let mot_id = bb.motion_vectors.expect("motion_vectors registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let fb = &env.gpu_scene.frame_bufs[slot];
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;
        let tiles_x = w.div_ceil(8);
        let tiles_y = h.div_ceil(8);

        let out_albedo_u = rdg.image_info(alb_id).storage_slot;
        let out_normal_u = rdg.image_info(nrm_id).storage_slot;
        let out_motion_u = rdg.image_info(mot_id).storage_slot;
        let vis_frame_bda = fb.vis_frame_buf.device_address;
        let max_shaded_pixels = GpuSceneCache::MAX_SHADED_PIXELS as u32;

        let make_cs_bar = |buf: vk::Buffer, dst_stage, dst_access| BufferBarrierDesc {
            buffer: buf,
            offset: 0,
            size: vk::WHOLE_SIZE,
            src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
            src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
            dst_stage,
            dst_access,
        };

        // 0. Clear GPU SVT feedback hash-table & compacted unique-key buffer + synchronize Vis64 writers!
        rdg.add_pass(
            "ClearSvtFeedbackHash",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: fb.svt_feedback_hash_buf.handle,
                value: 0,
            },
            true,
        );
        rdg.add_pass(
            "ClearSvtFeedbackCompact",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: fb.svt_feedback_compact_buf.handle,
                value: 0,
            },
            true,
        );
        rdg.add_pass(
            "Vis64ReadyForMaterialBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    BufferBarrierDesc {
                        buffer: env.gpu_scene.targets.vis64_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER
                            | vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                    BufferBarrierDesc {
                        buffer: fb.svt_feedback_hash_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::TRANSFER,
                        src_access: vk::AccessFlags2::TRANSFER_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ
                            | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    },
                    BufferBarrierDesc {
                        buffer: fb.svt_feedback_compact_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::TRANSFER,
                        src_access: vk::AccessFlags2::TRANSFER_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ
                            | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    },
                    make_cs_bar(
                        fb.visible_main_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.visible_pass2_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.cluster_vis_pass1_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.cluster_vis_pass2_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.cluster_soft_tri_pass1_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.cluster_soft_tri_pass2_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.brick_vis_pass1_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.brick_vis_pass2_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.brick_soft_pass1_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.brick_soft_pass2_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                ],
            },
            true,
        );

        let bin_pc = MaterialBinPush {
            vis_frame_bda,
            width: w,
            height: h,
            max_shaded_pixels,
            out_albedo_u,
            out_normal_u,
            out_motion_u,
            tiles_x,
            _pad0: 0,
        };

        // 1. Official UE Pass 1: `SHADING_BIN_COUNT` (Morton Z-Order + 4-bit ShadingMask + Sky Clear)
        rdg.add_pass(
            "MaterialBinCountPass",
            vec![
                (alb_id, RdgUsage::ComputeStorageWrite),
                (nrm_id, RdgUsage::ComputeStorageWrite),
                (mot_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.material_bin_count,
                push_constants: bytemuck::bytes_of(&bin_pc).to_vec(),
                groups: [tiles_x, tiles_y, 1],
            },
            true,
        );

        rdg.add_pass(
            "MaterialCountToReserveBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    make_cs_bar(
                        fb.mat_bin_meta_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ
                            | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    ),
                    make_cs_bar(
                        env.gpu_scene.targets.shading_mask_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                ],
            },
            true,
        );

        // 2. Official UE Pass 2: `SHADING_BIN_RESERVE` (1 WG prefix sum -> contiguous pixel slices & indirect args)
        let resv_pc = MaterialReservePush {
            vis_frame_bda,
            max_shaded_pixels,
            _pad0: 0,
        };
        rdg.add_pass(
            "MaterialBinReservePass",
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.material_bin_reserve,
                push_constants: bytemuck::bytes_of(&resv_pc).to_vec(),
                groups: [1, 1, 1],
            },
            true,
        );

        rdg.add_pass(
            "MaterialReserveToScatterBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    make_cs_bar(
                        fb.mat_bin_meta_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ
                            | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    ),
                    make_cs_bar(
                        fb.mat_args_buf.handle,
                        vk::PipelineStageFlags2::DRAW_INDIRECT
                            | vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::INDIRECT_COMMAND_READ
                            | vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                ],
            },
            true,
        );

        // 3. Official UE Pass 3: `SHADING_BIN_SCATTER` (O(1) cached 4-bit ShadingMask read + Wave Scalarization!)
        rdg.add_pass(
            "MaterialBinScatterPass",
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.material_bin_scatter,
                push_constants: bytemuck::bytes_of(&bin_pc).to_vec(),
                groups: [tiles_x, tiles_y, 1],
            },
            true,
        );

        rdg.add_pass(
            "MaterialScatterToShadeBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    make_cs_bar(
                        fb.mat_pixel_list_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                    make_cs_bar(
                        fb.mat_bin_meta_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    ),
                ],
            },
            true,
        );

        // 4. 6× Compile-Time Specialized Per-Bin Indirect Material Shading Dispatches!
        const BIN_NAMES: [&str; 6] = [
            "MaterialShadeBin_Pbr",
            "MaterialShadeBin_Toon",
            "MaterialShadeBin_Foliage",
            "MaterialShadeBin_Water",
            "MaterialShadeBin_Emitter",
            "MaterialShadeBin_Terrain",
        ];
        for (bin_idx, &pass_name) in BIN_NAMES.iter().enumerate() {
            let res_pc = MaterialResolvePush {
                vis_frame_bda,
                width: w,
                height: h,
                max_shaded_pixels,
                bin_id: bin_idx as u32,
                out_albedo_u,
                out_normal_u,
                out_motion_u,
                _pad0: 0,
            };
            rdg.add_pass(
                pass_name,
                vec![
                    (alb_id, RdgUsage::ComputeStorageWrite),
                    (nrm_id, RdgUsage::ComputeStorageWrite),
                    (mot_id, RdgUsage::ComputeStorageWrite),
                ],
                RdgPassKind::ComputeIndirect {
                    pipeline: env.gpu_scene.pipelines.material_resolve_bins[bin_idx],
                    push_constants: bytemuck::bytes_of(&res_pc).to_vec(),
                    args_buffer: fb.mat_args_buf.handle,
                    args_offset: (bin_idx as u64) * 16,
                },
                true,
            );
        }

        bb.insert_custom(MaterialFrameSummary {
            draw_batches: env.gpu_scene.draw_batches.len(),
            virtual_textures: env.gpu_scene.vt.len(),
        });
        Ok(())
    }
}
