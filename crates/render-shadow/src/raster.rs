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
    gpu_scene::{DrawBatch, DrawIndexedIndirectCmd, GpuSceneCache},
};
use engine_rhi::{
    BufferHandle, ClearValue, CommandBufferHandle, DynamicAttachmentDesc, DynamicRenderingPassDesc,
    Extent2D, Format, ImageLayout, LoadOp, Offset2D, PipelineHandle, Rect2D, RenderEncoder,
    StoreOp,
};
use std::borrow::Cow;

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
        && shaders::VSM_RASTER_NO_VM_FRAG_PUSH_BYTES == std::mem::size_of::<VsmRaster>() + 8
        && shaders::FAR_COVERAGE_FRAG_PUSH_BYTES == std::mem::size_of::<VsmRaster>() + 8
        && shaders::FAR_COVERAGE_NO_VM_FRAG_PUSH_BYTES == std::mem::size_of::<VsmRaster>() + 8
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct RasterHeader {
    raster: VsmRaster,
    camera_bda: u64,
    instances_bda: u64,
    skin_mats_bda: u64,
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ShadowDepthPush {
    header: RasterHeader,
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
    header: RasterHeader,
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
    header: RasterHeader,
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

fn emit_mesh_indirect<T: Pod>(
    rec: &impl RenderEncoder,
    pipe: PipelineHandle,
    pc: &T,
    args: BufferHandle,
    word: u32,
) {
    rec.bind_graphics_pipeline(pipe);
    rec.push_constants(pc);
    rec.draw_mesh_tasks_indirect(args, u64::from(word) * 4, 1, 16);
}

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
        let has_cutout_vm = env.gpu_scene.has_interpreted_cutout();
        let pass = if virtual_pages {
            ctx.pipes.near
        } else {
            ctx.pipes.far
        };
        let indexed_pipe = pass.indexed.select(has_cutout_vm);
        let tri_pipe = pass.tri.select(has_cutout_vm);
        let brick_pipe = pass.brick;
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
                indexed_pipe,
                tri_pipe,
                brick_pipe,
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
                indexed_pipe,
                tri_pipe,
                brick_pipe,
                base_instance_scale: 1,
            }
        }
    }

    fn prepare_accesses(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        ctx: &VsmContext,
        visible_id: Option<RdgBufferId>,
    ) -> (Vec<(RdgBufferId, RdgBufferUsage)>, RasterHeader) {
        let scene = env.gpu_scene;
        let fb = env.frame_buffers();
        let mut accesses = Vec::with_capacity(17 + scene.pooled_program_count());
        accesses.extend([
            (
                rdg.track_buffer(scene.world.instances_gpu_buf.handle),
                RdgBufferUsage::GraphicsStorageRead,
            ),
            (
                rdg.track_buffer(fb.skins_gpu_buf.handle),
                RdgBufferUsage::GraphicsStorageRead,
            ),
        ]);
        if visible_id.is_some() || scene.clusters_active() {
            accesses.push((ctx.camera, RdgBufferUsage::GraphicsStorageRead));
            // Indexed vertices fetch only instMesh. Cluster and brick mesh shaders
            // also dereference the assembly parts behind GpuCamera.
            if scene.clusters_active() {
                accesses.extend(scene.cluster_tables(rdg, RdgBufferUsage::GraphicsStorageRead));
            } else {
                accesses.push((
                    rdg.track_buffer(scene.world.mesh_table_buf.handle),
                    RdgBufferUsage::GraphicsStorageRead,
                ));
            }
            if self.virtual_pages {
                accesses.push((ctx.frame, RdgBufferUsage::GraphicsStorageRead));
            }
        }
        if let Some(vis_id) = visible_id {
            accesses.push((
                rdg.track_buffer(self.indirect),
                RdgBufferUsage::IndirectArgsRead,
            ));
            accesses.push((vis_id, RdgBufferUsage::GraphicsStorageRead));
        }
        scene.material_reads(rdg, &mut accesses);
        accesses.push((
            rdg.track_buffer(fb.vis_frame_buf.handle),
            RdgBufferUsage::GraphicsStorageRead,
        ));
        let raster = if self.virtual_pages {
            accesses.push((ctx.mapping, RdgBufferUsage::GraphicsStorageRead));
            accesses.push((ctx.depth, RdgBufferUsage::GraphicsStorageReadWrite));
            VsmRaster {
                frame: fb.vsm_frame_buf.device_address,
                mapping: ctx.vsm.mapping_buf.device_address,
                depth: ctx.vsm.depth_buf.device_address,
            }
        } else {
            VsmRaster::zeroed()
        };
        let header = RasterHeader {
            raster,
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
        };
        (accesses, header)
    }

    fn record_cluster_draws(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        header: RasterHeader,
        extent: Extent2D,
        buffer_accesses: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> Result<CommandBufferHandle> {
        let scene = env.gpu_scene;
        let fb = env.frame_buffers();
        let clusters = env.transient_buffer_typed(
            rdg,
            self.tri_key,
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
                self.bricks_key,
                GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u64,
            )?;
            buffer_accesses.push((b.id, RdgBufferUsage::GraphicsStorageRead));
            Some(b)
        } else {
            None
        };

        let args_handle = fb.cluster_args_buf.handle;
        let cluster_args_bda = fb.cluster_args_buf.device_address;
        let rec = env.begin_secondary(0, self.depth_format, extent)?;
        emit_mesh_indirect(
            &rec,
            self.tri_pipe,
            &ClusterShadowPush {
                header,
                shadow_clusters_bda: clusters.address,
                cluster_args_bda,
                count_word_idx: self.tri_word + 3,
                capacity: GpuSceneCache::MAX_SHADOW_CLUSTERS as u32,
            },
            args_handle,
            self.tri_word,
        );
        if let Some(bricks) = bricks {
            emit_mesh_indirect(
                &rec,
                self.brick_pipe,
                &BrickShadowPush {
                    header,
                    shadow_bricks_bda: bricks.address,
                    cluster_args_bda,
                    count_word_idx: self.brick_word + 3,
                    capacity: GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u32,
                    _pad: 0,
                    shadow_res: extent.width,
                },
                args_handle,
                self.brick_word,
            );
        }
        rec.finish()
    }
}

