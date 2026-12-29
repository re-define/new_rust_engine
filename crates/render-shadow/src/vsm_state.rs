//! Lazy per-viewport VSM shadow resources and frame-local bindings.
//!
//! When hardware ray-traced primary shadows are active, `VsmShadowState` is never
//! initialized. Only the immutable pipeline handles are shared across views.

use crate::pipelines::VsmPipelines;
use anyhow::Result;
use engine_render_core::{
    BlackboardSlot, GpuSceneCache, GpuSystemGraph, MemoryClass, RdgBufferId, RdgImageId,
    RenderBuffer, RenderContext, RenderImage, prod,
};
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferUsage, Format, ImageAspect, ImageBarrierDesc, ImageLayout,
    ImageUsage, MemoryLocation, StageFlags, WHOLE_SIZE,
};
use std::sync::Arc;

pub(crate) const VSM_LEVELS: usize = engine_render_core::layout::VSM_PAGE_WIDTHS.len();
const VSM_GRID_SIDE: u32 = 8;
const VSM_PAGE_TEXELS: u32 = 128;
pub(crate) const VSM_VIRTUAL_RES: u32 = VSM_GRID_SIDE * VSM_PAGE_TEXELS;
pub(crate) const FAR_VISIBLE_SLOTS: u64 = GpuSceneCache::INDEXED_DRAW_SLOT_BYTES / 4;
pub(crate) const NEAR_VISIBLE_SLOTS: u64 = FAR_VISIBLE_SLOTS * VSM_LEVELS as u64;
const VSM_POOL_CAPACITY: u64 = 256;
const VSM_POOL_TILES_X: u32 = 16;
const VSM_TOTAL_PAGES: u64 = VSM_LEVELS as u64 * VSM_GRID_SIDE as u64 * VSM_GRID_SIDE as u64;
const VSM_MASK_BYTES: u64 = VSM_LEVELS as u64 * 8;
const VSM_FOOTPRINT_WORDS: u64 = VSM_LEVELS as u64 * 6;

/// Bound once by VsmClearMask. The frame graph audits the producer, and
/// every later VSM stage borrows the same resource and pipeline handles.
pub(crate) struct VsmContext {
    pub vsm: Arc<VsmShadowState>,
    pub pipes: Arc<VsmPipelines>,
    pub pool: RdgImageId,
    pub far_map: RdgImageId,
    pub camera: RdgBufferId,
    pub frame: RdgBufferId,
    pub depth: RdgBufferId,
    pub tags: RdgBufferId,
    pub mapping: RdgBufferId,
    pub dirty: RdgBufferId,
    pub args: RdgBufferId,
    pub wanted: RdgBufferId,
    pub dynamic_mask: RdgBufferId,
}

impl BlackboardSlot for VsmContext {
    type Product = prod::DynamicMask;
    type Value = Self;
}

pub(crate) struct VsmShadowState {
    pub depth_buf: RenderBuffer,
    pub tags_buf: RenderBuffer,
    pub mapping_buf: RenderBuffer,
    pub dirty_buf: RenderBuffer,
    pub args_buf: RenderBuffer,
    pub wanted_buf: RenderBuffer,
    pub dynamic_mask_buf: RenderBuffer,
    vsm_pool: RenderImage,
    shadow_map_far: RenderImage,
    vsm_pool_s: u32,
    vsm_pool_u: u32,
    shadow_map_far_s: u32,
}

