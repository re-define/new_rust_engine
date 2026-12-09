//! Decoupled UE 5.7-Style Tile-Classified Deferred Material Shading Module (`RenderModule`).
//!
//! Runs immediately AFTER `render-geometry` (64-bit Visibility Buffer) and BEFORE `render-shadow`
//! and `render-lighting`, strictly decoupling **Geometry <-> Material <-> Texture**:
//! 1. `Vis64ReadyForMaterialBarrier`: synchronizes HW Fragment + Compute SW `vis64_buf` writes.
//! 2. `MaterialTileClassifyPass` (`material_classify.slang`):
//!    - Scans canonical `vis64_buf` in `8×8` tiles across ALL 4 geometry kinds (DAG Triangles,
//!      HW & SW `4×4×4` Voxel Bricks, Traditional Meshes, Cartoon Outlines).
//!    - Immediately clears Sky pixels (`vis64 == 0`) so Sky never enters material shading.
//!    - Emits compact per-bin tile lists (`mat_tile_lists_buf`) + 6 `VkDispatchIndirectCommand`s
//!      (`mat_args_buf`) for `MaterialShadingBin`s `0..5`.
//! 3. 6× `ComputeIndirect` `MaterialShadeBin_*` passes (`material_resolve.slang`):
//!    - Reconstructs exact surface geometry (analytic perspective-correct barycentrics + exact
//!      `ddx`/`ddy` gradients for triangles, O(1) Reverse-Z unprojection + `countbits` cell lookup
//!      for `4×4×4` voxel bricks).
//!    - Samples textures EXCLUSIVELY via `virtual_texture.slang` (`GpuVtDescriptor[]` + SVT feedback).
//!    - Writes standardized Deferred GBuffer (`Albedo`, `Normal`, `WorldPos`, `Motion`) with ZERO
//!      material overdraw!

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
struct MaterialClassifyPush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    max_tiles_per_bin: u32,
    out_albedo_u: u32,
    out_normal_u: u32,
    out_pos_u: u32,
    out_motion_u: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<MaterialClassifyPush>() == 40);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialResolvePush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    max_tiles_per_bin: u32,
    bin_id: u32,
    out_albedo_u: u32,
    out_normal_u: u32,
    out_pos_u: u32,
    out_motion_u: u32,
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
        let pos_id = bb.gbuf_pos.expect("gbuf_pos registered");
        let mot_id = bb.motion_vectors.expect("motion_vectors registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let fb = &env.gpu_scene.frame_bufs[slot];
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        let out_albedo_u = rdg.image_info(alb_id).storage_slot;
        let out_normal_u = rdg.image_info(nrm_id).storage_slot;
        let out_pos_u = rdg.image_info(pos_id).storage_slot;
        let out_motion_u = rdg.image_info(mot_id).storage_slot;
        let vis_frame_bda = fb.vis_frame_buf.device_address;
        let max_tiles_per_bin = GpuSceneCache::MAX_MAT_TILES as u32;

        // 0. Ensure ALL Visibility Buffer writers (HW Fragment + Compute SW Brick Rasterizer) AND
        //    cluster/brick/traditional instance visibility lists are visible to Material Compute!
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
                        buffer: fb.visible_main_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                    BufferBarrierDesc {
                        buffer: fb.visible_pass2_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                    BufferBarrierDesc {
                        buffer: fb.cluster_vis_pass1_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                    BufferBarrierDesc {
                        buffer: fb.cluster_vis_pass2_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                    BufferBarrierDesc {
                        buffer: fb.brick_vis_pass1_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                    BufferBarrierDesc {
                        buffer: fb.brick_vis_pass2_buf.handle,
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

        // 1. 8×8 Tile Material Shading Bin Classification + Sky GBuffer Clear!
        let cls_pc = MaterialClassifyPush {
            vis_frame_bda,
            width: w,
            height: h,
            max_tiles_per_bin,
            out_albedo_u,
            out_normal_u,
            out_pos_u,
            out_motion_u,
            _pad0: 0,
        };
        rdg.add_pass(
            "MaterialTileClassifyPass",
            vec![
                (alb_id, RdgUsage::ComputeStorageWrite),
                (nrm_id, RdgUsage::ComputeStorageWrite),
                (pos_id, RdgUsage::ComputeStorageWrite),
                (mot_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.material_classify,
                push_constants: bytemuck::bytes_of(&cls_pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            true,
        );

        // 2. Barrier from Material Tile Classifier -> Per-Bin Indirect Material Shading Dispatches!
        rdg.add_pass(
            "MaterialClassifyToBinsBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    BufferBarrierDesc {
                        buffer: fb.mat_tile_lists_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                    BufferBarrierDesc {
                        buffer: fb.mat_args_buf.handle,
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

        // 3. Per-Bin Indirect Deferred Material Shading (ZERO overdraw — ONLY tiles containing each bin!)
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
                max_tiles_per_bin,
                bin_id: bin_idx as u32,
                out_albedo_u,
                out_normal_u,
                out_pos_u,
                out_motion_u,
            };
            rdg.add_pass(
                pass_name,
                vec![
                    (alb_id, RdgUsage::ComputeStorageWrite),
                    (nrm_id, RdgUsage::ComputeStorageWrite),
                    (pos_id, RdgUsage::ComputeStorageWrite),
                    (mot_id, RdgUsage::ComputeStorageWrite),
                ],
                RdgPassKind::ComputeIndirect {
                    pipeline: env.gpu_scene.pipelines.material_resolve,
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
