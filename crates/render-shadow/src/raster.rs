//! Near physical pages and the far cascade share draw encoding.

use crate::{
    pipelines::shaders,
    vsm_state::{FAR_VISIBLE_SLOTS, NEAR_VISIBLE_SLOTS, VSM_LEVELS, VSM_VIRTUAL_RES, VsmContext},
};
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    BufferKey, GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgImageAccess, RdgImageId,
    RdgQueue, RdgUsage, RenderContext, buf, cluster_args,
    gpu_scene::{DrawIndexedIndirectCmd, GpuSceneCache},
};
use engine_rhi::{
    BufferHandle, ClearValue, CommandBufferHandle, DynamicAttachmentDesc, DynamicRenderingPassDesc,
    Extent2D, Format, ImageLayout, LoadOp, Offset2D, PipelineHandle, Rect2D, RenderEncoder,
    StoreOp,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VsmRaster {
    frame: u64,
    mapping: u64,
    depth: u64,
}
engine_render_core::assert_push_abi!(VsmRaster =>
    shaders::VSM_BRICK_FRAG_PUSH_BYTES,
);
const _: () = assert!(
    shaders::BRICK_SHADOW_FRAG_PUSH_BYTES == 0
        && shaders::VSM_RASTER_FRAG_PUSH_BYTES == std::mem::size_of::<VsmRaster>() + 8
        && shaders::FAR_COVERAGE_FRAG_PUSH_BYTES == std::mem::size_of::<VsmRaster>() + 8
);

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
engine_render_core::assert_push_abi!(ShadowDepthPush =>
    shaders::SHADOW_DEPTH_VERT_PUSH_BYTES,
);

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
    shaders::CLUSTER_SHADOW_MESH_PUSH_BYTES,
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
engine_render_core::assert_push_abi!(BrickShadowPush =>
    shaders::BRICK_SHADOW_MESH_PUSH_BYTES,
);

struct RasterTarget {
    pass_name: &'static str,
    virtual_pages: bool,
    smap_id: Option<RdgImageId>,
    depth_format: Format,
    indirect: BufferHandle,
    visible_key: BufferKey<u32>,
    visible_slots: u64,
    tri_key: BufferKey<[u32; 2]>,
    bricks_key: BufferKey<[u32; 4]>,
    tri_word: u32,
    brick_word: u32,
    indexed_pipe: PipelineHandle,
    tri_pipe: PipelineHandle,
    brick_pipe: PipelineHandle,
    base_instance_scale: u32,
}

impl RasterTarget {
    fn new(env: &RenderContext, ctx: &VsmContext, virtual_pages: bool) -> Self {
        let fb = env.frame_buffers();
        let pipes = &ctx.pipes;
        if virtual_pages {
            Self {
                pass_name: "VsmRasterDirtyPages",
                virtual_pages: true,
                smap_id: None,
                depth_format: Format::Undefined,
                indirect: fb.indirect_near_buf.handle,
                visible_key: buf::VSM_VISIBLE_NEAR,
                visible_slots: NEAR_VISIBLE_SLOTS,
                tri_key: buf::VSM_NEAR_TRIANGLES,
                bricks_key: buf::VSM_NEAR_BRICKS,
                tri_word: cluster_args::SHADOW_NEAR_TRI,
                brick_word: cluster_args::SHADOW_NEAR_BRICK,
                indexed_pipe: pipes.vsm_raster,
                tri_pipe: pipes.vsm_tri,
                brick_pipe: pipes.vsm_brick,
                base_instance_scale: VSM_LEVELS as u32,
            }
        } else {
            Self {
                pass_name: "ShadowDepthPass_Far",
                virtual_pages: false,
                smap_id: Some(ctx.far_map),
                depth_format: Format::D32Sfloat,
                indirect: fb.indirect_far_buf.handle,
                visible_key: buf::VSM_VISIBLE_FAR,
                visible_slots: FAR_VISIBLE_SLOTS,
                tri_key: buf::VSM_FAR_TRIANGLES,
                bricks_key: buf::VSM_FAR_BRICKS,
                tri_word: cluster_args::SHADOW_FAR_TRI,
                brick_word: cluster_args::SHADOW_FAR_BRICK,
                indexed_pipe: pipes.shadow_depth,
                tri_pipe: pipes.cluster_shadow_mesh,
                brick_pipe: pipes.brick_shadow_mesh,
                base_instance_scale: 1,
            }
        }
    }
}

fn record_cluster_draws(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    target: &RasterTarget,
    raster: VsmRaster,
    extent: Extent2D,
    buffer_accesses: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
) -> Result<CommandBufferHandle> {
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
    let clusters = env.transient_buffer_typed(
        rdg,
        target.tri_key,
        GpuSceneCache::MAX_SHADOW_CLUSTERS as u64,
    )?;
    buffer_accesses.extend([
        (
            rdg.track_buffer(fb.cluster_args_buf.handle),
            RdgBufferUsage::IndirectAndGraphicsRead,
        ),
        (clusters.id, RdgBufferUsage::GraphicsStorageRead),
    ]);
    let bricks = if scene.has_voxel_bricks() {
        let b = env.transient_buffer_typed(
            rdg,
            target.bricks_key,
            GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u64,
        )?;
        buffer_accesses.push((b.id, RdgBufferUsage::GraphicsStorageRead));
        Some(b)
    } else {
        None
    };

    let camera_bda = fb.camera_buf.device_address;
    let instances_bda = scene.world.instances_gpu_buf.device_address;
    let skin_mats_bda = fb.skins_gpu_buf.device_address;
    let cluster_args_bda = fb.cluster_args_buf.device_address;
    let rec = env.begin_secondary(0, target.depth_format, extent)?;
    let pc = ClusterShadowPush {
        raster,
        camera_bda,
        instances_bda,
        skin_mats_bda,
        shadow_clusters_bda: clusters.address,
        cluster_args_bda,
        count_word_idx: target.tri_word + 3,
        capacity: GpuSceneCache::MAX_SHADOW_CLUSTERS as u32,
    };
    rec.bind_graphics_pipeline(target.tri_pipe);
    rec.push_constants(&pc);
    rec.draw_mesh_tasks_indirect(
        fb.cluster_args_buf.handle,
        u64::from(target.tri_word) * 4,
        1,
        16,
    );

    if let Some(bricks) = bricks {
        let bpc = BrickShadowPush {
            raster,
            camera_bda,
            instances_bda,
            skin_mats_bda,
            shadow_bricks_bda: bricks.address,
            cluster_args_bda,
            count_word_idx: target.brick_word + 3,
            capacity: GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u32,
            _pad: 0,
            shadow_res: extent.width,
        };
        rec.bind_graphics_pipeline(target.brick_pipe);
        rec.push_constants(&bpc);
        rec.draw_mesh_tasks_indirect(
            fb.cluster_args_buf.handle,
            u64::from(target.brick_word) * 4,
            1,
            16,
        );
    }
    rec.finish()
}

pub(super) fn record(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    ctx: &VsmContext,
    virtual_pages: bool,
) -> Result<()> {
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
    let target = RasterTarget::new(env, ctx, virtual_pages);
    let casters: Vec<_> = scene
        .world
        .draw_batches
        .iter()
        .copied()
        .filter(|b| {
            if target.virtual_pages {
                b.cast_shadow
            } else {
                b.far_shadow_caster
            }
        })
        .collect();
    let visible = if !casters.is_empty() {
        Some(env.transient_buffer_typed(rdg, target.visible_key, target.visible_slots)?)
    } else {
        None
    };

    let mut buffer_accesses = Vec::with_capacity(16 + scene.pooled_program_count());
    buffer_accesses.extend([
        (
            rdg.track_buffer(scene.world.instances_gpu_buf.handle),
            RdgBufferUsage::GraphicsStorageRead,
        ),
        (
            rdg.track_buffer(fb.skins_gpu_buf.handle),
            RdgBufferUsage::GraphicsStorageRead,
        ),
    ]);
    let clusters_active = scene.clusters_active();
    if visible.is_some() || clusters_active {
        buffer_accesses.push((ctx.camera, RdgBufferUsage::GraphicsStorageRead));
        if target.virtual_pages {
            buffer_accesses.push((ctx.frame, RdgBufferUsage::GraphicsStorageRead));
        }
    }
    if let Some(vis) = visible {
        buffer_accesses.push((
            rdg.track_buffer(target.indirect),
            RdgBufferUsage::IndirectArgsRead,
        ));
        buffer_accesses.push((vis.id, RdgBufferUsage::GraphicsStorageRead));
    }
    scene.material_reads(rdg, &mut buffer_accesses);
    buffer_accesses.push((
        rdg.track_buffer(fb.vis_frame_buf.handle),
        RdgBufferUsage::GraphicsStorageRead,
    ));
    let raster = if target.virtual_pages {
        buffer_accesses.push((ctx.mapping, RdgBufferUsage::GraphicsStorageRead));
        buffer_accesses.push((ctx.depth, RdgBufferUsage::GraphicsStorageReadWrite));
        VsmRaster {
            frame: fb.vsm_frame_buf.device_address,
            mapping: ctx.vsm.mapping_buf.device_address,
            depth: ctx.vsm.depth_buf.device_address,
        }
    } else {
        VsmRaster::zeroed()
    };

    let extent = target.smap_id.map_or(
        Extent2D {
            width: VSM_VIRTUAL_RES,
            height: VSM_VIRTUAL_RES,
        },
        |id| {
            let extent = rdg.image_info(id).extent;
            Extent2D {
                width: extent.width,
                height: extent.height,
            }
        },
    );
    let camera_bda = fb.camera_buf.device_address;
    let instances_bda = scene.world.instances_gpu_buf.device_address;
    let skin_mats_bda = fb.skins_gpu_buf.device_address;
    let indirect_stride = std::mem::size_of::<DrawIndexedIndirectCmd>() as u32;
    let visible_bda = visible.map_or(0, |v| v.address);
    let mut secondary_cmds = env.record_depth_batches(
        &casters,
        target.depth_format,
        extent,
        target.indexed_pipe,
        |rec, b| {
            let pc = ShadowDepthPush {
                raster,
                camera_bda,
                instances_bda,
                skin_mats_bda,
                visible_indices_bda: visible_bda,
                base_instance: b.base_instance * target.base_instance_scale,
                _pad: 0,
            };
            rec.bind_index_buffer(b.index_buffer, 0, b.index_type);
            rec.push_constants(&pc);
            rec.draw_indexed_indirect(
                target.indirect,
                u64::from(b.batch_idx) * u64::from(indirect_stride),
                1,
                indirect_stride,
            );
        },
    )?;

    if clusters_active {
        secondary_cmds.push(record_cluster_draws(
            env,
            rdg,
            &target,
            raster,
            extent,
            &mut buffer_accesses,
        )?);
    }

    rdg.add_system(
        target.pass_name,
        RdgQueue::Graphics,
        target
            .smap_id
            .map(|id| RdgImageAccess::all(id, RdgUsage::DepthAttachmentWrite))
            .into_iter()
            .collect(),
        buffer_accesses,
        GpuCommand::GraphicsSecondary {
            rendering: DynamicRenderingPassDesc {
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent,
                },
                color_attachments: vec![],
                depth_attachment: target.smap_id.map(|id| DynamicAttachmentDesc {
                    view: rdg.image_info(id).view,
                    layout: ImageLayout::DepthAttachmentOptimal,
                    load_op: LoadOp::Clear,
                    store_op: StoreOp::Store,
                    clear_value: ClearValue::depth_stencil(0.0, 0),
                }),
            },
            secondary_cmds,
        },
        false,
    );
    Ok(())
}