impl VsmShadowState {
    fn get(env: &RenderContext) -> Result<Arc<Self>> {
        let scene = env.gpu_scene;
        let rhi = Arc::clone(&scene.shared.rhi);
        scene.viewport.features.get_or_init_with_retire(
            || {
                let buf = |name, size, usage| {
                    scene.create_buffer(
                        MemoryClass::Shadow,
                        name,
                        size,
                        usage,
                        MemoryLocation::GpuOnly,
                    )
                };
                let storage = BufferUsage::STORAGE_BUFFER;
                let storage_dst = storage | BufferUsage::TRANSFER_DST;
                let page_texels = u64::from(VSM_PAGE_TEXELS);
                let depth_buf = buf(
                    "VsmStaticDynamicDepth",
                    2 * VSM_POOL_CAPACITY * page_texels * page_texels * 4,
                    storage,
                )?;
                let tags_buf = buf(
                    "VsmPersistentTags256",
                    VSM_POOL_CAPACITY * (16 + 8),
                    storage_dst,
                )?;
                // Allocation overwrites the entire page table and all 30 footprint words.
                let mapping_buf = buf(
                    "VsmMapping320",
                    (VSM_TOTAL_PAGES + VSM_FOOTPRINT_WORDS) * 4,
                    storage,
                )?;
                let dirty_buf = buf("VsmDirtyList256", VSM_POOL_CAPACITY * 8, storage)?;
                let args_buf = buf(
                    "VsmDispatchArgs",
                    16,
                    storage | BufferUsage::INDIRECT_BUFFER,
                )?;
                let wanted_buf = buf(
                    "VsmWanted",
                    VSM_MASK_BYTES
                        + u64::from(engine_render_core::layout::FAR_RECEIVER_SIDE).pow(2) / 8,
                    storage_dst,
                )?;
                let dynamic_mask_buf = buf(
                    "VsmCasterState",
                    VSM_MASK_BYTES + VSM_TOTAL_PAGES * 8,
                    storage_dst,
                )?;
                let shadow_map_far = scene.create_image_2d(
                    MemoryClass::Shadow,
                    "ShadowMap_Far",
                    engine_render_core::layout::FAR_SHADOW_RES,
                    engine_render_core::layout::FAR_SHADOW_RES,
                    Format::D32Sfloat,
                    ImageUsage::DEPTH_STENCIL_ATTACHMENT | ImageUsage::SAMPLED,
                    ImageAspect::DEPTH,
                    1,
                )?;
                let vsm_pool = scene.create_image_2d(
                    MemoryClass::Shadow,
                    "VsmPhysicalPool_DualSlice_2048x4096",
                    VSM_POOL_TILES_X * VSM_PAGE_TEXELS,
                    2 * (VSM_POOL_CAPACITY as u32 / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS,
                    Format::R32Sfloat,
                    ImageUsage::SAMPLED | ImageUsage::STORAGE,
                    ImageAspect::COLOR,
                    1,
                )?;

                scene.immediate_submit(|enc| {
                    enc.fill_buffer(tags_buf.handle, 0, WHOLE_SIZE, 0);
                    enc.pipeline_barrier(&BarrierPlan {
                        image_barriers: vec![ImageBarrierDesc {
                            image: vsm_pool.handle,
                            aspect: ImageAspect::COLOR,
                            base_mip: 0,
                            mip_count: 1,
                            base_layer: 0,
                            layer_count: 1,
                            src_stage: StageFlags::TOP_OF_PIPE,
                            src_access: AccessFlags::NONE,
                            dst_stage: StageFlags::COMPUTE_SHADER,
                            dst_access: AccessFlags::SHADER_SAMPLED_READ,
                            old_layout: ImageLayout::Undefined,
                            new_layout: ImageLayout::ShaderReadOnlyOptimal,
                        }],
                        ..Default::default()
                    });
                })?;

                let vsm_pool_s =
                    scene.register_sampled_image(&vsm_pool, ImageLayout::ShaderReadOnlyOptimal);
                let vsm_pool_u = scene.register_storage_image(&vsm_pool);
                let shadow_map_far_s = scene
                    .register_sampled_image(&shadow_map_far, ImageLayout::DepthReadOnlyOptimal);

                Ok(Self {
                    depth_buf,
                    tags_buf,
                    mapping_buf,
                    dirty_buf,
                    args_buf,
                    wanted_buf,
                    dynamic_mask_buf,
                    vsm_pool,
                    shadow_map_far,
                    vsm_pool_s,
                    vsm_pool_u,
                    shadow_map_far_s,
                })
            },
            move |vsm, retire_tl| {
                rhi.retire_sampled_image(vsm.vsm_pool_s, retire_tl);
                rhi.retire_storage_image(vsm.vsm_pool_u, retire_tl);
                rhi.retire_sampled_image(vsm.shadow_map_far_s, retire_tl);
            },
        )
    }
}

impl VsmContext {
    pub(super) fn bind(env: &RenderContext, rdg: &mut GpuSystemGraph) -> Result<Self> {
        let state = VsmShadowState::get(env)?;
        let pipes = VsmPipelines::get(env)?;
        let far_map = rdg.register_image(
            state
                .shadow_map_far
                .as_rdg_resource(state.shadow_map_far_s, u32::MAX),
            ImageLayout::Undefined,
        );
        let pool = rdg.register_image(
            state
                .vsm_pool
                .as_rdg_resource(state.vsm_pool_s, state.vsm_pool_u),
            ImageLayout::ShaderReadOnlyOptimal,
        );
        rdg.name_image(far_map, "shadow_map_far");
        rdg.name_image(pool, "vsm_pool");
        let fb = env.frame_buffers();
        let camera = rdg.track_buffer(fb.camera_buf.handle);
        let frame = rdg.track_buffer(fb.vsm_frame_buf.handle);
        let mut bind = |buffer: &RenderBuffer, name| {
            let id = rdg.track_buffer(buffer.handle);
            if env.config.capture_graph {
                rdg.name_buffer(buffer.handle, name);
            }
            id
        };
        Ok(Self {
            camera,
            frame,
            depth: bind(&state.depth_buf, "vsm_depth_buf"),
            tags: bind(&state.tags_buf, "vsm_tags_buf"),
            mapping: bind(&state.mapping_buf, "vsm_mapping_buf"),
            dirty: bind(&state.dirty_buf, "vsm_dirty_buf"),
            args: bind(&state.args_buf, "vsm_args_buf"),
            wanted: bind(&state.wanted_buf, "vsm_wanted_buf"),
            dynamic_mask: bind(&state.dynamic_mask_buf, "vsm_dynamic_mask_buf"),
            vsm: state,
            pipes,
            pool,
            far_map,
        })
    }
}
