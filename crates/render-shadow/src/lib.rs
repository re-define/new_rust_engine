//! Directional VSM with page-filtered DAG traversal and direct physical depth writes.
//! Five clipmaps share a static/dynamic depth pool. A separate distant cascade
//! covers the horizon and samples without an allocated virtual page.

use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    RdgBufferId, RdgBufferUsage, RdgBuilder, RdgImageAccess, RdgImageId, RdgPassKind, RdgQueue,
    RdgUsage, RenderBlackboard, ShadowAlgorithm, cluster_args,
    gpu_scene::{DrawBatch, DrawIndexedIndirectCmd, GpuSceneCache},
    modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{DynamicAttachmentDesc, DynamicRenderingPassDesc, MAX_FRAMES_IN_FLIGHT};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VsmRaster {
    frame: u64,
    mapping: u64,
    depth: u64,
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ShadowCullPush {
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    shadow_near_buf_bda: u64,
    shadow_far_buf_bda: u64,
    shadow_near_bricks_bda: u64,
    shadow_far_bricks_bda: u64,
    cluster_args_bda: u64,
    frame_bda: u64,
    mapping_bda: u64,
    instance_count: u32,
    max_shadow_clusters: u32,
    max_shadow_brick_jobs: u32,
    retry: u32,
    tags_bda: u64,
    stats_bda: u64,
    wanted_bda: u64,
}
const _: () = assert!(std::mem::size_of::<ShadowCullPush>() == 120);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ShadowDepthPush {
    raster: VsmRaster,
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
    raster: VsmRaster,
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    shadow_clusters_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    capacity: u32,
    _pad: u32,
    cascade_idx: u32,
}
const _: () = assert!(std::mem::size_of::<ClusterShadowPush>() == 80);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct BrickShadowPush {
    raster: VsmRaster,
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    shadow_bricks_bda: u64,
    cluster_args_bda: u64,
    count_word_idx: u32,
    capacity: u32,
    _pad: u32,
    shadow_res: u32,
}
const _: () = assert!(std::mem::size_of::<BrickShadowPush>() == 80);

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
struct VsmTilePush {
    dirty_bda: u64,
    depth_bda: u64,
    pool_slot: u32,
    _pad: u32,
}
const _: () = assert!(std::mem::size_of::<VsmTilePush>() == 24);
const _: () = assert!(std::mem::size_of::<ShadowDepthPush>() == 64);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ShadowMaskPush {
    camera_bda: u64,
    vsm_frame_bda: u64,
    vsm_mapping_bda: u64,
    vis64_bda: u64,
    gbuf_nrm_slot: u32,
    inv_shadow_far_res: f32,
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
        smap_id: Option<RdgImageId>,
        raster: VsmRaster,
        casters: &[DrawBatch],
        indirect_buf: vk::Buffer,
        visible_bda: u64,
        cam_bda: u64,
        inst_bda: u64,
        skin_bda: u64,
        dag_active: bool,
        shadow_clusters_bda: u64,
        cluster_args_buf: vk::Buffer,
        cluster_args_bda: u64,
        shadow_count_word: u32,
        shadow_indirect_offset: u64,
        shadow_bricks: Option<(u64, u32, u64)>,
        buffer_accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> Result<()> {
        let virtual_pages = smap_id.is_none();
        let depth_format = if virtual_pages {
            vk::Format::UNDEFINED
        } else {
            vk::Format::D32_SFLOAT
        };
        let sm_ext = smap_id.map_or(
            vk::Extent2D {
                width: 1024,
                height: 1024,
            },
            |id| {
                let extent = rdg.image_info(id).extent;
                vk::Extent2D {
                    width: extent.width,
                    height: extent.height,
                }
            },
        );
        let pipelines = &env.gpu_scene.pipelines;
        let indirect_stride = std::mem::size_of::<DrawIndexedIndirectCmd>() as u32;
        let pipeline = if virtual_pages {
            pipelines.vsm_raster
        } else {
            pipelines.shadow_depth
        };
        let mut secondary_cmds =
            env.record_depth_batches(casters, depth_format, sm_ext, pipeline, |rec, b| {
                let mut pc = ShadowDepthPush {
                    raster,
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    skin_mats_bda: skin_bda,
                    visible_indices_bda: visible_bda,
                    base_instance: b.base_instance,
                    cascade_idx: 0,
                };
                rec.bind_index_buffer(b.index_buffer, 0, b.index_type);
                for level in 0..if virtual_pages {
                    engine_render_core::layout::VSM_PAGE_WIDTHS.len() as u32
                } else {
                    1
                } {
                    pc.cascade_idx = level;
                    rec.push_constants(&pc);
                    rec.draw_indexed_indirect(
                        indirect_buf,
                        (b.batch_idx as u64) * (indirect_stride as u64),
                        1,
                        indirect_stride,
                    );
                }
            })?;

        // Append Coarse-LOD `VK_EXT_mesh_shader` Cluster DAG Shadow Casters!
        if dag_active && let Some(mesh_fn) = env.gpu_scene.device.mesh_shader_fn.as_ref() {
            let rec = env.begin_secondary(0, depth_format, sm_ext)?;
            let pc = ClusterShadowPush {
                raster,
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                shadow_clusters_bda,
                cluster_args_bda,
                count_word_idx: shadow_count_word,
                capacity: GpuSceneCache::MAX_SHADOW_CLUSTERS as u32,
                _pad: 0,
                cascade_idx: 0,
            };
            rec.bind_graphics_pipeline(if virtual_pages {
                pipelines.vsm_tri
            } else {
                pipelines.cluster_shadow_mesh
            });
            rec.push_constants(&pc);
            rec.draw_mesh_tasks_indirect_ext(
                mesh_fn,
                cluster_args_buf,
                shadow_indirect_offset,
                1,
                16,
            );

            // UE 5.7 VSM Nanite Voxels: Near & Far Cascade `4×4×4` Sparse Voxel Brick Shadow DDA!
            if let Some((bricks_bda, brick_count_word, brick_indirect_off)) = shadow_bricks {
                let bpc = BrickShadowPush {
                    raster,
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    skin_mats_bda: skin_bda,
                    shadow_bricks_bda: bricks_bda,
                    cluster_args_bda,
                    count_word_idx: brick_count_word,
                    capacity: GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u32,
                    _pad: 0,
                    shadow_res: sm_ext.width,
                };
                rec.bind_graphics_pipeline(if virtual_pages {
                    pipelines.vsm_brick
                } else {
                    pipelines.brick_shadow_mesh
                });
                rec.push_constants(&bpc);
                rec.draw_mesh_tasks_indirect_ext(
                    mesh_fn,
                    cluster_args_buf,
                    brick_indirect_off,
                    1,
                    16,
                );
            }
            secondary_cmds.push(rec.finish()?);
        }

        rdg.add_pass_full(
            pass_name,
            RdgQueue::Graphics,
            smap_id
                .map(|id| RdgImageAccess::all(id, RdgUsage::DepthAttachmentWrite))
                .into_iter()
                .collect(),
            buffer_accesses,
            RdgPassKind::GraphicsSecondary {
                rendering: DynamicRenderingPassDesc {
                    render_area: vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: sm_ext,
                    },
                    color_attachments: vec![],
                    depth_attachment: smap_id.map(|id| DynamicAttachmentDesc {
                        view: rdg.image_info(id).view,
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
        Ok(())
    }
}

impl ShadowAlgorithm for DirectionalShadowAlgorithm {
    fn uses_ray_scene(&self) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "render-shadow::VirtualShadowMapAlgorithm"
    }

    fn build_shadow_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        if env.gpu_scene.rays.tlas != 0 {
            #[derive(Clone, Copy, Pod, Zeroable)]
            #[repr(C)]
            struct RayShadowPush {
                camera: u64,
                lights: u64,
                vis64: u64,
                tlas: u64,
                normal: u32,
                mask: u32,
            }
            let targets = &env.gpu_scene.targets;
            let fb = &env.gpu_scene.frame_bufs[env.frame_slot % MAX_FRAMES_IN_FLIGHT];
            let normal = bb.gbuf_normal.unwrap();
            let mask = bb.shadow_mask.unwrap();
            let vis = rdg.track_buffer(targets.vis64_buf.handle);
            let pc = RayShadowPush {
                camera: fb.camera_buf.device_address,
                lights: fb.lights_buf.device_address,
                vis64: targets.vis64_buf.device_address,
                tlas: env.gpu_scene.rays.tlas,
                normal: rdg.image_info(normal).sampled_slot,
                mask: rdg.image_info(mask).storage_slot,
            };
            rdg.add_pass_full(
                "MegaGeometryRayShadows",
                RdgQueue::Graphics,
                vec![
                    RdgImageAccess::all(normal, RdgUsage::ShaderSampledRead),
                    RdgImageAccess::all(mask, RdgUsage::ComputeStorageWrite),
                ],
                vec![(vis, RdgBufferUsage::ComputeStorageRead)],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.ray_shadow,
                    push_constants: bytemuck::bytes_of(&pc).to_vec(),
                    groups: [targets.width.div_ceil(8), targets.height.div_ceil(8), 1],
                },
                false,
            );
            return Ok(());
        }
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

        // First-class RDG buffer handles (eliminating ALL manual BufferBarrier passes!)
        let inst_buf = rdg.track_buffer(env.gpu_scene.instances_gpu_buf.handle);
        let vis64_buf = rdg.track_buffer(env.gpu_scene.targets.vis64_buf.handle);
        let c_args_buf = rdg.track_buffer(c_args_handle);
        let ind_near_buf = rdg.track_buffer(fb.indirect_near_buf.handle);
        let ind_far_buf = rdg.track_buffer(fb.indirect_far_buf.handle);
        let vis_near_buf = rdg.track_buffer(fb.visible_near_buf.handle);
        let vis_far_buf = rdg.track_buffer(fb.visible_far_buf.handle);
        let sh_near_cl_buf = rdg.track_buffer(fb.shadow_near_clusters_buf.handle);
        let sh_far_cl_buf = rdg.track_buffer(fb.shadow_far_clusters_buf.handle);
        let sh_near_brk_buf = rdg.track_buffer(fb.shadow_near_bricks_buf.handle);
        let sh_far_brk_buf = rdg.track_buffer(fb.shadow_far_bricks_buf.handle);
        let vsm_dyn_buf = rdg.track_buffer(fb.vsm_dynamic_mask_buf.handle);
        let vsm_wanted_buf = rdg.track_buffer(fb.vsm_wanted_buf.handle);
        let vsm_depth_buf = rdg.track_buffer(env.gpu_scene.vsm_depth_buf.handle);
        let vsm_tags_buf = rdg.track_buffer(env.gpu_scene.vsm_tags_buf.handle);
        let vsm_mapping_buf = rdg.track_buffer(env.gpu_scene.vsm_mapping_buf.handle);
        let vsm_dirty_buf = rdg.track_buffer(env.gpu_scene.vsm_dirty_buf.handle);
        let vsm_args_buf = rdg.track_buffer(env.gpu_scene.vsm_args_buf.handle);
        let feedback_buf = rdg.track_buffer(fb.feedback_buf.handle);

        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        // 2A. VSM Stage A0: Clear & compute GPU Dynamic Instance VSM Invalidation Mask (`vsm_dynamic_mask_buf`)!
        rdg.add_pass_full(
            "ClearVsmDynamicMask",
            RdgQueue::Graphics,
            vec![],
            vec![(vsm_dyn_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::FillBuffer {
                buffer: fb.vsm_dynamic_mask_buf.handle,
                value: 0,
            },
            false,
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
            rdg.add_pass_full(
                "VsmInvalidateDynamicPass",
                RdgQueue::Graphics,
                vec![],
                vec![
                    (inst_buf, RdgBufferUsage::ComputeStorageRead),
                    (vsm_dyn_buf, RdgBufferUsage::ComputeStorageReadWrite),
                ],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.vsm_invalidate,
                    push_constants: bytemuck::bytes_of(&inv_pc).to_vec(),
                    groups: [inst_count.div_ceil(64), 1, 1],
                },
                false,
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
        rdg.add_pass_full(
            "VsmMarkVisiblePagesPass",
            RdgQueue::Graphics,
            vec![],
            vec![
                (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                (vsm_wanted_buf, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.vsm_mark,
                push_constants: bytemuck::bytes_of(&mark_pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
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
        rdg.add_pass_full(
            "VsmAllocatePhysicalPagesPass",
            RdgQueue::Graphics,
            vec![],
            vec![
                (vsm_wanted_buf, RdgBufferUsage::ComputeStorageRead),
                (vsm_dyn_buf, RdgBufferUsage::ComputeStorageRead),
                (vsm_tags_buf, RdgBufferUsage::ComputeStorageReadWrite),
                (vsm_mapping_buf, RdgBufferUsage::ComputeStorageWrite),
                (vsm_dirty_buf, RdgBufferUsage::ComputeStorageWrite),
                (vsm_args_buf, RdgBufferUsage::ComputeStorageWrite),
                (feedback_buf, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.vsm_allocate,
                push_constants: bytemuck::bytes_of(&alloc_pc).to_vec(),
                groups: [1, 1, 1],
            },
            false,
        );

        let raster = VsmRaster {
            frame: fb.vsm_frame_buf.device_address,
            mapping: env.gpu_scene.vsm_mapping_buf.device_address,
            depth: env.gpu_scene.vsm_depth_buf.device_address,
        };
        if dag_active && inst_count > 0 {
            let limit = env.config.page_budgets.shadow_job_limit;
            let mut cull = ShadowCullPush {
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                shadow_near_buf_bda: fb.shadow_near_clusters_buf.device_address,
                shadow_far_buf_bda: fb.shadow_far_clusters_buf.device_address,
                shadow_near_bricks_bda: fb.shadow_near_bricks_buf.device_address,
                shadow_far_bricks_bda: fb.shadow_far_bricks_buf.device_address,
                cluster_args_bda: c_args_bda,
                frame_bda: raster.frame,
                mapping_bda: raster.mapping,
                instance_count: inst_count,
                max_shadow_clusters: limit.min(GpuSceneCache::MAX_SHADOW_CLUSTERS as u32),
                max_shadow_brick_jobs: limit.min(GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u32),
                retry: 0,
                tags_bda: env.gpu_scene.vsm_tags_buf.device_address,
                stats_bda: fb.feedback_buf.device_address,
                wanted_bda: fb.vsm_wanted_buf.device_address,
            };
            let feedback = rdg.track_buffer(fb.geom_feedback_buf.handle);
            let used = rdg.track_buffer(fb.geom_page_used_bits_buf.handle);
            for retry in [false, true] {
                cull.retry = u32::from(retry);
                let pipeline = env.gpu_scene.pipelines.vsm_cull;
                let push_constants = bytemuck::bytes_of(&cull).to_vec();
                let (name, usage, pass) = if retry {
                    (
                        "ShadowRetryRootCut",
                        RdgBufferUsage::IndirectAndComputeReadWrite,
                        RdgPassKind::ComputeIndirect {
                            pipeline,
                            push_constants,
                            args_buffer: c_args_handle,
                            args_offset: u64::from(cluster_args::SHADOW_RETRY) * 4,
                        },
                    )
                } else {
                    (
                        "ShadowCullClipmapsAndHorizon",
                        RdgBufferUsage::ComputeStorageReadWrite,
                        RdgPassKind::Compute {
                            pipeline,
                            push_constants,
                            groups: [inst_count.div_ceil(64), 6, 1],
                        },
                    )
                };
                rdg.add_pass_full(
                    name,
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (inst_buf, RdgBufferUsage::ComputeStorageRead),
                        (vsm_mapping_buf, RdgBufferUsage::ComputeStorageRead),
                        (vsm_wanted_buf, RdgBufferUsage::ComputeStorageRead),
                        (sh_near_cl_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (sh_far_cl_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (sh_near_brk_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (sh_far_brk_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (c_args_buf, usage),
                        (feedback_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (feedback, RdgBufferUsage::ComputeStorageReadWrite),
                        (used, RdgBufferUsage::ComputeStorageReadWrite),
                    ],
                    pass,
                    false,
                );
                rdg.add_pass_full(
                    if retry {
                        "ShadowCheckRootCut"
                    } else {
                        "ShadowCheckQueues"
                    },
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (vsm_mapping_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (vsm_tags_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (c_args_buf, RdgBufferUsage::ComputeStorageReadWrite),
                        (feedback_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    ],
                    RdgPassKind::Compute {
                        pipeline: env.gpu_scene.pipelines.vsm_check,
                        push_constants: bytemuck::bytes_of(&cull).to_vec(),
                        groups: [1, 1, 1],
                    },
                    false,
                );
            }
        }
        let tiles = VsmTilePush {
            dirty_bda: env.gpu_scene.vsm_dirty_buf.device_address,
            depth_bda: raster.depth,
            pool_slot: rdg.image_info(vsm_pool_id).storage_slot,
            _pad: 0,
        };
        let tile_dispatch = |pipeline| RdgPassKind::ComputeIndirect {
            pipeline,
            push_constants: bytemuck::bytes_of(&tiles).to_vec(),
            args_buffer: env.gpu_scene.vsm_args_buf.handle,
            args_offset: 0,
        };
        rdg.add_pass_full(
            "VsmClearDirtyLayers",
            RdgQueue::Graphics,
            vec![],
            vec![
                (vsm_dirty_buf, RdgBufferUsage::ComputeStorageRead),
                (vsm_args_buf, RdgBufferUsage::IndirectArgsRead),
                (vsm_depth_buf, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            tile_dispatch(env.gpu_scene.pipelines.vsm_clear),
            false,
        );
        // The VSM raster pass writes physical depths via fragment atomics.
        let near_casters: Vec<_> = env
            .gpu_scene
            .draw_batches
            .iter()
            .copied()
            .filter(|b| b.cast_shadow)
            .collect();
        let mut near_bufs = vec![
            (vsm_mapping_buf, RdgBufferUsage::GraphicsStorageRead),
            (vsm_depth_buf, RdgBufferUsage::GraphicsStorageReadWrite),
            (inst_buf, RdgBufferUsage::GraphicsStorageRead),
            (ind_near_buf, RdgBufferUsage::IndirectArgsRead),
            (vis_near_buf, RdgBufferUsage::GraphicsStorageRead),
        ];
        if dag_active {
            near_bufs.push((c_args_buf, RdgBufferUsage::IndirectAndGraphicsRead));
            near_bufs.push((sh_near_cl_buf, RdgBufferUsage::GraphicsStorageRead));
            near_bufs.push((sh_near_brk_buf, RdgBufferUsage::GraphicsStorageRead));
        }
        Self::record_shadow_cascade(
            env,
            rdg,
            "VsmRasterDirtyPages",
            None,
            raster,
            &near_casters,
            fb.indirect_near_buf.handle,
            fb.visible_near_buf.device_address,
            cam_bda,
            inst_bda,
            skin_bda,
            dag_active,
            fb.shadow_near_clusters_buf.device_address,
            c_args_handle,
            c_args_bda,
            cluster_args::SHADOW_NEAR_TRI + 3,
            (cluster_args::SHADOW_NEAR_TRI as u64) * 4,
            Some((
                fb.shadow_near_bricks_buf.device_address,
                cluster_args::SHADOW_NEAR_BRICK + 3,
                (cluster_args::SHADOW_NEAR_BRICK as u64) * 4,
            )),
            near_bufs,
        )?;

        let far_casters: Vec<_> = env
            .gpu_scene
            .draw_batches
            .iter()
            .copied()
            .filter(|b| b.far_shadow_caster)
            .collect();
        let mut far_bufs = vec![
            (inst_buf, RdgBufferUsage::GraphicsStorageRead),
            (ind_far_buf, RdgBufferUsage::IndirectArgsRead),
            (vis_far_buf, RdgBufferUsage::GraphicsStorageRead),
        ];
        if dag_active {
            far_bufs.push((c_args_buf, RdgBufferUsage::IndirectAndGraphicsRead));
            far_bufs.push((sh_far_cl_buf, RdgBufferUsage::GraphicsStorageRead));
            far_bufs.push((sh_far_brk_buf, RdgBufferUsage::GraphicsStorageRead));
        }
        Self::record_shadow_cascade(
            env,
            rdg,
            "ShadowDepthPass_Far",
            Some(smap_far_id),
            VsmRaster::zeroed(),
            &far_casters,
            fb.indirect_far_buf.handle,
            fb.visible_far_buf.device_address,
            cam_bda,
            inst_bda,
            skin_bda,
            dag_active,
            fb.shadow_far_clusters_buf.device_address,
            c_args_handle,
            c_args_bda,
            cluster_args::SHADOW_FAR_TRI + 3,
            (cluster_args::SHADOW_FAR_TRI as u64) * 4,
            Some((
                fb.shadow_far_bricks_buf.device_address,
                cluster_args::SHADOW_FAR_BRICK + 3,
                (cluster_args::SHADOW_FAR_BRICK as u64) * 4,
            )),
            far_bufs,
        )?;

        rdg.add_pass_full(
            "VsmMergeDirtyPages",
            RdgQueue::Graphics,
            vec![RdgImageAccess::all(
                vsm_pool_id,
                RdgUsage::ComputeStorageWrite,
            )],
            vec![
                (vsm_dirty_buf, RdgBufferUsage::ComputeStorageRead),
                (vsm_args_buf, RdgBufferUsage::IndirectArgsRead),
                (vsm_depth_buf, RdgBufferUsage::ComputeStorageRead),
            ],
            tile_dispatch(env.gpu_scene.pipelines.vsm_populate),
            false,
        );

        // 5. VSM Stage D: Continuous 5-Level VSM Physical Pool + Far-Horizon ShadowMask Resolve!
        let smap_far_info = rdg.image_info(smap_far_id);
        let inv_shadow_far_res = 1.0 / (smap_far_info.extent.width.max(1) as f32);
        let mask_pc = ShadowMaskPush {
            camera_bda: cam_bda,
            vsm_frame_bda: fb.vsm_frame_buf.device_address,
            vsm_mapping_bda: env.gpu_scene.vsm_mapping_buf.device_address,
            vis64_bda,
            gbuf_nrm_slot: rdg.image_info(nrm_id).sampled_slot,
            inv_shadow_far_res,
            shadow_map_far_slot: smap_far_info.sampled_slot,
            vsm_pool_slot: rdg.image_info(vsm_pool_id).sampled_slot,
            out_shadow_mask_slot: rdg.image_info(smask_id).storage_slot,
            width: w,
            height: h,
            _pad0: 0,
        };
        rdg.add_pass_full(
            "ShadowMaskResolvePass",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::all(nrm_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(smap_far_id, RdgUsage::DepthAttachmentReadOnly),
                RdgImageAccess::all(vsm_pool_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(smask_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![
                (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                (vsm_mapping_buf, RdgBufferUsage::ComputeStorageRead),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.shadow_mask,
                push_constants: bytemuck::bytes_of(&mask_pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        rdg.mark_external_output_with_usage(vsm_pool_id, RdgUsage::ShaderSampledRead);
        rdg.mark_external_buffer_output(vsm_tags_buf);
        rdg.mark_external_buffer_output(vsm_depth_buf);
        Ok(())
    }
}
