//! Decoupled UE 5.7 Geometry-Only 64-Bit Visibility Buffer Module (`RenderModule`).
//!
//! Strictly decouples **Geometry** from **Material** and **Texture**:
//! - ZERO GBuffer attachments! ZERO material math! ZERO lighting!
//! - All 4 geometry rasterizers atomically `InterlockedMax((asuint(rev_z_depth) << 32) | vis_id)`
//!   into ONE canonical 64-bit `vis64_buf` (+ `D32_SFLOAT` depth-only HW Early-Z):
//!   1. Hardware `VK_EXT_mesh_shader` Cluster DAG Triangles (`cluster_mesh` -> `vis_tri_frag`)
//!   2. Hardware `VK_EXT_mesh_shader` Large `4×4×4` Voxel Bricks (`brick_mesh` -> `brick_frag`, `> 5.5 px`)
//!   3. Compute Software Small/Distant `4×4×4` Voxel Bricks (`brick_soft_rast`, `<= 5.5 px`, zero quad waste!)
//!   4. Traditional Vertex/Fragment Meshes (Terrain, Water, Proxies, Backface Outline Hulls)
//! - Two-Pass Reverse-Z Hi-Z Occlusion reads depth DIRECTLY from `vis64_buf` high 32 bits so BOTH
//!   Hardware AND Compute Software occluders feed `HiZBuildMid` & `HiZBuildFinal`!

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
struct ScatterPush {
    patches_bda: u64,
    instances_bda: u64,
    patch_count: u32,
    max_instances: u32,
}
const _: () = assert!(std::mem::size_of::<ScatterPush>() == 24);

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
    vis64_bda: u64,
    src_width: u32,
    src_height: u32,
    src_offset: u32,
    dst_offset: u32,
    footer_offset: u32,
    mode: u32,
    _pad0: u32,
    _pad1: u32,
}
const _: () = assert!(std::mem::size_of::<HiZPush>() == 56);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct GeometryPush {
    camera_bda: u64,
    instances_bda: u64,
    materials_bda: u64,
    skin_mats_bda: u64,
    visible_indices_bda: u64,
    vis64_bda: u64,
    vt_table_bda: u64,
    base_instance: u32,
    outline_pass: u32,
    pass_bit: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<GeometryPush>() == 72);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ClusterInstPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    bvh_nodes_0_bda: u64,
    out_candidates_bda: u64,
    shadow_near_buf_bda: u64,
    shadow_far_buf_bda: u64,
    shadow_far_bricks_bda: u64,
    cluster_args_bda: u64,
    instance_count: u32,
    max_bvh_nodes: u32,
    max_candidates: u32,
    max_shadow_clusters: u32,
    max_shadow_bricks: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<ClusterInstPush>() == 96);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ClusterBvhPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    in_nodes_bda: u64,
    out_nodes_bda: u64,
    out_candidates_bda: u64,
    cluster_args_bda: u64,
    feedback_bda: u64,
    hiz_bda: u64,
    deferred_nodes_bda: u64,
    in_args_word: u32,
    out_args_word: u32,
    max_out_nodes: u32,
    max_candidates: u32,
    error_threshold_px: f32,
    hiz_width: u32,
    hiz_height: u32,
    hiz_footer_offset: u32,
    pass_mode: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<ClusterBvhPush>() == 120);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ClusterOccPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    in_candidates_bda: u64,
    out_deferred_bda: u64,
    out_vis_tri_bda: u64,
    out_soft_tri_bda: u64,
    out_vis_brick_bda: u64,
    out_soft_brick_bda: u64,
    hiz_bda: u64,
    cluster_args_bda: u64,
    depth_buckets_bda: u64,
    materials_bda: u64,
    hiz_width: u32,
    hiz_height: u32,
    hiz_footer_offset: u32,
    max_vis_tri: u32,
    max_vis_brick: u32,
    pass_and_soft_cap: u32,
}
const _: () = assert!(std::mem::size_of::<ClusterOccPush>() == 128);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct DepthPrefixPush {
    depth_buckets_bda: u64,
    base_block: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<DepthPrefixPush>() == 16);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct DepthScatterPush {
    in_unsorted_bda: u64,
    out_sorted_bda: u64,
    depth_buckets_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    bucket_block: u32,
    max_items: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<DepthScatterPush>() == 48);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ClusterMeshPush {
    camera_bda: u64,
    instances_bda: u64,
    materials_bda: u64,
    skin_mats_bda: u64,
    visible_clusters_bda: u64,
    vis64_bda: u64,
    vt_table_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    pass_bit: u32,
}
const _: () = assert!(std::mem::size_of::<ClusterMeshPush>() == 72);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct BrickMeshPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    visible_bricks_bda: u64,
    vis64_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    pass_bit: u32,
}
const _: () = assert!(std::mem::size_of::<BrickMeshPush>() == 56);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct BrickSoftPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    soft_bricks_bda: u64,
    vis64_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    pass_bit: u32,
}
const _: () = assert!(std::mem::size_of::<BrickSoftPush>() == 56);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct SoftTriPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    soft_tri_jobs_bda: u64,
    vis64_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    pass_bit: u32,
}
const _: () = assert!(std::mem::size_of::<SoftTriPush>() == 56);