/// Keep original batch indices and visibility offsets. A single run (including
/// an all-caster scene) can go straight to the parallel recorder without a copy.
fn indexed_casters(batches: &[DrawBatch], near: bool) -> Cow<'_, [DrawBatch]> {
    let casts = |b: &DrawBatch| {
        if near {
            b.cast_shadow
        } else {
            b.far_shadow_caster
        }
    };
    let Some(start) = batches.iter().position(casts) else {
        return Cow::Borrowed(&[]);
    };
    let tail = &batches[start..];
    let run = tail.iter().take_while(|b| casts(b)).count();
    let rest = tail[run..].iter().filter(|b| casts(b));
    let extra = rest.clone().count();
    if extra == 0 {
        return Cow::Borrowed(&tail[..run]);
    }
    let mut selected = Vec::with_capacity(run + extra);
    selected.extend_from_slice(&tail[..run]);
    selected.extend(rest.copied());
    Cow::Owned(selected)
}

pub(super) fn record(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    ctx: &VsmContext,
    virtual_pages: bool,
) -> Result<()> {
    let scene = env.gpu_scene;
    let target = RasterTarget::new(env, ctx, virtual_pages);
    let casters = indexed_casters(&scene.world.draw_batches, virtual_pages);
    let visible = if !casters.is_empty() {
        Some(env.transient_buffer_typed(rdg, target.visible_key, target.visible_slots)?)
    } else {
        None
    };

    let (mut buffer_accesses, header) =
        target.prepare_accesses(env, rdg, ctx, visible.map(|v| v.id));
    let extent = target.smap_id.map_or(
        Extent2D {
            width: VSM_VIRTUAL_RES,
            height: VSM_VIRTUAL_RES,
        },
        |id| {
            let e = rdg.image_info(id).extent;
            Extent2D {
                width: e.width,
                height: e.height,
            }
        },
    );
    let indirect_stride = std::mem::size_of::<DrawIndexedIndirectCmd>() as u32;
    let visible_bda = visible.map_or(0, |v| v.address);
    let mut secondary_cmds = env.record_depth_batches(
        &casters,
        target.depth_format,
        extent,
        target.indexed_pipe,
        |rec, b| {
            let pc = ShadowDepthPush {
                header,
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

    if scene.clusters_active() {
        secondary_cmds.push(target.record_cluster_draws(
            env,
            rdg,
            header,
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine_rhi::IndexType;

    #[test]
    fn indexed_shadow_runs_preserve_indirect_indices_and_visibility_offsets() {
        // Every combination of disabled, near-only and near+far in five batches.
        for mut policies in 0..3_u32.pow(5) {
            let batches: [DrawBatch; 5] = std::array::from_fn(|i| {
                let policy = policies % 3;
                policies /= 3;
                DrawBatch {
                    batch_idx: i as u32,
                    base_instance: i as u32 * 7,
                    instance_count: 7,
                    index_buffer: BufferHandle::from_raw(i as u64 + 1),
                    index_type: IndexType::Uint16,
                    index_count: 36,
                    cast_shadow: policy != 0,
                    far_shadow_caster: policy == 2,
                    two_sided: false,
                    has_discard: false,
                }
            });
            for near in [true, false] {
                let selected = indexed_casters(&batches, near);
                let original = |b: &DrawBatch| (b.batch_idx, b.base_instance, b.index_buffer);
                let expected: Vec<_> = batches
                    .iter()
                    .filter(|b| {
                        if near {
                            b.cast_shadow
                        } else {
                            b.far_shadow_caster
                        }
                    })
                    .map(original)
                    .collect();
                assert_eq!(selected.iter().map(original).collect::<Vec<_>>(), expected);
                let contiguous = expected.windows(2).all(|w| w[0].0 + 1 == w[1].0);
                assert_eq!(matches!(selected, Cow::Borrowed(_)), contiguous);
            }
        }
    }
}
