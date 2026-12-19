//! Lazy feature-owned VSM shadow resources stored in `FeatureStorage`.
//!
//! When hardware ray-traced primary shadows are active, `VsmShadowState` is never
//! initialized, saving ~118 MiB of GPU VRAM (`vsm_depth_buf`, `vsm_pool`, `shadow_map_far`,
//! per-frame brick/visibility queues, and page metadata buffers) across all scenes.

use anyhow::Result;
use engine_render_core::{
    FrameRenderTargets, GpuSceneCache, GpuSystemGraph, RenderBlackboard, RenderContext,
    VsmResources,
};
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferUsage, Format, ImageAspect, ImageBarrierDesc, ImageLayout,
    ImageUsage, MemoryLocation, StageFlags, WHOLE_SIZE,
};
use engine_rhi_vulkan::{GpuBuffer, GpuImage, MemoryClass};
use std::sync::Arc;

pub(crate) struct VsmShadowState {
    pub depth_buf: GpuBuffer,
    pub tags_buf: GpuBuffer,
    pub mapping_buf: GpuBuffer,
    pub dirty_buf: GpuBuffer,
    pub args_buf: GpuBuffer,
    pub wanted_buf: GpuBuffer,
    pub dynamic_mask_buf: GpuBuffer,
    pub visible_near_buf: GpuBuffer,
    pub visible_far_buf: GpuBuffer,
    pub shadow_near_bricks_buf: GpuBuffer,
    pub shadow_far_bricks_buf: GpuBuffer,
    pub vsm_pool: GpuImage,
    pub shadow_map_far: GpuImage,
    pub vsm_pool_s: u32,
    pub vsm_pool_u: u32,
    pub shadow_map_far_s: u32,
}

impl VsmShadowState {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        let device = &env.gpu_scene.device;
        let bindless = &env.gpu_scene.bindless;
        env.gpu_scene.features.get_or_init(|| {
            let depth_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VsmStaticDynamicDepth",
                2 * 256 * 128 * 128 * 4,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?;
            let tags_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VsmPersistentTags256",
                256 * (16 + 8),
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?;
            let mapping_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VsmMapping320",
                (320 + 30) * 4,
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?;
            let dirty_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VsmDirtyList256",
                256 * 8,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?;
            let args_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VsmDispatchArgs",
                16,
                BufferUsage::STORAGE_BUFFER | BufferUsage::INDIRECT_BUFFER,
                MemoryLocation::GpuOnly,
            )?;
            let wanted_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VsmWanted",
                engine_render_core::layout::VSM_PAGE_WIDTHS.len() as u64 * 8
                    + u64::from(engine_render_core::layout::FAR_RECEIVER_SIDE).pow(2) / 8,
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?;
            let dynamic_mask_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VsmCasterState",
                40 + 320 * 8,
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?;
            let draw_bytes = GpuSceneCache::INDEXED_DRAW_SLOT_BYTES;
            let visible_near_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VisibleNear",
                draw_bytes * engine_render_core::layout::VSM_PAGE_WIDTHS.len() as u64,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?;
            let visible_far_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VisibleFar",
                draw_bytes,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?;
            let brick_bytes = (GpuSceneCache::MAX_SHADOW_BRICK_JOBS * 16) as u64;
            let shadow_near_bricks_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "ShadowNearBricks",
                brick_bytes,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?;
            let shadow_far_bricks_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Shadow,
                "ShadowFarBricks",
                brick_bytes,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?;
            let shadow_map_far = GpuImage::new_2d(
                Arc::clone(device),
                MemoryClass::Shadow,
                "ShadowMap_Far",
                engine_render_core::layout::FAR_SHADOW_RES,
                engine_render_core::layout::FAR_SHADOW_RES,
                Format::D32Sfloat,
                ImageUsage::DEPTH_STENCIL_ATTACHMENT | ImageUsage::SAMPLED,
                ImageAspect::DEPTH,
                1,
            )?;
            let vsm_pool = GpuImage::new_2d(
                Arc::clone(device),
                MemoryClass::Shadow,
                "VsmPhysicalPool_DualSlice_2048x4096",
                2048,
                4096,
                Format::R32Sfloat,
                ImageUsage::SAMPLED | ImageUsage::STORAGE,
                ImageAspect::COLOR,
                1,
            )?;

            device.immediate_submit(|enc| {
                enc.fill_buffer(tags_buf.handle, 0, WHOLE_SIZE, 0);
                enc.fill_buffer(mapping_buf.handle, 0, WHOLE_SIZE, 0);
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
                bindless.register_sampled_image(vsm_pool.view, ImageLayout::ShaderReadOnlyOptimal);
            let vsm_pool_u = bindless.register_storage_image(vsm_pool.view);
            let shadow_map_far_s = bindless
                .register_sampled_image(shadow_map_far.view, ImageLayout::DepthReadOnlyOptimal);

            Ok(Self {
                depth_buf,
                tags_buf,
                mapping_buf,
                dirty_buf,
                args_buf,
                wanted_buf,
                dynamic_mask_buf,
                visible_near_buf,
                visible_far_buf,
                shadow_near_bricks_buf,
                shadow_far_bricks_buf,
                vsm_pool,
                shadow_map_far,
                vsm_pool_s,
                vsm_pool_u,
                shadow_map_far_s,
            })
        })
    }

    /// Lazily allocate VSM state and idempotently register its frame images in RDG + Blackboard.
    pub(crate) fn bind(
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<(Arc<Self>, VsmResources)> {
        let state = Self::get(env)?;
        if let Some(&res) = bb.get_custom::<VsmResources>() {
            return Ok((state, res));
        }
        let far_map = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(
                &state.shadow_map_far,
                state.shadow_map_far_s,
                u32::MAX,
            ),
            ImageLayout::Undefined,
        );
        let pool = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(
                &state.vsm_pool,
                state.vsm_pool_s,
                state.vsm_pool_u,
            ),
            ImageLayout::ShaderReadOnlyOptimal,
        );
        rdg.name_image(far_map, "shadow_map_far");
        rdg.name_image(pool, "vsm_pool");
        rdg.name_buffer(state.depth_buf.handle, "vsm_depth_buf");
        rdg.name_buffer(state.tags_buf.handle, "vsm_tags_buf");
        rdg.name_buffer(state.mapping_buf.handle, "vsm_mapping_buf");
        rdg.name_buffer(state.dirty_buf.handle, "vsm_dirty_buf");
        rdg.name_buffer(state.args_buf.handle, "vsm_args_buf");
        rdg.name_buffer(state.wanted_buf.handle, "vsm_wanted_buf");
        rdg.name_buffer(state.dynamic_mask_buf.handle, "vsm_dynamic_mask_buf");
        rdg.name_buffer(state.visible_near_buf.handle, "visible_near_buf");
        rdg.name_buffer(state.visible_far_buf.handle, "visible_far_buf");
        rdg.name_buffer(
            state.shadow_near_bricks_buf.handle,
            "shadow_near_bricks_buf",
        );
        rdg.name_buffer(state.shadow_far_bricks_buf.handle, "shadow_far_bricks_buf");
        let res = VsmResources {
            pool,
            far_map,
            mapping_buf: state.mapping_buf.handle,
            mapping_bda: state.mapping_buf.device_address,
        };
        bb.insert_custom(res);
        Ok((state, res))
    }
}