pub struct VisibilityGeometryModule;

impl VisibilityGeometryModule {
    fn emit_hiz_build(env: &ModuleBuildEnv, rdg: &mut RdgBuilder, cam_bda: u64, is_final: bool) {
        let targets = &env.gpu_scene.targets;
        let layout = &targets.hiz_layout;
        let hiz_buf = targets.hiz_pyramid_buf.handle;
        let hiz_bda = targets.hiz_pyramid_buf.device_address;
        let vis64_bda = targets.vis64_buf.device_address;
        let hiz_pipe = env.gpu_scene.pipelines.hiz_build;

        // Mip 0: conservative min-depth downsample DIRECTLY from unified VisBuffer64 high 32-bit depth!
        if let Some(&(dst_w, dst_h, dst_off)) = layout.mips.first() {
            let pc = HiZPush {
                hiz_bda,
                camera_bda: cam_bda,
                vis64_bda,
                src_width: targets.width,
                src_height: targets.height,
                src_offset: 0,
                dst_offset: dst_off,
                footer_offset: layout.footer_offset,
                mode: 0,
                _pad0: 0,
                _pad1: 0,
            };
            rdg.add_pass(
                if is_final {
                    "HiZBuildFinal_Mip0"
                } else {
                    "HiZBuildMid_Mip0"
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
                vis64_bda,
                src_width: src_w,
                src_height: src_h,
                src_offset: src_off,
                dst_offset: dst_off,
                footer_offset: layout.footer_offset,
                mode: 1,
                _pad0: 0,
                _pad1: 0,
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
        dep_id: RdgImageId,
        slot: usize,
        cam_bda: u64,
        inst_bda: u64,
        mat_bda: u64,
        skin_bda: u64,
        visible_bda: u64,
        vis64_bda: u64,
        vt_table_bda: u64,
        indirect_buf: vk::Buffer,
        clear_targets: bool,
        pass_bit: u32,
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

        // DEPTH-ONLY Dynamic Rendering (`color_formats = &[]` -> ZERO GBuffer bandwidth in Geometry Pass!)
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
                &[],
                vk::Format::D32_SFLOAT,
                extent,
            ) else {
                return;
            };

            let mut bound_vis = false;
            for b in &batches[start..end] {
                if b.outline_only {
                    continue; // Main body rendered via Nanite `cluster_mesh`!
                }
                if !bound_vis {
                    rec.bind_graphics_pipeline(env.gpu_scene.pipelines.geometry_vis);
                    bound_vis = true;
                }
                let pc = GeometryPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    materials_bda: mat_bda,
                    skin_mats_bda: skin_bda,
                    visible_indices_bda: visible_bda,
                    vis64_bda,
                    vt_table_bda,
                    base_instance: b.base_instance,
                    outline_pass: 0,
                    pass_bit,
                    _pad0: 0,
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
                        vis64_bda,
                        vt_table_bda,
                        base_instance: b.base_instance,
                        outline_pass: 1,
                        pass_bit,
                        _pad0: 0,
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
            }

            if let Ok(finished) = rec.finish() {
                recorded.lock().unwrap().push((chunk_idx, finished));
            }
        });

        let mut sec_list = recorded.into_inner().unwrap();
        sec_list.sort_by_key(|(idx, _)| *idx);
        let mut secondary_cmds: Vec<vk::CommandBuffer> =
            sec_list.into_iter().map(|(_, c)| c).collect();

        // Append hardware `VK_EXT_mesh_shader` Cluster DAG Triangle Meshlets + Large HW `4×4×4` Voxel Bricks!
        if dag_active
            && let Some(mesh_fn) = env.gpu_scene.device.mesh_shader_fn.as_ref()
            && let Ok(cmd) = env.cmd_pools.acquire_secondary(0, slot)
            && let Ok(rec) = SecondaryRecorder::begin_dynamic_rendering(
                &env.gpu_scene.device.device,
                &env.gpu_scene.bindless,
                cmd,
                &[],
                vk::Format::D32_SFLOAT,
                extent,
            )
        {
            // 1. Triangle Meshlet Clusters (`cluster_mesh.slang` -> `vis_tri_frag.slang` -> `vis64_buf`!)
            let tri_pc = ClusterMeshPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                materials_bda: mat_bda,
                skin_mats_bda: skin_bda,
                visible_clusters_bda: cluster_vis_bda,
                vis64_bda,
                vt_table_bda,
                cluster_args_bda,
                count_word_idx: tri_count_word,
                pass_bit,
            };
            rec.bind_graphics_pipeline(env.gpu_scene.pipelines.cluster_mesh);
            rec.push_constants(&tri_pc);
            rec.draw_mesh_tasks_indirect_ext(mesh_fn, cluster_args_buf, tri_indirect_offset, 1, 16);

            // 2. Large HW `4×4×4` Foliage Voxel Bricks (`brick_mesh.slang` -> `brick_frag.slang` -> `vis64_buf`!)
            let brk_pc = BrickMeshPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                visible_bricks_bda: brick_vis_bda,
                vis64_bda,
                cluster_args_bda,
                count_word_idx: brick_count_word,
                pass_bit,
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

        rdg.add_pass(
            pass_name,
            vec![(dep_id, RdgUsage::DepthAttachmentWrite)],
            RdgPassKind::GraphicsSecondary {
                rendering,
                secondary_cmds,
            },
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_soft_rast_passes(
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        tri_pass_name: &'static str,
        brick_pass_name: &'static str,
        cam_bda: u64,
        inst_bda: u64,
        skin_bda: u64,
        soft_tri_bda: u64,
        soft_bricks_bda: u64,
        vis64_handle: vk::Buffer,
        vis64_bda: u64,
        cluster_args_buf: vk::Buffer,
        cluster_args_bda: u64,
        tri_count_word: u32,
        tri_indirect_offset: u64,
        brick_count_word: u32,
        brick_indirect_offset: u64,
        pass_bit: u32,
    ) {
        // Make HW fragment writes to `vis64_buf` visible to Compute SW Early-Z & `InterlockedMax`!
        rdg.add_pass(
            "Vis64HwToSwBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![BufferBarrierDesc {
                    buffer: vis64_handle,
                    offset: 0,
                    size: vk::WHOLE_SIZE,
                    src_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER,
                    src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    dst_access: vk::AccessFlags2::SHADER_STORAGE_READ
                        | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                }],
            },
            true,
        );

