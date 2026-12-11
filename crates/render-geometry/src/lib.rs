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
    GpuSceneCache, RdgBufferId, RdgBufferUsage, RdgBuilder, RdgImageAccess, RdgImageId,
    RdgPassKind, RdgQueue, RdgUsage, RenderBlackboard, RenderModule, RenderStage, cluster_args,
    gpu_scene::DrawIndexedIndirectCmd, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{
    DynamicAttachmentDesc, DynamicRenderingPassDesc, MAX_FRAMES_IN_FLIGHT, SecondaryRecorder,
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
    pass_bit: u32,
}
const _: () = assert!(std::mem::size_of::<GeometryPush>() == 64);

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
    shadow_near_bricks_bda: u64,
    shadow_far_bricks_bda: u64,
    cluster_args_bda: u64,
    instance_count: u32,
    max_bvh_nodes: u32,
    max_candidates: u32,
    max_shadow_clusters: u32,
    max_shadow_bricks: u32,
    error_threshold_px: f32,
}
const _: () = assert!(std::mem::size_of::<ClusterInstPush>() == 104);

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
const _: () = assert!(std::mem::size_of::<ClusterBvhPush>() == 112);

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
    fn emit_hiz_build(
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        cam_bda: u64,
        vis64_buf: RdgBufferId,
        hiz_buf: RdgBufferId,
        is_final: bool,
    ) {
        let targets = &env.gpu_scene.targets;
        let layout = &targets.hiz_layout;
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
            rdg.add_pass_full(
                if is_final {
                    "HiZBuildFinal_Mip0"
                } else {
                    "HiZBuildMid_Mip0"
                },
                RdgQueue::Graphics,
                vec![],
                vec![
                    (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                    (hiz_buf, RdgBufferUsage::ComputeStorageWrite),
                ],
                RdgPassKind::Compute {
                    pipeline: hiz_pipe,
                    push_constants: bytemuck::bytes_of(&pc).to_vec(),
                    groups: [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                },
                false,
            );
        }

        // Mips 1..N down to 1×1 (+ camera view_proj & valid=1.0 footer on final 1×1 mip).
        // RDG automatically inserts exact per-mip `hiz_buf` Synchronization2 barriers!
        for m in 1..layout.mips.len() {
            let (src_w, src_h, src_off) = layout.mips[m - 1];
            let (dst_w, dst_h, dst_off) = layout.mips[m];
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
            rdg.add_pass_full(
                if is_final {
                    "HiZBuildFinal_Downsample"
                } else {
                    "HiZBuildMid_Downsample"
                },
                RdgQueue::Graphics,
                vec![],
                vec![(hiz_buf, RdgBufferUsage::ComputeStorageReadWrite)],
                RdgPassKind::Compute {
                    pipeline: hiz_pipe,
                    push_constants: bytemuck::bytes_of(&pc).to_vec(),
                    groups: [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                },
                false,
            );
        }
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
        buffer_accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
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
                    pass_bit,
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

        rdg.add_pass_full(
            pass_name,
            RdgQueue::Graphics,
            vec![RdgImageAccess::all(dep_id, RdgUsage::DepthAttachmentWrite)],
            buffer_accesses,
            RdgPassKind::GraphicsSecondary {
                rendering,
                secondary_cmds,
            },
            false,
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
        vis64_bda: u64,
        cluster_args_buf: vk::Buffer,
        cluster_args_bda: u64,
        tri_count_word: u32,
        tri_indirect_offset: u64,
        brick_count_word: u32,
        brick_indirect_offset: u64,
        pass_bit: u32,
        inst_buf_id: RdgBufferId,
        soft_tri_buf_id: RdgBufferId,
        soft_bricks_buf_id: RdgBufferId,
        vis64_buf_id: RdgBufferId,
        cluster_args_buf_id: RdgBufferId,
    ) {
        // 1. Compute SW Micro-Triangle Rasterizer (`<= 24 px` clusters, UE `SetupTriangle<256>`).
        // RDG automatically synchronizes HW Fragment `vis64_buf` writes -> SW Compute `InterlockedMax`!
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
        rdg.add_pass_full(
            tri_pass_name,
            RdgQueue::Graphics,
            vec![],
            vec![
                (inst_buf_id, RdgBufferUsage::ComputeStorageRead),
                (soft_tri_buf_id, RdgBufferUsage::ComputeStorageRead),
                (cluster_args_buf_id, RdgBufferUsage::IndirectAndComputeRead),
                (vis64_buf_id, RdgBufferUsage::ComputeAtomicOverlap),
            ],
            RdgPassKind::ComputeIndirect {
                pipeline: env.gpu_scene.pipelines.cluster_soft_rast,
                push_constants: bytemuck::bytes_of(&tri_soft_pc).to_vec(),
                args_buffer: cluster_args_buf,
                args_offset: tri_indirect_offset,
            },
            false,
        );

        // 2. Compute SW Small/Distant `4×4×4` Voxel Brick Rasterizer (`<= 6.5 px` bricks!).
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
        rdg.add_pass_full(
            brick_pass_name,
            RdgQueue::Graphics,
            vec![],
            vec![
                (inst_buf_id, RdgBufferUsage::ComputeStorageRead),
                (soft_bricks_buf_id, RdgBufferUsage::ComputeStorageRead),
                (
                    cluster_args_buf_id,
                    RdgBufferUsage::IndirectAndComputeReadWrite,
                ),
                (vis64_buf_id, RdgBufferUsage::ComputeAtomicOverlap),
            ],
            RdgPassKind::ComputeIndirect {
                pipeline: env.gpu_scene.pipelines.brick_soft_rast,
                push_constants: bytemuck::bytes_of(&brick_soft_pc).to_vec(),
                args_buffer: cluster_args_buf,
                args_offset: brick_indirect_offset,
            },
            false,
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

        // First-class RDG buffer handles (eliminating ALL 20 manual BufferBarrier passes!)
        let inst_buf = rdg.track_buffer(env.gpu_scene.instances_gpu_buf.handle);
        let vis64_buf = rdg.track_buffer(vis64_handle);
        let hiz_buf = rdg.track_buffer(env.gpu_scene.targets.hiz_pyramid_buf.handle);
        let depth_buckets_buf = rdg.track_buffer(fb.brick_depth_buckets_buf.handle);
        let feedback_buf = rdg.track_buffer(fb.feedback_buf.handle);
        let c_args_buf = rdg.track_buffer(c_args_handle);
        let vsm_wanted_buf = rdg.track_buffer(fb.vsm_wanted_buf.handle);
        let ind_main_buf = rdg.track_buffer(fb.indirect_main_buf.handle);
        let ind_near_buf = rdg.track_buffer(fb.indirect_near_buf.handle);
        let ind_far_buf = rdg.track_buffer(fb.indirect_far_buf.handle);
        let ind_p2_buf = rdg.track_buffer(fb.indirect_pass2_buf.handle);
        let vis_main_buf = rdg.track_buffer(fb.visible_main_buf.handle);
        let vis_near_buf = rdg.track_buffer(fb.visible_near_buf.handle);
        let vis_far_buf = rdg.track_buffer(fb.visible_far_buf.handle);
        let vis_p2_buf = rdg.track_buffer(fb.visible_pass2_buf.handle);
        let deferred_occ_buf = rdg.track_buffer(fb.deferred_occ_buf.handle);
        let bvh_a_buf = rdg.track_buffer(fb.bvh_nodes_a_buf.handle);
        let bvh_b_buf = rdg.track_buffer(fb.bvh_nodes_b_buf.handle);
        let bvh_def_buf = rdg.track_buffer(fb.bvh_deferred_buf.handle);
        let cl_cand_buf = rdg.track_buffer(fb.cluster_candidates_buf.handle);
        let cl_def_buf = rdg.track_buffer(fb.cluster_deferred_buf.handle);
        let cl_vis_p1_buf = rdg.track_buffer(fb.cluster_vis_pass1_buf.handle);
        let cl_vis_p2_buf = rdg.track_buffer(fb.cluster_vis_pass2_buf.handle);
        let cl_soft_p1_buf = rdg.track_buffer(fb.cluster_soft_tri_pass1_buf.handle);
        let cl_soft_p2_buf = rdg.track_buffer(fb.cluster_soft_tri_pass2_buf.handle);
        let brk_vis_unsorted_buf = rdg.track_buffer(fb.brick_vis_unsorted_buf.handle);
        let brk_soft_unsorted_buf = rdg.track_buffer(fb.brick_soft_unsorted_buf.handle);
        let brk_vis_p1_buf = rdg.track_buffer(fb.brick_vis_pass1_buf.handle);
        let brk_vis_p2_buf = rdg.track_buffer(fb.brick_vis_pass2_buf.handle);
        let brk_soft_p1_buf = rdg.track_buffer(fb.brick_soft_pass1_buf.handle);
        let brk_soft_p2_buf = rdg.track_buffer(fb.brick_soft_pass2_buf.handle);
        let sh_near_cl_buf = rdg.track_buffer(fb.shadow_near_clusters_buf.handle);
        let sh_far_cl_buf = rdg.track_buffer(fb.shadow_far_clusters_buf.handle);
        let sh_near_brk_buf = rdg.track_buffer(fb.shadow_near_bricks_buf.handle);
        let sh_far_brk_buf = rdg.track_buffer(fb.shadow_far_bricks_buf.handle);
        let geom_fb_hash_buf = rdg.track_buffer(fb.geom_feedback_hash_buf.handle);
        let geom_fb_compact_buf = rdg.track_buffer(fb.geom_feedback_compact_buf.handle);
        let geom_used_bits_buf = rdg.track_buffer(fb.geom_page_used_bits_buf.handle);

        // 0A. Persistent `GpuOnly` GPUScene Dirty-Scatter (scatters ONLY changed 96B instances!)
        if dirty_patches > 0 {
            let sc_pc = ScatterPush {
                patches_bda: fb.dirty_patches_buf.device_address,
                instances_bda: inst_bda,
                patch_count: dirty_patches,
                max_instances: GpuSceneCache::MAX_INSTANCES as u32,
            };
            rdg.add_pass_full(
                "GpuSceneDirtyScatterPass",
                RdgQueue::Graphics,
                vec![],
                vec![(inst_buf, RdgBufferUsage::ComputeStorageWrite)],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.gpu_scene_scatter,
                    push_constants: bytemuck::bytes_of(&sc_pc).to_vec(),
                    groups: [dirty_patches.div_ceil(64), 1, 1],
                },
                false,
            );
            rdg.mark_external_buffer_output(inst_buf);
        }

        // 0. Fast GPU-side zero-clear (`vkCmdFillBuffer`) of `vis64_buf` + `GpuOnly` VRAM atomic/args buffers!
        // RDG automatically inserts exact TRANSFER -> consumer Synchronization2 barriers!
        rdg.add_pass_full(
            "ClearVisBuffer64",
            RdgQueue::Graphics,
            vec![],
            vec![(vis64_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: vis64_handle,
                value: 0,
            },
            false,
        );
        rdg.add_pass_full(
            "ClearBrickDepthBucketsBuf",
            RdgQueue::Graphics,
            vec![],
            vec![(depth_buckets_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.brick_depth_buckets_buf.handle,
                value: 0,
            },
            false,
        );
        rdg.add_pass_full(
            "ClearGpuFeedbackBuf",
            RdgQueue::Graphics,
            vec![],
            vec![(feedback_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.feedback_buf.handle,
                value: 0,
            },
            false,
        );
        rdg.add_pass_full(
            "ClearClusterArgsBuf",
            RdgQueue::Graphics,
            vec![],
            vec![(c_args_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: c_args_handle,
                value: 0,
            },
            false,
        );
        rdg.add_pass_full(
            "ClearVsmWantedBuf",
            RdgQueue::Graphics,
            vec![],
            vec![(vsm_wanted_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.vsm_wanted_buf.handle,
                value: 0,
            },
            false,
        );
        rdg.add_pass_full(
            "ClearGeomFbHashBuf",
            RdgQueue::Graphics,
            vec![],
            vec![(geom_fb_hash_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.geom_feedback_hash_buf.handle,
                value: 0,
            },
            false,
        );
        rdg.add_pass_full(
            "ClearGeomFbCompactBuf",
            RdgQueue::Graphics,
            vec![],
            vec![(geom_fb_compact_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.geom_feedback_compact_buf.handle,
                value: 0,
            },
            false,
        );
        rdg.add_pass_full(
            "ClearGeomUsedBitsBuf",
            RdgQueue::Graphics,
            vec![],
            vec![(geom_used_bits_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.geom_page_used_bits_buf.handle,
                value: 0,
            },
            false,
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
            rdg.add_pass_full(
                "GpuCullPass1_FrustumAndPrevHiZ",
                RdgQueue::Graphics,
                vec![],
                vec![
                    (inst_buf, RdgBufferUsage::ComputeStorageRead),
                    (hiz_buf, RdgBufferUsage::ComputeStorageRead),
                    (ind_main_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    (ind_near_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    (ind_far_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    (vis_main_buf, RdgBufferUsage::ComputeStorageWrite),
                    (vis_near_buf, RdgBufferUsage::ComputeStorageWrite),
                    (vis_far_buf, RdgBufferUsage::ComputeStorageWrite),
                    (deferred_occ_buf, RdgBufferUsage::ComputeStorageWrite),
                    (feedback_buf, RdgBufferUsage::ComputeStorageReadWrite),
                ],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.cull_frustum,
                    push_constants: bytemuck::bytes_of(&cull_p1).to_vec(),
                    groups: [inst_count.div_ceil(64), 1, 1],
                },
                false,
            );
        }

        // 1B. Nanite Cluster DAG + 8-Way Level-by-Level Indirect BVH + Per-Cluster Hi-Z Pass 1!
        const DAG_ERROR_THRESHOLD_PX: f32 = 1.65;
        if inst_count > 0 && dag_active {
            // Stage 0: Seed BVH root nodes + Universal O(1) Root-Cut Early-Term + Unified BVH8 Shadow Traversal
            let seed_pc = ClusterInstPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                bvh_nodes_0_bda: fb.bvh_nodes_a_buf.device_address,
                out_candidates_bda: fb.cluster_candidates_buf.device_address,
                shadow_near_buf_bda: fb.shadow_near_clusters_buf.device_address,
                shadow_far_buf_bda: fb.shadow_far_clusters_buf.device_address,
                shadow_near_bricks_bda: fb.shadow_near_bricks_buf.device_address,
                shadow_far_bricks_bda: fb.shadow_far_bricks_buf.device_address,
                cluster_args_bda: c_args_bda,
                instance_count: inst_count,
                max_bvh_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
                max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
                max_shadow_clusters: GpuSceneCache::MAX_SHADOW_CLUSTERS as u32,
                max_shadow_bricks: GpuSceneCache::MAX_SHADOW_BRICKS as u32,
                error_threshold_px: DAG_ERROR_THRESHOLD_PX,
            };
            rdg.add_pass_full(
                "ClusterInstancesSeedPass",
                RdgQueue::Graphics,
                vec![],
                vec![
                    (inst_buf, RdgBufferUsage::ComputeStorageRead),
                    (bvh_a_buf, RdgBufferUsage::ComputeStorageWrite),
                    (cl_cand_buf, RdgBufferUsage::ComputeStorageWrite),
                    (sh_near_cl_buf, RdgBufferUsage::ComputeStorageWrite),
                    (sh_far_cl_buf, RdgBufferUsage::ComputeStorageWrite),
                    (sh_near_brk_buf, RdgBufferUsage::ComputeStorageWrite),
                    (sh_far_brk_buf, RdgBufferUsage::ComputeStorageWrite),
                    (c_args_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    (geom_used_bits_buf, RdgBufferUsage::ComputeAtomicOverlap),
                ],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.cluster_instances,
                    push_constants: bytemuck::bytes_of(&seed_pc).to_vec(),
                    groups: [inst_count.div_ceil(64), 1, 1],
                },
                false,
            );

            // Stage 1: Adaptive Multi-Level (`1..8`) 8-Way Indirect BVH Traversal + Node-Level Hi-Z Culling!
            const BVH_ARG_WORDS: [u32; 8] = [
                cluster_args::BVH_PING_A,
                cluster_args::BVH_PING_B,
                cluster_args::BVH_PASS2_A,
                cluster_args::BVH_PASS2_B,
                104,
                108,
                132,
                136,
            ];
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
                let (in_buf, out_buf, in_buf_id, out_buf_id) = if lvl % 2 == 0 {
                    (&fb.bvh_nodes_a_buf, &fb.bvh_nodes_b_buf, bvh_a_buf, bvh_b_buf)
                } else {
                    (&fb.bvh_nodes_b_buf, &fb.bvh_nodes_a_buf, bvh_b_buf, bvh_a_buf)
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
                    error_threshold_px: DAG_ERROR_THRESHOLD_PX,
                    hiz_width: hiz_layout.mip0_width,
                    hiz_height: hiz_layout.mip0_height,
                    hiz_footer_offset: hiz_layout.footer_offset,
                    pass_mode: 0,
                    _pad0: 0,
                };
                let mut bvh_bufs = vec![
                    (inst_buf, RdgBufferUsage::ComputeStorageRead),
                    (in_buf_id, RdgBufferUsage::ComputeStorageRead),
                    (cl_cand_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    (c_args_buf, RdgBufferUsage::IndirectAndComputeReadWrite),
                    (geom_fb_hash_buf, RdgBufferUsage::ComputeAtomicOverlap),
                    (geom_fb_compact_buf, RdgBufferUsage::ComputeAtomicOverlap),
                    (geom_used_bits_buf, RdgBufferUsage::ComputeAtomicOverlap),
                ];
                if !is_last {
                    bvh_bufs.push((out_buf_id, RdgBufferUsage::ComputeStorageWrite));
                }
                if allow_node_hiz {
                    bvh_bufs.push((hiz_buf, RdgBufferUsage::ComputeStorageRead));
                    bvh_bufs.push((bvh_def_buf, RdgBufferUsage::ComputeStorageReadWrite));
                }
                rdg.add_pass_full(
                    BVH_PASS_NAMES[lvl as usize],
                    RdgQueue::Graphics,
                    vec![],
                    bvh_bufs,
                    RdgPassKind::ComputeIndirect {
                        pipeline: env.gpu_scene.pipelines.cluster_bvh,
                        push_constants: bytemuck::bytes_of(&bvh_pc).to_vec(),
                        args_buffer: c_args_handle,
                        args_offset: (in_word as u64) * 4,
                    },
                    false,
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
            rdg.add_pass_full(
                "ClusterOcclusionPass1",
                RdgQueue::Graphics,
                vec![],
                vec![
                    (inst_buf, RdgBufferUsage::ComputeStorageRead),
                    (cl_cand_buf, RdgBufferUsage::ComputeStorageRead),
                    (hiz_buf, RdgBufferUsage::ComputeStorageRead),
                    (cl_def_buf, RdgBufferUsage::ComputeStorageWrite),
                    (cl_vis_p1_buf, RdgBufferUsage::ComputeStorageWrite),
                    (cl_soft_p1_buf, RdgBufferUsage::ComputeStorageWrite),
                    (brk_vis_unsorted_buf, RdgBufferUsage::ComputeStorageWrite),
                    (brk_soft_unsorted_buf, RdgBufferUsage::ComputeStorageWrite),
                    (depth_buckets_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    (c_args_buf, RdgBufferUsage::IndirectAndComputeReadWrite),
                ],
                RdgPassKind::ComputeIndirect {
                    pipeline: env.gpu_scene.pipelines.cluster_occlusion,
                    push_constants: bytemuck::bytes_of(&occ_p1).to_vec(),
                    args_buffer: c_args_handle,
                    args_offset: (cluster_args::CAND_PASS1 as u64) * 4,
                },
                false,
            );
            // Official UE Depth-Bucket Prefix Sum (`RasterGroupDepthBlock`) + Front-to-Back Scatter!
            let pref_p1 = DepthPrefixPush {
                depth_buckets_bda,
                base_block: 0,
                _pad0: 0,
            };
            rdg.add_pass_full(
                "BrickDepthPrefixPass1",
                RdgQueue::Graphics,
                vec![],
                vec![(depth_buckets_buf, RdgBufferUsage::ComputeStorageReadWrite)],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.brick_depth_prefix,
                    push_constants: bytemuck::bytes_of(&pref_p1).to_vec(),
                    groups: [2, 1, 1], // WG 0 = SW block 0, WG 1 = HW block 1
                },
                false,
            );
            let scat_sw_p1 = DepthScatterPush {
                in_unsorted_bda: fb.brick_soft_unsorted_buf.device_address,
                out_sorted_bda: fb.brick_soft_pass1_buf.device_address,
                depth_buckets_bda,
                cluster_args_bda: c_args_bda,
                count_word_idx: cluster_args::SW_BRICK_PASS1 + 3,
                bucket_block: 0,
                max_items: GpuSceneCache::MAX_SOFT_BRICKS as u32,
                _pad0: 0,
            };
            rdg.add_pass_full(
                "BrickDepthScatterSW_Pass1",
                RdgQueue::Graphics,
                vec![],
                vec![
                    (brk_soft_unsorted_buf, RdgBufferUsage::ComputeStorageRead),
                    (brk_soft_p1_buf, RdgBufferUsage::ComputeStorageWrite),
                    (depth_buckets_buf, RdgBufferUsage::ComputeAtomicOverlap),
                    (c_args_buf, RdgBufferUsage::IndirectAndComputeRead),
                ],
                RdgPassKind::ComputeIndirect {
                    pipeline: env.gpu_scene.pipelines.brick_depth_scatter,
                    push_constants: bytemuck::bytes_of(&scat_sw_p1).to_vec(),
                    args_buffer: c_args_handle,
                    args_offset: (cluster_args::SW_BRICK_PASS1 as u64) * 4,
                },
                false,
            );
            let scat_hw_p1 = DepthScatterPush {
                in_unsorted_bda: fb.brick_vis_unsorted_buf.device_address,
                out_sorted_bda: fb.brick_vis_pass1_buf.device_address,
                depth_buckets_bda,
                cluster_args_bda: c_args_bda,
                count_word_idx: cluster_args::HW_BRICK_SCATTER_P1 + 3,
                bucket_block: 1,
                max_items: GpuSceneCache::MAX_BRICK_JOBS as u32,
                _pad0: 0,
            };
            rdg.add_pass_full(
                "BrickDepthScatterHW_Pass1",
                RdgQueue::Graphics,
                vec![],
                vec![
                    (brk_vis_unsorted_buf, RdgBufferUsage::ComputeStorageRead),
                    (brk_vis_p1_buf, RdgBufferUsage::ComputeStorageWrite),
                    (depth_buckets_buf, RdgBufferUsage::ComputeAtomicOverlap),
                    (c_args_buf, RdgBufferUsage::IndirectAndComputeRead),
                ],
                RdgPassKind::ComputeIndirect {
                    pipeline: env.gpu_scene.pipelines.brick_depth_scatter,
                    push_constants: bytemuck::bytes_of(&scat_hw_p1).to_vec(),
                    args_buffer: c_args_handle,
                    args_offset: (cluster_args::HW_BRICK_SCATTER_P1 as u64) * 4,
                },
                false,
            );
        }

        // 2. PASS 1 Depth-Only VisBuffer64 Rasterization (Traditional + MeshShader Clusters + Large HW Bricks!)
        let mut p1_bufs = vec![
            (inst_buf, RdgBufferUsage::GraphicsStorageRead),
            (vis64_buf, RdgBufferUsage::GraphicsStorageReadWrite),
        ];
        if has_trad {
            p1_bufs.push((ind_main_buf, RdgBufferUsage::IndirectArgsRead));
            p1_bufs.push((vis_main_buf, RdgBufferUsage::GraphicsStorageRead));
        }
        if dag_active {
            p1_bufs.push((c_args_buf, RdgBufferUsage::IndirectAndGraphicsRead));
            p1_bufs.push((cl_vis_p1_buf, RdgBufferUsage::GraphicsStorageRead));
            p1_bufs.push((brk_vis_p1_buf, RdgBufferUsage::GraphicsStorageRead));
        }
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
            cluster_args::HW_TRI_PASS1 + 3,
            (cluster_args::HW_TRI_PASS1 as u64) * 4,
            cluster_args::HW_BRICK_PASS1 + 3,
            (cluster_args::HW_BRICK_PASS1 as u64) * 4,
            p1_bufs,
        );

        // 2B. PASS 1 Compute SW Micro-Triangle + SW Voxel Brick Rasterizers!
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
                vis64_bda,
                c_args_handle,
                c_args_bda,
                cluster_args::SW_TRI_PASS1 + 3,
                (cluster_args::SW_TRI_PASS1 as u64) * 4,
                cluster_args::SW_BRICK_PASS1 + 3,
                (cluster_args::SW_BRICK_PASS1 as u64) * 4,
                0,
                inst_buf,
                cl_soft_p1_buf,
                brk_soft_p1_buf,
                vis64_buf,
                c_args_buf,
            );
        }

        // 3. Mid-Frame Reverse-Z Hi-Z Pyramid Build directly from unified VisBuffer64 (HW + SW Occluders!)
        Self::emit_hiz_build(env, rdg, cam_bda, vis64_buf, hiz_buf, false);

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
                rdg.add_pass_full(
                    "GpuCullPass2_RecoverDisoccluded",
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (inst_buf, RdgBufferUsage::ComputeStorageRead),
                        (hiz_buf, RdgBufferUsage::ComputeStorageRead),
                        (deferred_occ_buf, RdgBufferUsage::ComputeStorageRead),
                        (ind_p2_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (vis_p2_buf, RdgBufferUsage::ComputeStorageWrite),
                        (feedback_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    ],
                    RdgPassKind::Compute {
                        pipeline: env.gpu_scene.pipelines.cull_frustum,
                        push_constants: bytemuck::bytes_of(&cull_p2).to_vec(),
                        groups: [inst_count.div_ceil(64), 1, 1],
                    },
                    false,
                );
            }

            if dag_active {
                // Stage 1-P2: Recover Pass-1 Hi-Z-occluded BVH8 subtrees against Mid-Frame Hi-Z (zero popping!)
                let recover_steps: [(
                    &'static str,
                    &engine_rhi_vulkan::GpuBuffer,
                    &engine_rhi_vulkan::GpuBuffer,
                    RdgBufferId,
                    RdgBufferId,
                    u32,
                    u32,
                ); 3] = [
                    (
                        "ClusterBvhRecover0",
                        &fb.bvh_deferred_buf,
                        &fb.bvh_nodes_a_buf,
                        bvh_def_buf,
                        bvh_a_buf,
                        112,
                        120,
                    ),
                    (
                        "ClusterBvhRecover1",
                        &fb.bvh_nodes_a_buf,
                        &fb.bvh_nodes_b_buf,
                        bvh_a_buf,
                        bvh_b_buf,
                        120,
                        124,
                    ),
                    (
                        "ClusterBvhRecover2",
                        &fb.bvh_nodes_b_buf,
                        &fb.bvh_nodes_a_buf,
                        bvh_b_buf,
                        bvh_a_buf,
                        124,
                        u32::MAX,
                    ),
                ];
                let num_recover = bvh_levels.min(3) as usize;
                for step in 0..num_recover {
                    let (pass_name, in_buf, out_buf, in_buf_id, out_buf_id, in_word, next_word) =
                        recover_steps[step];
                    let is_last_rec = step + 1 >= num_recover;
                    let out_word = if !is_last_rec { next_word } else { u32::MAX };
                    let rec_pc = ClusterBvhPush {
                        camera_bda: cam_bda,
                        instances_bda: inst_bda,
                        skin_mats_bda: skin_bda,
                        in_nodes_bda: in_buf.device_address,
                        out_nodes_bda: out_buf.device_address,
                        out_candidates_bda: fb.cluster_deferred_buf.device_address,
                        cluster_args_bda: c_args_bda,
                        hiz_bda,
                        deferred_nodes_bda: 0,
                        in_args_word: in_word,
                        out_args_word: out_word,
                        max_out_nodes: GpuSceneCache::MAX_BVH_QUEUE as u32,
                        max_candidates: GpuSceneCache::MAX_CLUSTERS as u32,
                        error_threshold_px: DAG_ERROR_THRESHOLD_PX,
                        hiz_width: hiz_layout.mip0_width,
                        hiz_height: hiz_layout.mip0_height,
                        hiz_footer_offset: hiz_layout.footer_offset,
                        pass_mode: 1,
                        _pad0: 0,
                    };
                    let mut rec_bufs = vec![
                        (inst_buf, RdgBufferUsage::ComputeStorageRead),
                        (hiz_buf, RdgBufferUsage::ComputeStorageRead),
                        (in_buf_id, RdgBufferUsage::ComputeStorageRead),
                        (cl_def_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (c_args_buf, RdgBufferUsage::IndirectAndComputeReadWrite),
                        (geom_fb_hash_buf, RdgBufferUsage::ComputeAtomicOverlap),
                        (geom_fb_compact_buf, RdgBufferUsage::ComputeAtomicOverlap),
                        (geom_used_bits_buf, RdgBufferUsage::ComputeAtomicOverlap),
                    ];
                    if !is_last_rec {
                        rec_bufs.push((out_buf_id, RdgBufferUsage::ComputeStorageWrite));
                    }
                    rdg.add_pass_full(
                        pass_name,
                        RdgQueue::Graphics,
                        vec![],
                        rec_bufs,
                        RdgPassKind::ComputeIndirect {
                            pipeline: env.gpu_scene.pipelines.cluster_bvh,
                            push_constants: bytemuck::bytes_of(&rec_pc).to_vec(),
                            args_buffer: c_args_handle,
                            args_offset: (in_word as u64) * 4,
                        },
                        false,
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
                rdg.add_pass_full(
                    "ClusterOcclusionPass2_Recover",
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (inst_buf, RdgBufferUsage::ComputeStorageRead),
                        (hiz_buf, RdgBufferUsage::ComputeStorageRead),
                        (cl_def_buf, RdgBufferUsage::ComputeStorageRead),
                        (cl_vis_p2_buf, RdgBufferUsage::ComputeStorageWrite),
                        (cl_soft_p2_buf, RdgBufferUsage::ComputeStorageWrite),
                        (brk_vis_unsorted_buf, RdgBufferUsage::ComputeStorageWrite),
                        (brk_soft_unsorted_buf, RdgBufferUsage::ComputeStorageWrite),
                        (depth_buckets_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (c_args_buf, RdgBufferUsage::IndirectAndComputeReadWrite),
                    ],
                    RdgPassKind::ComputeIndirect {
                        pipeline: env.gpu_scene.pipelines.cluster_occlusion,
                        push_constants: bytemuck::bytes_of(&occ_p2).to_vec(),
                        args_buffer: c_args_handle,
                        args_offset: (cluster_args::CAND_PASS2 as u64) * 4,
                    },
                    false,
                );
                let pref_p2 = DepthPrefixPush {
                    depth_buckets_bda,
                    base_block: 2,
                    _pad0: 0,
                };
                rdg.add_pass_full(
                    "BrickDepthPrefixPass2",
                    RdgQueue::Graphics,
                    vec![],
                    vec![(depth_buckets_buf, RdgBufferUsage::ComputeStorageReadWrite)],
                    RdgPassKind::Compute {
                        pipeline: env.gpu_scene.pipelines.brick_depth_prefix,
                        push_constants: bytemuck::bytes_of(&pref_p2).to_vec(),
                        groups: [2, 1, 1], // WG 0 = SW block 2, WG 1 = HW block 3
                    },
                    false,
                );
                let scat_sw_p2 = DepthScatterPush {
                    in_unsorted_bda: fb.brick_soft_unsorted_buf.device_address,
                    out_sorted_bda: fb.brick_soft_pass2_buf.device_address,
                    depth_buckets_bda,
                    cluster_args_bda: c_args_bda,
                    count_word_idx: cluster_args::SW_BRICK_PASS2 + 3,
                    bucket_block: 2,
                    max_items: GpuSceneCache::MAX_SOFT_BRICKS as u32,
                    _pad0: 0,
                };
                rdg.add_pass_full(
                    "BrickDepthScatterSW_Pass2",
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (brk_soft_unsorted_buf, RdgBufferUsage::ComputeStorageRead),
                        (brk_soft_p2_buf, RdgBufferUsage::ComputeStorageWrite),
                        (depth_buckets_buf, RdgBufferUsage::ComputeAtomicOverlap),
                        (c_args_buf, RdgBufferUsage::IndirectAndComputeRead),
                    ],
                    RdgPassKind::ComputeIndirect {
                        pipeline: env.gpu_scene.pipelines.brick_depth_scatter,
                        push_constants: bytemuck::bytes_of(&scat_sw_p2).to_vec(),
                        args_buffer: c_args_handle,
                        args_offset: (cluster_args::SW_BRICK_PASS2 as u64) * 4,
                    },
                    false,
                );
                let scat_hw_p2 = DepthScatterPush {
                    in_unsorted_bda: fb.brick_vis_unsorted_buf.device_address,
                    out_sorted_bda: fb.brick_vis_pass2_buf.device_address,
                    depth_buckets_bda,
                    cluster_args_bda: c_args_bda,
                    count_word_idx: cluster_args::HW_BRICK_SCATTER_P2 + 3,
                    bucket_block: 3,
                    max_items: GpuSceneCache::MAX_BRICK_JOBS as u32,
                    _pad0: 0,
                };
                rdg.add_pass_full(
                    "BrickDepthScatterHW_Pass2",
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (brk_vis_unsorted_buf, RdgBufferUsage::ComputeStorageRead),
                        (brk_vis_p2_buf, RdgBufferUsage::ComputeStorageWrite),
                        (depth_buckets_buf, RdgBufferUsage::ComputeAtomicOverlap),
                        (c_args_buf, RdgBufferUsage::IndirectAndComputeRead),
                    ],
                    RdgPassKind::ComputeIndirect {
                        pipeline: env.gpu_scene.pipelines.brick_depth_scatter,
                        push_constants: bytemuck::bytes_of(&scat_hw_p2).to_vec(),
                        args_buffer: c_args_handle,
                        args_offset: (cluster_args::HW_BRICK_SCATTER_P2 as u64) * 4,
                    },
                    false,
                );
            }

            // 5. PASS 2 Recovered Geometry Rasterization (Depth LOAD - zero popping!)
            let mut p2_bufs = vec![
                (inst_buf, RdgBufferUsage::GraphicsStorageRead),
                (vis64_buf, RdgBufferUsage::GraphicsStorageReadWrite),
            ];
            if has_trad {
                p2_bufs.push((ind_p2_buf, RdgBufferUsage::IndirectArgsRead));
                p2_bufs.push((vis_p2_buf, RdgBufferUsage::GraphicsStorageRead));
            }
            if dag_active {
                p2_bufs.push((c_args_buf, RdgBufferUsage::IndirectAndGraphicsRead));
                p2_bufs.push((cl_vis_p2_buf, RdgBufferUsage::GraphicsStorageRead));
                p2_bufs.push((brk_vis_p2_buf, RdgBufferUsage::GraphicsStorageRead));
            }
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
                cluster_args::HW_TRI_PASS2 + 3,
                (cluster_args::HW_TRI_PASS2 as u64) * 4,
                cluster_args::HW_BRICK_PASS2 + 3,
                (cluster_args::HW_BRICK_PASS2 as u64) * 4,
                p2_bufs,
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
                    vis64_bda,
                    c_args_handle,
                    c_args_bda,
                    cluster_args::SW_TRI_PASS2 + 3,
                    (cluster_args::SW_TRI_PASS2 as u64) * 4,
                    cluster_args::SW_BRICK_PASS2 + 3,
                    (cluster_args::SW_BRICK_PASS2 as u64) * 4,
                    1,
                    inst_buf,
                    cl_soft_p2_buf,
                    brk_soft_p2_buf,
                    vis64_buf,
                    c_args_buf,
                );
            }

            // 6. Final Hi-Z Refresh from complete unified VisBuffer64 (Pass 1 + Pass 2, HW + SW) for Frame `N + 1`!
            Self::emit_hiz_build(env, rdg, cam_bda, vis64_buf, hiz_buf, true);
        }

        // Preserve persistent next-frame Hi-Z pyramid & GPU telemetry counters against Dead-Pass Culling
        rdg.mark_external_buffer_output(hiz_buf);
        Ok(())
    }
}
