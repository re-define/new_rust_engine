//! Directional VSM with page-filtered DAG traversal and direct physical depth writes.
//! Five clipmaps share a static/dynamic depth pool. A separate distant cascade
//! covers the horizon and samples without an allocated virtual page.

mod pipelines;
mod schedule;
mod vsm_state;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderRequests, RenderSystem, cluster_args,
    gpu_scene::{DrawIndexedIndirectCmd, GpuSceneCache},
};
use engine_rhi::{
    ClearValue, DynamicAttachmentDesc, DynamicRenderingPassDesc, Extent2D, Format, ImageLayout,
    LoadOp, Offset2D, Rect2D, StoreOp,
};
use pipelines::RayShadowPipeline;
pub use schedule::add_shadow_systems;
use vsm_state::VsmContext;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VsmRaster {
    frame: u64,
    mapping: u64,
    depth: u64,
}

mod culling;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ShadowDepthPush {
    raster: VsmRaster,
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
    visible_indices_bda: u64,
    base_instance: u32,
    _pad: u32,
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
}
engine_render_core::assert_push_abi!(ClusterShadowPush =>
    pipelines::shaders::CLUSTER_SHADOW_MESH_PUSH_BYTES,
);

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
engine_render_core::assert_push_abi!(VsmRaster =>
    pipelines::shaders::VSM_BRICK_FRAG_PUSH_BYTES,
);
const _: () = assert!(
    pipelines::shaders::BRICK_SHADOW_FRAG_PUSH_BYTES == 0
        && pipelines::shaders::VSM_RASTER_FRAG_PUSH_BYTES == std::mem::size_of::<VsmRaster>() + 8
        && pipelines::shaders::FAR_COVERAGE_FRAG_PUSH_BYTES == std::mem::size_of::<VsmRaster>() + 8
);
engine_render_core::assert_push_abi!(BrickShadowPush =>
    pipelines::shaders::BRICK_SHADOW_MESH_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VsmInvalidPush {
    camera_bda: u64,
    instances_bda: u64,
    vsm_frame_bda: u64,
    vsm_dynamic_mask_bda: u64,
    skin_mats_bda: u64,
    dyn_count: u32,
    static_low: u32,
}
engine_render_core::assert_push_abi!(VsmInvalidPush =>
    pipelines::shaders::VSM_INVALIDATE_COMP_PUSH_BYTES,
);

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
engine_render_core::assert_push_abi!(VsmMarkPush =>
    pipelines::shaders::VSM_MARK_COMP_PUSH_BYTES,
);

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
engine_render_core::assert_push_abi!(VsmAllocPush =>
    pipelines::shaders::VSM_ALLOCATE_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VsmTilePush {
    dirty_bda: u64,
    depth_bda: u64,
    pool_slot: u32,
    _pad: u32,
}
engine_render_core::assert_push_abi!(VsmTilePush =>
    pipelines::shaders::VSM_CLEAR_COMP_PUSH_BYTES,
    pipelines::shaders::VSM_POPULATE_COMP_PUSH_BYTES,
);
engine_render_core::assert_push_abi!(ShadowDepthPush =>
    pipelines::shaders::SHADOW_DEPTH_VERT_PUSH_BYTES,
);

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
engine_render_core::assert_push_abi!(ShadowMaskPush =>
    pipelines::shaders::SHADOW_MASK_COMP_PUSH_BYTES,
);

pub(crate) struct RayShadows;

impl RenderSystem for RayShadows {
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        r.primary_shadows();
    }
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.shadows_enabled() && env.gpu_scene.world.rays.primary() != 0
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        #[derive(Clone, Copy, Pod, Zeroable)]
        #[repr(C)]
        struct RayShadowPush {
            camera: u64,
            vis64: u64,
            tlas: u64,
            cutouts: u64,
            normal: u32,
            mask: u32,
            albedo: u32,
            _pad: u32,
        }
        engine_render_core::assert_push_abi!(RayShadowPush =>
            pipelines::shaders::RAY_SHADOW_COMP_PUSH_BYTES,
        );
        let targets = &env.gpu_scene.viewport.targets;
        let fb = env.frame_buffers();
        let normal = bb.gbuf_normal;
        let mask = bb.shadow_mask;
        let vis = rdg.track_buffer(targets.vis64_buf.handle);
        let surface = rdg.track_buffer(targets.surface_buf.handle);
        let mut buffers = vec![
            (
                rdg.track_buffer(fb.camera_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ),
            (vis, RdgBufferUsage::ComputeStorageRead),
            (surface, RdgBufferUsage::ComputeStorageRead),
        ];
        let cutouts = env.shadow_reads(rdg, &mut buffers);
        if cutouts == 0 {
            let material = rdg.track_buffer(env.gpu_scene.world.material_table_buf.handle);
            buffers.push((material, RdgBufferUsage::ComputeStorageRead));
        }
        let pc = RayShadowPush {
            cutouts,
            camera: fb.camera_buf.device_address,
            vis64: targets.vis64_buf.device_address,
            tlas: env.gpu_scene.world.rays.primary(),
            normal: rdg.image_info(normal).sampled_slot,
            mask: rdg.image_info(mask).storage_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            _pad: 0,
        };
        let pipes = RayShadowPipeline::get(env)?;
        rdg.add_system(
            "MegaGeometryRayShadows",
            RdgQueue::AsyncCompute,
            vec![
                RdgImageAccess::all(normal, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(bb.gbuf_albedo, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(mask, RdgUsage::ComputeStorageWrite),
            ],
            buffers,
            DispatchSize::Groups([targets.width.div_ceil(8), targets.height.div_ceil(8), 1])
                .command(pipes.ray_shadow, &pc, true),
            false,
        );
        Ok(())
    }
}

mod raster;

#[derive(Clone, Copy)]
pub(crate) enum Vsm {
    ClearMask,
    Invalidate,
    Mark,
    Allocate,
    Indexed,
    Traverse,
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
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let scene = env.gpu_scene;
        env.config.shadows_enabled()
            && scene.world.rays.primary() == 0
            && match self {
                Self::Indexed => scene.world.draw_batches.iter().any(|b| b.cast_shadow),
                Self::Invalidate => scene.world.active_instance_count > 0,
                Self::Traverse | Self::Cull | Self::Check | Self::Retry | Self::CheckRetry => {
                    scene.clusters_active()
                }
                _ => true,
            }
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Vsm::*;
        if matches!(self, ClearMask) {
            bb.insert_slot::<VsmContext>(VsmContext::bind(env, rdg)?);
        }
        let ctx = bb.require_slot::<VsmContext>()?;
        match self {
            ClearMask => {
                rdg.fill_buffer_range(
                    "ClearVsmDynamicMask",
                    RdgQueue::AsyncCompute,
                    ctx.dynamic_mask,
                    0,
                    engine_rhi::WHOLE_SIZE,
                    0,
                );
            }
            Invalidate => ctx.invalidate(env, rdg),
            Mark => ctx.mark(env, rdg),
            Allocate => ctx.allocate(env, rdg),
            Indexed => culling::indexed(env, rdg, ctx)?,
            Traverse => culling::walk(env, rdg, ctx)?,
            Cull | Check | Retry | CheckRetry => culling::resolve(self, env, rdg, ctx)?,
            ClearTiles | Merge => ctx.tiles(rdg, matches!(self, ClearTiles)),
            RasterNear | RasterFar => raster::record(env, rdg, ctx, matches!(self, RasterNear))?,
            Resolve => ctx.resolve(env, rdg, bb),
        }
        Ok(())
    }
}

impl VsmContext {
    fn invalidate(&self, env: &RenderContext, rdg: &mut GpuSystemGraph) {
        let vsm = &self.vsm;
        let fb = env.frame_buffers();
        let cam_bda = fb.camera_buf.device_address;
        let inst_bda = env.gpu_scene.world.instances_gpu_buf.device_address;
        let inst_buf = rdg.track_buffer(env.gpu_scene.world.instances_gpu_buf.handle);
        let dispatch_span = env.gpu_scene.active_dispatch_span();
        let skins = rdg.track_buffer(fb.skins_gpu_buf.handle);
        let materials = rdg.track_buffer(env.gpu_scene.world.material_table_buf.handle);
        let inv_pc = VsmInvalidPush {
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            camera_bda: cam_bda,
            instances_bda: inst_bda,
            vsm_frame_bda: fb.vsm_frame_buf.device_address,
            vsm_dynamic_mask_bda: vsm.dynamic_mask_buf.device_address,
            dyn_count: env.gpu_scene.world.active_dyn_span,
            static_low: env.gpu_scene.world.active_static_low,
        };
        rdg.add_system(
            "VsmInvalidateDynamicPass",
            RdgQueue::AsyncCompute,
            vec![],
            vec![
                (self.camera, RdgBufferUsage::ComputeStorageRead),
                (self.frame, RdgBufferUsage::ComputeStorageRead),
                (inst_buf, RdgBufferUsage::ComputeStorageRead),
                (skins, RdgBufferUsage::ComputeStorageRead),
                (materials, RdgBufferUsage::ComputeStorageRead),
                (self.dynamic_mask, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            GpuCommand::compute(
                self.pipes.vsm_invalidate,
                &inv_pc,
                [dispatch_span.div_ceil(64), 1, 1],
            ),
            false,
        );
    }

    fn mark(&self, env: &RenderContext, rdg: &mut GpuSystemGraph) {
        let vsm = &self.vsm;
        let vis64_bda = env.gpu_scene.viewport.targets.vis64_buf.device_address;
        let fb = env.frame_buffers();
        let cam_bda = fb.camera_buf.device_address;
        let vis64_buf = rdg.track_buffer(env.gpu_scene.viewport.targets.vis64_buf.handle);
        // Mark uses atomic OR. Its request mask belongs to the VSM
        // backend even when visibility comes from a custom renderer.
        rdg.fill_buffer("ClearVsmWantedBuf", self.wanted, 0);
        let w = env.gpu_scene.viewport.targets.width;
        let h = env.gpu_scene.viewport.targets.height;
        let mark_pc = VsmMarkPush {
            camera_bda: cam_bda,
            vsm_frame_bda: fb.vsm_frame_buf.device_address,
            vsm_wanted_bda: vsm.wanted_buf.device_address,
            vis64_bda,
            width: w,
            height: h,
        };
        rdg.add_system(
            "VsmMarkVisiblePagesPass",
            RdgQueue::Graphics,
            vec![],
            vec![
                (self.camera, RdgBufferUsage::ComputeStorageRead),
                (self.frame, RdgBufferUsage::ComputeStorageRead),
                (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                (self.wanted, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            GpuCommand::compute(
                self.pipes.vsm_mark,
                &mark_pc,
                [w.div_ceil(8), h.div_ceil(8), 1],
            ),
            false,
        );
    }

    fn allocate(&self, env: &RenderContext, rdg: &mut GpuSystemGraph) {
        let vsm = &self.vsm;
        let fb = env.frame_buffers();
        let feedback_buf = rdg.track_buffer(fb.feedback_buf.handle);
        let alloc_pc = VsmAllocPush {
            vsm_frame_bda: fb.vsm_frame_buf.device_address,
            vsm_wanted_bda: vsm.wanted_buf.device_address,
            vsm_dynamic_mask_bda: vsm.dynamic_mask_buf.device_address,
            vsm_tags_bda: vsm.tags_buf.device_address,
            vsm_mapping_bda: vsm.mapping_buf.device_address,
            vsm_dirty_bda: vsm.dirty_buf.device_address,
            vsm_args_bda: vsm.args_buf.device_address,
            stats_bda: fb.feedback_buf.device_address,
        };
        rdg.add_system(
            "VsmAllocatePhysicalPagesPass",
            RdgQueue::Graphics,
            vec![],
            vec![
                (self.frame, RdgBufferUsage::ComputeStorageRead),
                (self.wanted, RdgBufferUsage::ComputeStorageRead),
                (self.dynamic_mask, RdgBufferUsage::ComputeStorageRead),
                (self.tags, RdgBufferUsage::ComputeStorageReadWrite),
                (self.mapping, RdgBufferUsage::ComputeStorageWrite),
                (self.dirty, RdgBufferUsage::ComputeStorageWrite),
                (self.args, RdgBufferUsage::ComputeStorageWrite),
                (feedback_buf, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            GpuCommand::compute(self.pipes.vsm_allocate, &alloc_pc, [1, 1, 1]),
            false,
        );
    }

    fn tiles(&self, rdg: &mut GpuSystemGraph, clear: bool) {
        let vsm = &self.vsm;
        let vsm_pool_id = self.pool;
        let tiles = VsmTilePush {
            dirty_bda: vsm.dirty_buf.device_address,
            depth_bda: vsm.depth_buf.device_address,
            pool_slot: rdg.image_info(vsm_pool_id).storage_slot,
            _pad: 0,
        };
        let tile_dispatch =
            |pipeline| DispatchSize::indirect(self.args).command(pipeline, &tiles, false);
        if clear {
            rdg.add_system(
                "VsmClearDirtyLayers",
                RdgQueue::Graphics,
                vec![],
                vec![
                    (self.dirty, RdgBufferUsage::ComputeStorageRead),
                    (self.depth, RdgBufferUsage::ComputeStorageReadWrite),
                ],
                tile_dispatch(self.pipes.vsm_clear),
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
                    (self.dirty, RdgBufferUsage::ComputeStorageRead),
                    (self.depth, RdgBufferUsage::ComputeStorageRead),
                ],
                tile_dispatch(self.pipes.vsm_populate),
                false,
            );
        }
    }

    fn resolve(&self, env: &RenderContext, rdg: &mut GpuSystemGraph, bb: &RenderBlackboard) {
        let vsm = &self.vsm;
        let smap_far_id = self.far_map;
        let vsm_pool_id = self.pool;
        let smask_id = bb.shadow_mask;
        let nrm_id = bb.gbuf_normal;
        let vis64_bda = env.gpu_scene.viewport.targets.vis64_buf.device_address;
        let fb = env.frame_buffers();
        let cam_bda = fb.camera_buf.device_address;
        let vis64_buf = rdg.track_buffer(env.gpu_scene.viewport.targets.vis64_buf.handle);
        let w = env.gpu_scene.viewport.targets.width;
        let h = env.gpu_scene.viewport.targets.height;
        let smap_far_info = rdg.image_info(smap_far_id);
        let inv_shadow_far_res = 1.0 / (smap_far_info.extent.width.max(1) as f32);
        let mask_pc = ShadowMaskPush {
            camera_bda: cam_bda,
            vsm_frame_bda: fb.vsm_frame_buf.device_address,
            vsm_mapping_bda: vsm.mapping_buf.device_address,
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
                (self.camera, RdgBufferUsage::ComputeStorageRead),
                (self.frame, RdgBufferUsage::ComputeStorageRead),
                (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                (self.mapping, RdgBufferUsage::ComputeStorageRead),
            ],
            GpuCommand::compute(
                self.pipes.shadow_mask,
                &mask_pc,
                [w.div_ceil(8), h.div_ceil(8), 1],
            ),
            false,
        );
        rdg.mark_external_output_with_usage(vsm_pool_id, RdgUsage::ShaderSampledRead);
        rdg.mark_external_buffer_output(self.tags);
        rdg.mark_external_buffer_output(self.depth);
    }
}