        // 1. Compute SW Micro-Triangle Rasterizer (`<= 24 px` clusters, UE `SetupTriangle<256>`)
        let tri_soft_pc = SoftTriPush {
            camera_bda: cam_bda,
            instances_bda: inst_bda,
            skin_mats_bda: skin_bda,
            soft_tri_jobs_bda: soft_tri_bda,
            vis64_bda,
            cluster_args_bda,
            count_word_idx: tri_count_word,
            pass_bit,
        };
        rdg.add_pass(
            tri_pass_name,
            vec![],
            RdgPassKind::ComputeIndirect {
                pipeline: env.gpu_scene.pipelines.cluster_soft_rast,
                push_constants: bytemuck::bytes_of(&tri_soft_pc).to_vec(),
                args_buffer: cluster_args_buf,
                args_offset: tri_indirect_offset,
            },
            true,
        );

        // 2. Compute SW Small/Distant `4×4×4` Voxel Brick Rasterizer (`<= 6.5 px` bricks!)
        let brick_soft_pc = BrickSoftPush {
            camera_bda: cam_bda,
            instances_bda: inst_bda,
            skin_mats_bda: skin_bda,
            soft_bricks_bda,
            vis64_bda,
            cluster_args_bda,
            count_word_idx: brick_count_word,
            pass_bit,
        };
        rdg.add_pass(
            brick_pass_name,
            vec![],
            RdgPassKind::ComputeIndirect {
                pipeline: env.gpu_scene.pipelines.brick_soft_rast,
                push_constants: bytemuck::bytes_of(&brick_soft_pc).to_vec(),
                args_buffer: cluster_args_buf,
                args_offset: brick_indirect_offset,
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
        let dep_id = bb.depth_reverse_z.expect("depth_reverse_z registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let fb = &env.gpu_scene.frame_bufs[slot];
        let cam_bda = fb.camera_buf.device_address;
        let inst_bda = env.gpu_scene.instances_gpu_buf.device_address;
        let mat_bda = env.gpu_scene.material_table_buf.device_address;
        let skin_bda = fb.skins_gpu_buf.device_address;
        let vis64_handle = env.gpu_scene.targets.vis64_buf.handle;
        let vis64_bda = env.gpu_scene.targets.vis64_buf.device_address;
        let vt_table_bda = env.gpu_scene.vt.table_bda();
        let hiz_bda = env.gpu_scene.targets.hiz_pyramid_buf.device_address;
        let hiz_layout = &env.gpu_scene.targets.hiz_layout;
        let deferred_bda = fb.deferred_occ_buf.device_address;
        let feedback_bda = fb.feedback_buf.device_address;
        let inst_count = env.gpu_scene.active_instance_count;
        let dirty_patches = env.gpu_scene.dirty_patch_count;
        let bvh_levels = env.gpu_scene.max_scene_bvh_depth.clamp(1, 8);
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

        // 0A. Persistent `GpuOnly` GPUScene Dirty-Scatter (scatters ONLY changed 96B instances!)
        if dirty_patches > 0 {
            // Execution barrier ensuring any prior in-flight frame finished reading `instances_gpu_buf`!
            rdg.add_pass(
                "PreGpuSceneScatterBarrier",
                vec![],
                RdgPassKind::BufferBarrier {
                    barriers: vec![BufferBarrierDesc {
                        buffer: env.gpu_scene.instances_gpu_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER
                            | vk::PipelineStageFlags2::VERTEX_SHADER
                            | vk::PipelineStageFlags2::MESH_SHADER_EXT
                            | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    }],
                },
                true,
            );
            let sc_pc = ScatterPush {
                patches_bda: fb.dirty_patches_buf.device_address,
                instances_bda: inst_bda,
                patch_count: dirty_patches,
                max_instances: GpuSceneCache::MAX_INSTANCES as u32,
            };
            rdg.add_pass(
                "GpuSceneDirtyScatterPass",
                vec![],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.gpu_scene_scatter,
                    push_constants: bytemuck::bytes_of(&sc_pc).to_vec(),
                    groups: [dirty_patches.div_ceil(64), 1, 1],
                },
                true,
            );
            rdg.add_pass(
                "PostGpuSceneScatterBarrier",
                vec![],
                RdgPassKind::BufferBarrier {
                    barriers: vec![make_bar(
                        env.gpu_scene.instances_gpu_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER
                            | vk::PipelineStageFlags2::VERTEX_SHADER
                            | vk::PipelineStageFlags2::MESH_SHADER_EXT
                            | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ,
                    )],
                },
                true,
            );
        }

        // 0. Fast GPU-side zero-clear (`vkCmdFillBuffer`) of `vis64_buf` + `GpuOnly` VRAM atomic/args buffers!
        rdg.add_pass(
            "ClearVisBuffer64",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: vis64_handle,
                value: 0,
            },
            true,
        );
        rdg.add_pass(
            "ClearMatArgsBuf",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: fb.mat_args_buf.handle,
                value: 0,
            },
            true,
        );
        rdg.add_pass(
            "ClearMatBinMetaBuf",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: fb.mat_bin_meta_buf.handle,
                value: 0,
            },
            true,
        );
        rdg.add_pass(
            "ClearBrickDepthBucketsBuf",
            vec![],
            RdgPassKind::FillBuffer {
                buffer: fb.brick_depth_buckets_buf.handle,
                value: 0,
            },
            true,
        );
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
                    clear_bar(vis64_handle),
                    clear_bar(fb.mat_args_buf.handle),
                    clear_bar(fb.mat_bin_meta_buf.handle),
                    clear_bar(fb.brick_depth_buckets_buf.handle),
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
            // Stage 0: Seed BVH root nodes + ProxyOnly Root SGGX Voxel fast-path + Coarse-LOD Shadow Queues
            let seed_pc = ClusterInstPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                bvh_nodes_0_bda: fb.bvh_nodes_a_buf.device_address,
                out_candidates_bda: fb.cluster_candidates_buf.device_address,
                shadow_near_buf_bda: fb.shadow_near_clusters_buf.device_address,
                shadow_far_buf_bda: fb.shadow_far_clusters_buf.device_address,
                shadow_far_bricks_bda: fb.shadow_far_bricks_buf.device_address,
                cluster_args_bda: c_args_bda,
                instance_count: inst_count,
                max_bvh_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
                max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
                max_shadow_clusters: GpuSceneCache::MAX_SHADOW_CLUSTERS as u32,
                max_shadow_bricks: GpuSceneCache::MAX_BRICK_JOBS as u32,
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
                            fb.cluster_candidates_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ
                                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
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
                            fb.shadow_far_bricks_buf.handle,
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

            // Stage 1: Adaptive Multi-Level (`1..8`) 8-Way Indirect BVH Traversal + Node-Level Hi-Z Culling!
            const BVH_ARG_WORDS: [u32; 8] = [0, 4, 8, 12, 104, 108, 132, 136];
            const BVH_PASS_NAMES: [&str; 8] = [
                "ClusterBvhLevel0",
                "ClusterBvhLevel1",
                "ClusterBvhLevel2",
                "ClusterBvhLevel3",
                "ClusterBvhLevel4",
                "ClusterBvhLevel5",
                "ClusterBvhLevel6",
                "ClusterBvhLevel7",
            ];
            for lvl in 0..bvh_levels {
                let is_last = lvl + 1 == bvh_levels;
                let (in_buf, out_buf) = if lvl % 2 == 0 {
                    (&fb.bvh_nodes_a_buf, &fb.bvh_nodes_b_buf)
                } else {
                    (&fb.bvh_nodes_b_buf, &fb.bvh_nodes_a_buf)
                };
                // Enable Node-Level Prev-Hi-Z Culling on bottom 3 levels so Pass-2 recovery (3 steps)
                // is 100% guaranteed to expand every recovered subtree down to its leaves!
                let allow_node_hiz = (bvh_levels - lvl) <= 3;
                let in_word = BVH_ARG_WORDS[lvl as usize];
                let out_word = if !is_last {
                    BVH_ARG_WORDS[(lvl + 1) as usize]
                } else {
                    u32::MAX
                };
                let bvh_pc = ClusterBvhPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    skin_mats_bda: skin_bda,
                    in_nodes_bda: in_buf.device_address,
                    out_nodes_bda: out_buf.device_address,
                    out_candidates_bda: fb.cluster_candidates_buf.device_address,
                    cluster_args_bda: c_args_bda,
                    feedback_bda,
                    hiz_bda: if allow_node_hiz { hiz_bda } else { 0 },
                    deferred_nodes_bda: if allow_node_hiz {
                        fb.bvh_deferred_buf.device_address
                    } else {
                        0
                    },
                    in_args_word: in_word,
                    out_args_word: out_word,
                    max_out_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
                    max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
                    error_threshold_px: 1.65,
                    hiz_width: hiz_layout.mip0_width,
                    hiz_height: hiz_layout.mip0_height,
                    hiz_footer_offset: hiz_layout.footer_offset,
                    pass_mode: 0,
                    _pad0: 0,
                };
                rdg.add_pass(
                    BVH_PASS_NAMES[lvl as usize],
                    vec![],
                    RdgPassKind::ComputeIndirect {
                        pipeline: env.gpu_scene.pipelines.cluster_bvh,
                        push_constants: bytemuck::bytes_of(&bvh_pc).to_vec(),
                        args_buffer: c_args_handle,
                        args_offset: (in_word as u64) * 4,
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
                if !is_last {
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
                        fb.bvh_deferred_buf.handle,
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

            // Stage 2 Pass 1: Per-Cluster Frustum + Prev-Hi-Z Occlusion + SW Micro-Tri Split + Depth-Buckets!
            let depth_buckets_bda = fb.brick_depth_buckets_buf.device_address;
            let occ_p1 = ClusterOccPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                in_candidates_bda: fb.cluster_candidates_buf.device_address,
                out_deferred_bda: fb.cluster_deferred_buf.device_address,
                out_vis_tri_bda: fb.cluster_vis_pass1_buf.device_address,
                out_soft_tri_bda: fb.cluster_soft_tri_pass1_buf.device_address,
                out_vis_brick_bda: fb.brick_vis_unsorted_buf.device_address,
                out_soft_brick_bda: fb.brick_soft_unsorted_buf.device_address,
                hiz_bda,
                cluster_args_bda: c_args_bda,
                depth_buckets_bda,
                materials_bda: mat_bda,
                hiz_width: hiz_layout.mip0_width,
                hiz_height: hiz_layout.mip0_height,
                hiz_footer_offset: hiz_layout.footer_offset,
                max_vis_tri: GpuSceneCache::MAX_CLUSTERS as u32,
                max_vis_brick: GpuSceneCache::MAX_BRICK_JOBS as u32,
                pass_and_soft_cap: ((GpuSceneCache::MAX_SOFT_BRICKS as u32) << 1),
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
            // Official UE Depth-Bucket Prefix Sum (`RasterGroupDepthBlock`) + Front-to-Back Scatter!
            rdg.add_pass(
                "ClusterOccP1ToDepthSortBarrier",
                vec![],
                RdgPassKind::BufferBarrier {
                    barriers: vec![
                        make_bar(
                            c_args_handle,
                            vk::PipelineStageFlags2::DRAW_INDIRECT
                                | vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::INDIRECT_COMMAND_READ
                                | vk::AccessFlags2::SHADER_STORAGE_READ
                                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        ),
                        make_bar(
                            fb.brick_depth_buckets_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ
                                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        ),
                        make_bar(
                            fb.brick_vis_unsorted_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.brick_soft_unsorted_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                    ],
                },
                true,
            );
            let pref_p1 = DepthPrefixPush {
                depth_buckets_bda,
                base_block: 0,
                _pad0: 0,
            };
            rdg.add_pass(
                "BrickDepthPrefixPass1",
                vec![],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.brick_depth_prefix,
                    push_constants: bytemuck::bytes_of(&pref_p1).to_vec(),
                    groups: [2, 1, 1], // WG 0 = SW block 0, WG 1 = HW block 1
                },
                true,
            );
            rdg.add_pass(
                "BrickDepthPrefixP1ToScatterBarrier",
                vec![],
                RdgPassKind::BufferBarrier {
                    barriers: vec![make_bar(
                        fb.brick_depth_buckets_buf.handle,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_STORAGE_READ
                            | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    )],
                },
                true,
            );
            let scat_sw_p1 = DepthScatterPush {
                in_unsorted_bda: fb.brick_soft_unsorted_buf.device_address,
                out_sorted_bda: fb.brick_soft_pass1_buf.device_address,
                depth_buckets_bda,
                cluster_args_bda: c_args_bda,
                count_word_idx: 67,
                bucket_block: 0,
                max_items: GpuSceneCache::MAX_SOFT_BRICKS as u32,
                _pad0: 0,
            };
            rdg.add_pass(
                "BrickDepthScatterSW_Pass1",
                vec![],
                RdgPassKind::ComputeIndirect {
                    pipeline: env.gpu_scene.pipelines.brick_depth_scatter,
                    push_constants: bytemuck::bytes_of(&scat_sw_p1).to_vec(),
                    args_buffer: c_args_handle,
                    args_offset: 64 * 4, // args[64..67]
                },
                true,
            );
            let scat_hw_p1 = DepthScatterPush {
                in_unsorted_bda: fb.brick_vis_unsorted_buf.device_address,
                out_sorted_bda: fb.brick_vis_pass1_buf.device_address,
                depth_buckets_bda,
                cluster_args_bda: c_args_bda,
                count_word_idx: 85,
                bucket_block: 1,
                max_items: GpuSceneCache::MAX_BRICK_JOBS as u32,
                _pad0: 0,
            };
            rdg.add_pass(
                "BrickDepthScatterHW_Pass1",
                vec![],
                RdgPassKind::ComputeIndirect {
                    pipeline: env.gpu_scene.pipelines.brick_depth_scatter,
                    push_constants: bytemuck::bytes_of(&scat_hw_p1).to_vec(),
                    args_buffer: c_args_handle,
                    args_offset: 82 * 4, // args[82..85]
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
                            fb.cluster_soft_tri_pass1_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.brick_vis_pass1_buf.handle,
                            vk::PipelineStageFlags2::MESH_SHADER_EXT,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.brick_soft_pass1_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ),
                        make_bar(
                            fb.cluster_deferred_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ
                                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        ),
                    ],
                },
                true,
            );
        }

        // 2. PASS 1 Depth-Only VisBuffer64 Rasterization (Traditional + MeshShader Clusters + Large HW Bricks!)
        Self::record_geometry_pass(
            env,
            rdg,
            "VisibilityGeometryPass1",
            dep_id,
            slot,
            cam_bda,
            inst_bda,
            mat_bda,
            skin_bda,
            fb.visible_main_buf.device_address,
            vis64_bda,
            vt_table_bda,
            fb.indirect_main_buf.handle,
            true,
            0,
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

        // 2B. PASS 1 Compute SW Micro-Triangle (`<= 24 px`) + SW Voxel Brick (`<= 6.5 px`) Rasterizers!
        if inst_count > 0 && dag_active {
            Self::emit_soft_rast_passes(
                env,
                rdg,
                "ClusterSoftRastPass1",
                "BrickSoftRastPass1",
                cam_bda,
                inst_bda,
                skin_bda,
                fb.cluster_soft_tri_pass1_buf.device_address,
                fb.brick_soft_pass1_buf.device_address,
                vis64_handle,
                vis64_bda,
                c_args_handle,
                c_args_bda,
                95,
                92 * 4,
                67,
                256,
                0,
            );
        }

        // Ensure ALL Pass 1 VisBuffer64 writes (HW + SW) are visible to Mid-Frame Hi-Z & Pass 2!
        rdg.add_pass(
            "Vis64Pass1ReadyBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![BufferBarrierDesc {
                    buffer: vis64_handle,
                    offset: 0,
                    size: vk::WHOLE_SIZE,
                    src_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER
                        | vk::PipelineStageFlags2::COMPUTE_SHADER,
                    src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                    dst_access: vk::AccessFlags2::SHADER_STORAGE_READ
                        | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                }],
            },
            true,
        );

        // 3. Mid-Frame Reverse-Z Hi-Z Pyramid Build directly from unified VisBuffer64 (HW + SW Occluders!)
        Self::emit_hiz_build(env, rdg, cam_bda, false);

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
                // Stage 1-P2: Recover Pass-1 Hi-Z-occluded BVH8 subtrees against Mid-Frame Hi-Z (zero popping!)
                let recover_steps: [(
                    &'static str,
                    &engine_rhi_vulkan::GpuBuffer,
                    &engine_rhi_vulkan::GpuBuffer,
                    u32,
                    u32,
                ); 3] = [
                    (
                        "ClusterBvhRecover0",
                        &fb.bvh_deferred_buf,
                        &fb.bvh_nodes_a_buf,
                        112,
                        120,
                    ),
                    (
                        "ClusterBvhRecover1",
                        &fb.bvh_nodes_a_buf,
                        &fb.bvh_nodes_b_buf,
                        120,
                        124,
                    ),
                    (
                        "ClusterBvhRecover2",
                        &fb.bvh_nodes_b_buf,
                        &fb.bvh_nodes_a_buf,
                        124,
                        u32::MAX,
                    ),
                ];
                let num_recover = bvh_levels.min(3) as usize;
                for step in 0..num_recover {
                    let (pass_name, in_buf, out_buf, in_word, next_word) = recover_steps[step];
                    let out_word = if step + 1 < num_recover {
                        next_word
                    } else {
                        u32::MAX
                    };
                    let rec_pc = ClusterBvhPush {
                        camera_bda: cam_bda,
                        instances_bda: inst_bda,
                        skin_mats_bda: skin_bda,
                        in_nodes_bda: in_buf.device_address,
                        out_nodes_bda: out_buf.device_address,
                        out_candidates_bda: fb.cluster_deferred_buf.device_address,
                        cluster_args_bda: c_args_bda,
                        feedback_bda,
                        hiz_bda,
                        deferred_nodes_bda: 0,
                        in_args_word: in_word,
                        out_args_word: out_word,
                        max_out_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
                        max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
                        error_threshold_px: 1.65,
                        hiz_width: hiz_layout.mip0_width,
                        hiz_height: hiz_layout.mip0_height,
                        hiz_footer_offset: hiz_layout.footer_offset,
                        pass_mode: 1,
                        _pad0: 0,
                    };
                    rdg.add_pass(
                        pass_name,
                        vec![],
                        RdgPassKind::ComputeIndirect {
                            pipeline: env.gpu_scene.pipelines.cluster_bvh,
                            push_constants: bytemuck::bytes_of(&rec_pc).to_vec(),
                            args_buffer: c_args_handle,
                            args_offset: (in_word as u64) * 4,
                        },
                        true,
                    );
                    let mut rbars = vec![make_bar(
                        c_args_handle,
                        vk::PipelineStageFlags2::DRAW_INDIRECT
                            | vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::INDIRECT_COMMAND_READ
                            | vk::AccessFlags2::SHADER_STORAGE_READ
                            | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    )];
                    if step + 1 < num_recover {
                        rbars.push(make_bar(
                            out_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ));
                    } else {
                        rbars.push(make_bar(
                            fb.cluster_deferred_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ,
                        ));
                    }
                    rdg.add_pass(
                        "ClusterBvhRecoverBarrier",
                        vec![],
                        RdgPassKind::BufferBarrier { barriers: rbars },
                        true,
                    );
                }

                let depth_buckets_bda = fb.brick_depth_buckets_buf.device_address;
                let occ_p2 = ClusterOccPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    skin_mats_bda: skin_bda,
                    in_candidates_bda: fb.cluster_deferred_buf.device_address,
                    out_deferred_bda: fb.cluster_deferred_buf.device_address,
                    out_vis_tri_bda: fb.cluster_vis_pass2_buf.device_address,
                    out_soft_tri_bda: fb.cluster_soft_tri_pass2_buf.device_address,
                    out_vis_brick_bda: fb.brick_vis_unsorted_buf.device_address,
                    out_soft_brick_bda: fb.brick_soft_unsorted_buf.device_address,
                    hiz_bda,
                    cluster_args_bda: c_args_bda,
                    depth_buckets_bda,
                    materials_bda: mat_bda,
                    hiz_width: hiz_layout.mip0_width,
                    hiz_height: hiz_layout.mip0_height,
                    hiz_footer_offset: hiz_layout.footer_offset,
                    max_vis_tri: GpuSceneCache::MAX_CLUSTERS as u32,
                    max_vis_brick: GpuSceneCache::MAX_BRICK_JOBS as u32,
                    pass_and_soft_cap: ((GpuSceneCache::MAX_SOFT_BRICKS as u32) << 1) | 1,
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
                    "ClusterOccP2ToDepthSortBarrier",
                    vec![],
                    RdgPassKind::BufferBarrier {
                        barriers: vec![
                            make_bar(
                                c_args_handle,
                                vk::PipelineStageFlags2::DRAW_INDIRECT
                                    | vk::PipelineStageFlags2::COMPUTE_SHADER,
                                vk::AccessFlags2::INDIRECT_COMMAND_READ
                                    | vk::AccessFlags2::SHADER_STORAGE_READ
                                    | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                            ),
                            make_bar(
                                fb.brick_depth_buckets_buf.handle,
                                vk::PipelineStageFlags2::COMPUTE_SHADER,
                                vk::AccessFlags2::SHADER_STORAGE_READ
                                    | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                            ),
                            make_bar(
                                fb.brick_vis_unsorted_buf.handle,
                                vk::PipelineStageFlags2::COMPUTE_SHADER,
                                vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                            make_bar(
                                fb.brick_soft_unsorted_buf.handle,
                                vk::PipelineStageFlags2::COMPUTE_SHADER,
                                vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                        ],
                    },
                    true,
                );
                let pref_p2 = DepthPrefixPush {
                    depth_buckets_bda,
                    base_block: 2,
                    _pad0: 0,
                };
                rdg.add_pass(
                    "BrickDepthPrefixPass2",
                    vec![],
                    RdgPassKind::Compute {
                        pipeline: env.gpu_scene.pipelines.brick_depth_prefix,
                        push_constants: bytemuck::bytes_of(&pref_p2).to_vec(),
                        groups: [2, 1, 1], // WG 0 = SW block 2, WG 1 = HW block 3
                    },
                    true,
                );
                rdg.add_pass(
                    "BrickDepthPrefixP2ToScatterBarrier",
                    vec![],
                    RdgPassKind::BufferBarrier {
                        barriers: vec![make_bar(
                            fb.brick_depth_buckets_buf.handle,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_STORAGE_READ
                                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        )],
                    },
                    true,
                );
                let scat_sw_p2 = DepthScatterPush {
                    in_unsorted_bda: fb.brick_soft_unsorted_buf.device_address,
                    out_sorted_bda: fb.brick_soft_pass2_buf.device_address,
                    depth_buckets_bda,
                    cluster_args_bda: c_args_bda,
                    count_word_idx: 71,
                    bucket_block: 2,
                    max_items: GpuSceneCache::MAX_SOFT_BRICKS as u32,
                    _pad0: 0,
                };
                rdg.add_pass(
                    "BrickDepthScatterSW_Pass2",
                    vec![],
                    RdgPassKind::ComputeIndirect {
                        pipeline: env.gpu_scene.pipelines.brick_depth_scatter,
                        push_constants: bytemuck::bytes_of(&scat_sw_p2).to_vec(),
                        args_buffer: c_args_handle,
                        args_offset: 68 * 4, // args[68..71]
                    },
                    true,
                );
                let scat_hw_p2 = DepthScatterPush {
                    in_unsorted_bda: fb.brick_vis_unsorted_buf.device_address,
                    out_sorted_bda: fb.brick_vis_pass2_buf.device_address,
                    depth_buckets_bda,
                    cluster_args_bda: c_args_bda,
                    count_word_idx: 89,
                    bucket_block: 3,
                    max_items: GpuSceneCache::MAX_BRICK_JOBS as u32,
                    _pad0: 0,
                };
                rdg.add_pass(
                    "BrickDepthScatterHW_Pass2",
                    vec![],
                    RdgPassKind::ComputeIndirect {
                        pipeline: env.gpu_scene.pipelines.brick_depth_scatter,
                        push_constants: bytemuck::bytes_of(&scat_hw_p2).to_vec(),
                        args_buffer: c_args_handle,
                        args_offset: 86 * 4, // args[86..89]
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
                                    | vk::PipelineStageFlags2::MESH_SHADER_EXT
                                    | vk::PipelineStageFlags2::COMPUTE_SHADER,
                                vk::AccessFlags2::INDIRECT_COMMAND_READ
                                    | vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                            make_bar(
                                fb.cluster_vis_pass2_buf.handle,
                                vk::PipelineStageFlags2::MESH_SHADER_EXT,
                                vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                            make_bar(
                                fb.cluster_soft_tri_pass2_buf.handle,
                                vk::PipelineStageFlags2::COMPUTE_SHADER,
                                vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                            make_bar(
                                fb.brick_vis_pass2_buf.handle,
                                vk::PipelineStageFlags2::MESH_SHADER_EXT,
                                vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                            make_bar(
                                fb.brick_soft_pass2_buf.handle,
                                vk::PipelineStageFlags2::COMPUTE_SHADER,
                                vk::AccessFlags2::SHADER_STORAGE_READ,
                            ),
                        ],
                    },
                    true,
                );
            }

            // 5. PASS 2 Recovered Geometry Rasterization (Depth LOAD - zero popping!)
            Self::record_geometry_pass(
                env,
                rdg,
                "VisibilityGeometryPass2_Recovered",
                dep_id,
                slot,
                cam_bda,
                inst_bda,
                mat_bda,
                skin_bda,
                fb.visible_pass2_buf.device_address,
                vis64_bda,
                vt_table_bda,
                fb.indirect_pass2_buf.handle,
                false,
                1,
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

            // 5B. PASS 2 Compute SW Micro-Triangle + SW Voxel Brick Recovery!
            if dag_active {
                Self::emit_soft_rast_passes(
                    env,
                    rdg,
                    "ClusterSoftRastPass2_Recovered",
                    "BrickSoftRastPass2_Recovered",
                    cam_bda,
                    inst_bda,
                    skin_bda,
                    fb.cluster_soft_tri_pass2_buf.device_address,
                    fb.brick_soft_pass2_buf.device_address,
                    vis64_handle,
                    vis64_bda,
                    c_args_handle,
                    c_args_bda,
                    99,
                    96 * 4,
                    71,
                    272,
                    1,
                );
            }

            // Ensure ALL Pass 2 VisBuffer64 writes (HW + SW) are visible to Final Hi-Z & Material Shading!
            rdg.add_pass(
                "Vis64Pass2ReadyBarrier",
                vec![],
                RdgPassKind::BufferBarrier {
                    barriers: vec![BufferBarrierDesc {
                        buffer: vis64_handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER
                            | vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    }],
                },
                true,
            );

            // 6. Final Hi-Z Refresh from complete unified VisBuffer64 (Pass 1 + Pass 2, HW + SW) for Frame `N + 1`!
            Self::emit_hiz_build(env, rdg, cam_bda, true);
        }

        Ok(())
    }
}
