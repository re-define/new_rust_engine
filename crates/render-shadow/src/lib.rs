//! Directional VSM with page-filtered DAG traversal and direct physical depth writes.
//! Five clipmaps share a static/dynamic depth pool. A separate distant cascade
//! covers the horizon and samples without an allocated virtual page.

use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderSystem, cluster_args,
    gpu_scene::{DrawIndexedIndirectCmd, GpuSceneCache},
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

pub struct RayShadows;

impl RenderSystem for RayShadows {
    fn uses_ray_scene(&self) -> bool {
        true
    }
    fn is_enabled(&self, env: &ModuleBuildEnv) -> bool {
        env.config.enable_shadows && env.gpu_scene.rays.tlas != 0
    }
    fn record(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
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
        let normal = bb.gbuf_normal;
        let mask = bb.shadow_mask;
        let vis = rdg.track_buffer(targets.vis64_buf.handle);
        let pc = RayShadowPush {
            camera: fb.camera_buf.device_address,
            lights: fb.lights_buf.device_address,
            vis64: targets.vis64_buf.device_address,
            tlas: env.gpu_scene.rays.tlas,
            normal: rdg.image_info(normal).sampled_slot,
            mask: rdg.image_info(mask).storage_slot,
        };
        rdg.add_system(
            "MegaGeometryRayShadows",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::all(normal, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(mask, RdgUsage::ComputeStorageWrite),
            ],
            vec![(vis, RdgBufferUsage::ComputeStorageRead)],
            GpuCommand::RayQuery {
                pipeline: env.gpu_scene.pipelines.ray_shadow,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [targets.width.div_ceil(8), targets.height.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}

mod raster;

#[derive(Clone, Copy)]
pub enum Vsm {
    ClearMask,
    Invalidate,
    Mark,
    Allocate,
    Cull,
    Check,
    Retry,
    CheckRetry,
    ClearTiles,
    RasterNear,
    RasterFar,
    Merge,
    Resolve,
}

impl RenderSystem for Vsm {
    fn is_enabled(&self, env: &ModuleBuildEnv) -> bool {
        let scene = env.gpu_scene;
        env.config.enable_shadows
            && scene.rays.tlas == 0
            && match self {
                Self::Invalidate => scene.active_instance_count > 0,
                Self::Cull | Self::Check | Self::Retry | Self::CheckRetry => {
                    scene.device.supports_mesh_shader
                        && scene.active_dag_instance_count > 0
                        && scene.active_instance_count > 0
                }
                _ => true,
            }
    }
    fn record(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Vsm::*;
        match self {
            ClearMask => {
                let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
                let fb = &env.gpu_scene.frame_bufs[slot];
                let vsm_dyn_buf = rdg.track_buffer(fb.vsm_dynamic_mask_buf.handle);
                rdg.add_system(
                    "ClearVsmDynamicMask",
                    RdgQueue::Graphics,
                    vec![],
                    vec![(vsm_dyn_buf, RdgBufferUsage::TransferDst)],
                    GpuCommand::FillBuffer {
                        buffer: fb.vsm_dynamic_mask_buf.handle,
                        value: 0,
                    },
                    false,
                );
            }
            Invalidate => {
                let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
                let fb = &env.gpu_scene.frame_bufs[slot];
                let cam_bda = fb.camera_buf.device_address;
                let inst_bda = env.gpu_scene.instances_gpu_buf.device_address;
                let inst_buf = rdg.track_buffer(env.gpu_scene.instances_gpu_buf.handle);
                let vsm_dyn_buf = rdg.track_buffer(fb.vsm_dynamic_mask_buf.handle);
                let inst_count = env.gpu_scene.active_instance_count;
                let inv_pc = VsmInvalidPush {
                    camera_bda: cam_bda,
                    instances_bda: inst_bda,
                    vsm_frame_bda: fb.vsm_frame_buf.device_address,
                    vsm_dynamic_mask_bda: fb.vsm_dynamic_mask_buf.device_address,
                    instance_count: inst_count,
                    _pad0: 0,
                };
                rdg.add_system(
                    "VsmInvalidateDynamicPass",
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (inst_buf, RdgBufferUsage::ComputeStorageRead),
                        (vsm_dyn_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    ],
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.vsm_invalidate,
                        push_constants: bytemuck::bytes_of(&inv_pc).to_vec(),
                        groups: [inst_count.div_ceil(64), 1, 1],
                    },
                    false,
                );
            }
            Mark => {
                let vis64_bda = env.gpu_scene.targets.vis64_buf.device_address;
                let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
                let fb = &env.gpu_scene.frame_bufs[slot];
                let cam_bda = fb.camera_buf.device_address;
                let vis64_buf = rdg.track_buffer(env.gpu_scene.targets.vis64_buf.handle);
                let vsm_wanted_buf = rdg.track_buffer(fb.vsm_wanted_buf.handle);
                let w = env.gpu_scene.targets.width;
                let h = env.gpu_scene.targets.height;
                let mark_pc = VsmMarkPush {
                    camera_bda: cam_bda,
                    vsm_frame_bda: fb.vsm_frame_buf.device_address,
                    vsm_wanted_bda: fb.vsm_wanted_buf.device_address,
                    vis64_bda,
                    width: w,
                    height: h,
                };
                rdg.add_system(
                    "VsmMarkVisiblePagesPass",
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                        (vsm_wanted_buf, RdgBufferUsage::ComputeStorageReadWrite),
                    ],
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.vsm_mark,
                        push_constants: bytemuck::bytes_of(&mark_pc).to_vec(),
                        groups: [w.div_ceil(8), h.div_ceil(8), 1],
                    },
                    false,
                );
            }
            Allocate => {
                let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
                let fb = &env.gpu_scene.frame_bufs[slot];
                let vsm_dyn_buf = rdg.track_buffer(fb.vsm_dynamic_mask_buf.handle);
                let vsm_wanted_buf = rdg.track_buffer(fb.vsm_wanted_buf.handle);
                let vsm_tags_buf = rdg.track_buffer(env.gpu_scene.vsm_tags_buf.handle);
                let vsm_mapping_buf = rdg.track_buffer(env.gpu_scene.vsm_mapping_buf.handle);
                let vsm_dirty_buf = rdg.track_buffer(env.gpu_scene.vsm_dirty_buf.handle);
                let vsm_args_buf = rdg.track_buffer(env.gpu_scene.vsm_args_buf.handle);
                let feedback_buf = rdg.track_buffer(fb.feedback_buf.handle);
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
                rdg.add_system(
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
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.vsm_allocate,
                        push_constants: bytemuck::bytes_of(&alloc_pc).to_vec(),
                        groups: [1, 1, 1],
                    },
                    false,
                );
            }
            Cull | Check | Retry | CheckRetry => {
                let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
                let fb = &env.gpu_scene.frame_bufs[slot];
                let cam_bda = fb.camera_buf.device_address;
                let inst_bda = env.gpu_scene.instances_gpu_buf.device_address;
                let skin_bda = fb.skins_gpu_buf.device_address;
                let c_args_handle = fb.cluster_args_buf.handle;
                let c_args_bda = fb.cluster_args_buf.device_address;
                let inst_buf = rdg.track_buffer(env.gpu_scene.instances_gpu_buf.handle);
                let c_args_buf = rdg.track_buffer(c_args_handle);
                let sh_near_cl_buf = rdg.track_buffer(fb.shadow_near_clusters_buf.handle);
                let sh_far_cl_buf = rdg.track_buffer(fb.shadow_far_clusters_buf.handle);
                let sh_near_brk_buf = rdg.track_buffer(fb.shadow_near_bricks_buf.handle);
                let sh_far_brk_buf = rdg.track_buffer(fb.shadow_far_bricks_buf.handle);
                let vsm_wanted_buf = rdg.track_buffer(fb.vsm_wanted_buf.handle);
                let vsm_tags_buf = rdg.track_buffer(env.gpu_scene.vsm_tags_buf.handle);
                let vsm_mapping_buf = rdg.track_buffer(env.gpu_scene.vsm_mapping_buf.handle);
                let feedback_buf = rdg.track_buffer(fb.feedback_buf.handle);
                let inst_count = env.gpu_scene.active_instance_count;
                let raster = VsmRaster {
                    frame: fb.vsm_frame_buf.device_address,
                    mapping: env.gpu_scene.vsm_mapping_buf.device_address,
                    depth: env.gpu_scene.vsm_depth_buf.device_address,
                };
                let retry = matches!(self, Retry | CheckRetry);
                let limit = env.config.page_budgets.shadow_job_limit;
                let cull = ShadowCullPush {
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
                    retry: u32::from(retry),
                    tags_bda: env.gpu_scene.vsm_tags_buf.device_address,
                    stats_bda: fb.feedback_buf.device_address,
                    wanted_bda: fb.vsm_wanted_buf.device_address,
                };

                if matches!(self, Check | CheckRetry) {
                    rdg.add_system(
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
                        GpuCommand::Compute {
                            pipeline: env.gpu_scene.pipelines.vsm_check,
                            push_constants: bytemuck::bytes_of(&cull).to_vec(),
                            groups: [1, 1, 1],
                        },
                        false,
                    );
                } else {
                    let feedback = rdg.track_buffer(fb.geom_feedback_buf.handle);
                    let used = rdg.track_buffer(fb.geom_page_used_bits_buf.handle);
                    let pipeline = env.gpu_scene.pipelines.vsm_cull;
                    let push_constants = bytemuck::bytes_of(&cull).to_vec();
                    let (name, usage, pass) = if retry {
                        (
                            "ShadowRetryRootCut",
                            RdgBufferUsage::IndirectAndComputeReadWrite,
                            GpuCommand::ComputeIndirect {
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
                            GpuCommand::Compute {
                                pipeline,
                                push_constants,
                                groups: [inst_count.div_ceil(64), 6, 1],
                            },
                        )
                    };
                    rdg.add_system(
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
                }
            }
            ClearTiles | Merge => {
                let vsm_pool_id = bb.vsm_pool;
                let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
                let fb = &env.gpu_scene.frame_bufs[slot];
                let vsm_depth_buf = rdg.track_buffer(env.gpu_scene.vsm_depth_buf.handle);
                let vsm_dirty_buf = rdg.track_buffer(env.gpu_scene.vsm_dirty_buf.handle);
                let vsm_args_buf = rdg.track_buffer(env.gpu_scene.vsm_args_buf.handle);
                let raster = VsmRaster {
                    frame: fb.vsm_frame_buf.device_address,
                    mapping: env.gpu_scene.vsm_mapping_buf.device_address,
                    depth: env.gpu_scene.vsm_depth_buf.device_address,
                };
                let tiles = VsmTilePush {
                    dirty_bda: env.gpu_scene.vsm_dirty_buf.device_address,
                    depth_bda: raster.depth,
                    pool_slot: rdg.image_info(vsm_pool_id).storage_slot,
                    _pad: 0,
                };
                let tile_dispatch = |pipeline| GpuCommand::ComputeIndirect {
                    pipeline,
                    push_constants: bytemuck::bytes_of(&tiles).to_vec(),
                    args_buffer: env.gpu_scene.vsm_args_buf.handle,
                    args_offset: 0,
                };
                if matches!(self, ClearTiles) {
                    rdg.add_system(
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
                } else {
                    rdg.add_system(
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
                }
            }
            RasterNear | RasterFar => raster::record(env, rdg, bb, matches!(self, RasterNear))?,
            Resolve => {
                let smap_far_id = bb.shadow_map_far;
                let vsm_pool_id = bb.vsm_pool;
                let smask_id = bb.shadow_mask;
                let nrm_id = bb.gbuf_normal;
                let vis64_bda = env.gpu_scene.targets.vis64_buf.device_address;
                let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
                let fb = &env.gpu_scene.frame_bufs[slot];
                let cam_bda = fb.camera_buf.device_address;
                let vis64_buf = rdg.track_buffer(env.gpu_scene.targets.vis64_buf.handle);
                let vsm_depth_buf = rdg.track_buffer(env.gpu_scene.vsm_depth_buf.handle);
                let vsm_tags_buf = rdg.track_buffer(env.gpu_scene.vsm_tags_buf.handle);
                let vsm_mapping_buf = rdg.track_buffer(env.gpu_scene.vsm_mapping_buf.handle);
                let w = env.gpu_scene.targets.width;
                let h = env.gpu_scene.targets.height;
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
                rdg.add_system(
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
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.shadow_mask,
                        push_constants: bytemuck::bytes_of(&mask_pc).to_vec(),
                        groups: [w.div_ceil(8), h.div_ceil(8), 1],
                    },
                    false,
                );
                rdg.mark_external_output_with_usage(vsm_pool_id, RdgUsage::ShaderSampledRead);
                rdg.mark_external_buffer_output(vsm_tags_buf);
                rdg.mark_external_buffer_output(vsm_depth_buf);
            }
        }
        Ok(())
    }
}
