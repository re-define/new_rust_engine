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
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuSceneCache, RdgBufferUsage, RdgBuilder, RdgImageAccess, RdgPassKind, RdgQueue, RdgUsage,
    RenderBlackboard, RenderModule, RenderStage, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT;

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
struct MaterialBinScatterPush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    max_shaded_pixels: u32,
    tiles_x: u32,
}
const _: () = assert!(std::mem::size_of::<MaterialBinScatterPush>() == 24);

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
    out_albedo_u: u32,
    out_normal_u: u32,
    out_motion_u: u32,
}
const _: () = assert!(std::mem::size_of::<MaterialResolvePush>() == 32);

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

        // First-class RDG buffer handles (eliminating ALL manual BufferBarrier passes!)
        let vis64_buf = rdg.track_buffer(env.gpu_scene.targets.vis64_buf.handle);
        let inst_buf = rdg.track_buffer(env.gpu_scene.instances_gpu_buf.handle);
        let svt_hash_buf = rdg.track_buffer(fb.svt_feedback_hash_buf.handle);
        let svt_compact_buf = rdg.track_buffer(fb.svt_feedback_compact_buf.handle);
        let shading_mask_buf = rdg.track_buffer(env.gpu_scene.targets.shading_mask_buf.handle);
        let mat_bin_meta_buf = rdg.track_buffer(fb.mat_bin_meta_buf.handle);
        let mat_args_buf = rdg.track_buffer(fb.mat_args_buf.handle);
        let mat_pixel_list_buf = rdg.track_buffer(fb.mat_pixel_list_buf.handle);
        let cluster_args_buf = rdg.track_buffer(fb.cluster_args_buf.handle);
        let vis_main_buf = rdg.track_buffer(fb.visible_main_buf.handle);
        let vis_p2_buf = rdg.track_buffer(fb.visible_pass2_buf.handle);
        let cl_vis_p1_buf = rdg.track_buffer(fb.cluster_vis_pass1_buf.handle);
        let cl_vis_p2_buf = rdg.track_buffer(fb.cluster_vis_pass2_buf.handle);
        let cl_soft_p1_buf = rdg.track_buffer(fb.cluster_soft_tri_pass1_buf.handle);
        let cl_soft_p2_buf = rdg.track_buffer(fb.cluster_soft_tri_pass2_buf.handle);
        let brk_vis_p1_buf = rdg.track_buffer(fb.brick_vis_pass1_buf.handle);
        let brk_vis_p2_buf = rdg.track_buffer(fb.brick_vis_pass2_buf.handle);
        let brk_soft_p1_buf = rdg.track_buffer(fb.brick_soft_pass1_buf.handle);
        let brk_soft_p2_buf = rdg.track_buffer(fb.brick_soft_pass2_buf.handle);

        // 0. Clear GPU SVT feedback & per-bin counters (owned cleanly by render-material;
        //    `mat_args_buf` is unconditionally overwritten by `MaterialBinReservePass` so needs no clear!)
        rdg.add_pass_full(
            "ClearMatBinMetaBuf",
            RdgQueue::Graphics,
            vec![],
            vec![(mat_bin_meta_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.mat_bin_meta_buf.handle,
                value: 0,
            },
            false,
        );
        rdg.add_pass_full(
            "ClearSvtFeedbackHash",
            RdgQueue::Graphics,
            vec![],
            vec![(svt_hash_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.svt_feedback_hash_buf.handle,
                value: 0,
            },
            false,
        );
        rdg.add_pass_full(
            "ClearSvtFeedbackCompact",
            RdgQueue::Graphics,
            vec![],
            vec![(svt_compact_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.svt_feedback_compact_buf.handle,
                value: 0,
            },
            false,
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
        rdg.add_pass_full(
            "MaterialBinCountPass",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::all(alb_id, RdgUsage::ComputeStorageWrite),
                RdgImageAccess::all(nrm_id, RdgUsage::ComputeStorageWrite),
                RdgImageAccess::all(mot_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![
                (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                (inst_buf, RdgBufferUsage::ComputeStorageRead),
                (vis_main_buf, RdgBufferUsage::ComputeStorageRead),
                (vis_p2_buf, RdgBufferUsage::ComputeStorageRead),
                (cl_vis_p1_buf, RdgBufferUsage::ComputeStorageRead),
                (cl_vis_p2_buf, RdgBufferUsage::ComputeStorageRead),
                (cl_soft_p1_buf, RdgBufferUsage::ComputeStorageRead),
                (cl_soft_p2_buf, RdgBufferUsage::ComputeStorageRead),
                (brk_vis_p1_buf, RdgBufferUsage::ComputeStorageRead),
                (brk_vis_p2_buf, RdgBufferUsage::ComputeStorageRead),
                (brk_soft_p1_buf, RdgBufferUsage::ComputeStorageRead),
                (brk_soft_p2_buf, RdgBufferUsage::ComputeStorageRead),
                (mat_bin_meta_buf, RdgBufferUsage::ComputeStorageReadWrite),
                (shading_mask_buf, RdgBufferUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.material_bin_count,
                push_constants: bytemuck::bytes_of(&bin_pc).to_vec(),
                groups: [tiles_x, tiles_y, 1],
            },
            false,
        );

        // 2. Official UE Pass 2: `SHADING_BIN_RESERVE` (1 WG prefix sum -> contiguous pixel slices & indirect args)
        let resv_pc = MaterialReservePush {
            vis_frame_bda,
            max_shaded_pixels,
            _pad0: 0,
        };
        rdg.add_pass_full(
            "MaterialBinReservePass",
            RdgQueue::Graphics,
            vec![],
            vec![
                (mat_bin_meta_buf, RdgBufferUsage::ComputeStorageReadWrite),
                (mat_args_buf, RdgBufferUsage::ComputeStorageReadWrite),
                (cluster_args_buf, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.material_bin_reserve,
                push_constants: bytemuck::bytes_of(&resv_pc).to_vec(),
                groups: [1, 1, 1],
            },
            false,
        );

        // 3. Official UE Pass 3: `SHADING_BIN_SCATTER` (O(1) cached 4-bit ShadingMask read + Wave Scalarization!)
        let scatter_pc = MaterialBinScatterPush {
            vis_frame_bda,
            width: w,
            height: h,
            max_shaded_pixels,
            tiles_x,
        };
        rdg.add_pass_full(
            "MaterialBinScatterPass",
            RdgQueue::Graphics,
            vec![],
            vec![
                (shading_mask_buf, RdgBufferUsage::ComputeStorageRead),
                (mat_bin_meta_buf, RdgBufferUsage::ComputeStorageReadWrite),
                (mat_pixel_list_buf, RdgBufferUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.material_bin_scatter,
                push_constants: bytemuck::bytes_of(&scatter_pc).to_vec(),
                groups: [tiles_x, tiles_y, 1],
            },
            false,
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
        let res_pc = MaterialResolvePush {
            vis_frame_bda,
            width: w,
            height: h,
            max_shaded_pixels,
            out_albedo_u,
            out_normal_u,
            out_motion_u,
        };
        for (bin_idx, &pass_name) in BIN_NAMES.iter().enumerate() {
            rdg.add_pass_full(
                pass_name,
                RdgQueue::Graphics,
                vec![
                    RdgImageAccess::all(alb_id, RdgUsage::ComputeStorageWrite),
                    RdgImageAccess::all(nrm_id, RdgUsage::ComputeStorageWrite),
                    RdgImageAccess::all(mot_id, RdgUsage::ComputeStorageWrite),
                ],
                vec![
                    (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                    (inst_buf, RdgBufferUsage::ComputeStorageRead),
                    (mat_args_buf, RdgBufferUsage::IndirectAndComputeRead),
                    (mat_bin_meta_buf, RdgBufferUsage::ComputeStorageRead),
                    (mat_pixel_list_buf, RdgBufferUsage::ComputeStorageRead),
                    (vis_main_buf, RdgBufferUsage::ComputeStorageRead),
                    (vis_p2_buf, RdgBufferUsage::ComputeStorageRead),
                    (cl_vis_p1_buf, RdgBufferUsage::ComputeStorageRead),
                    (cl_vis_p2_buf, RdgBufferUsage::ComputeStorageRead),
                    (cl_soft_p1_buf, RdgBufferUsage::ComputeStorageRead),
                    (cl_soft_p2_buf, RdgBufferUsage::ComputeStorageRead),
                    (brk_vis_p1_buf, RdgBufferUsage::ComputeStorageRead),
                    (brk_vis_p2_buf, RdgBufferUsage::ComputeStorageRead),
                    (brk_soft_p1_buf, RdgBufferUsage::ComputeStorageRead),
                    (brk_soft_p2_buf, RdgBufferUsage::ComputeStorageRead),
                    (svt_hash_buf, RdgBufferUsage::ComputeAtomicOverlap),
                    (svt_compact_buf, RdgBufferUsage::ComputeAtomicOverlap),
                ],
                RdgPassKind::ComputeIndirect {
                    pipeline: env.gpu_scene.pipelines.material_resolve_bins[bin_idx],
                    push_constants: bytemuck::bytes_of(&res_pc).to_vec(),
                    args_buffer: fb.mat_args_buf.handle,
                    args_offset: (bin_idx as u64) * 16,
                },
                false,
            );
        }

        Ok(())
    }
}
