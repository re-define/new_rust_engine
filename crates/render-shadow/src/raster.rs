//! Near physical pages and the far cascade share draw encoding.
use super::*;
use engine_rhi::RenderEncoder;

pub(super) fn record(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    ctx: &VsmContext,
    virtual_pages: bool,
) -> Result<()> {
    let scene = env.gpu_scene;
    let vsm = &ctx.vsm;
    let fb = env.frame_buffers();
    let smap_id = (!virtual_pages).then_some(ctx.far_map);
    let (pass_name, indirect, visible_key, visible_slots, tri_key, bricks_key, tri, brick) =
        if virtual_pages {
            (
                "VsmRasterDirtyPages",
                &fb.indirect_near_buf,
                engine_render_core::buf::VSM_VISIBLE_NEAR,
                (GpuSceneCache::INDEXED_DRAW_SLOT_BYTES / 4)
                    * engine_render_core::layout::VSM_PAGE_WIDTHS.len() as u64,
                engine_render_core::buf::VSM_NEAR_TRIANGLES,
                engine_render_core::buf::VSM_NEAR_BRICKS,
                cluster_args::SHADOW_NEAR_TRI,
                cluster_args::SHADOW_NEAR_BRICK,
            )
        } else {
            (
                "ShadowDepthPass_Far",
                &fb.indirect_far_buf,
                engine_render_core::buf::VSM_VISIBLE_FAR,
                GpuSceneCache::INDEXED_DRAW_SLOT_BYTES / 4,
                engine_render_core::buf::VSM_FAR_TRIANGLES,
                engine_render_core::buf::VSM_FAR_BRICKS,
                cluster_args::SHADOW_FAR_TRI,
                cluster_args::SHADOW_FAR_BRICK,
            )
        };
    let casters: Vec<_> = scene
        .world
        .draw_batches
        .iter()
        .copied()
        .filter(|b| {
            if virtual_pages {
                b.cast_shadow
            } else {
                b.far_shadow_caster
            }
        })
        .collect();
    let visible = if !casters.is_empty() {
        Some(env.transient_buffer_typed(rdg, visible_key, visible_slots)?)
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
        if virtual_pages {
            buffer_accesses.push((ctx.frame, RdgBufferUsage::GraphicsStorageRead));
        }
    }
    if let Some(vis) = visible {
        buffer_accesses.push((
            rdg.track_buffer(indirect.handle),
            RdgBufferUsage::IndirectArgsRead,
        ));
        buffer_accesses.push((vis.id, RdgBufferUsage::GraphicsStorageRead));
    }
    scene.material_reads(rdg, &mut buffer_accesses);
    buffer_accesses.push((
        rdg.track_buffer(fb.vis_frame_buf.handle),
        RdgBufferUsage::GraphicsStorageRead,
    ));
    let raster = if virtual_pages {
        buffer_accesses.push((ctx.mapping, RdgBufferUsage::GraphicsStorageRead));
        buffer_accesses.push((ctx.depth, RdgBufferUsage::GraphicsStorageReadWrite));
        VsmRaster {
            frame: fb.vsm_frame_buf.device_address,
            mapping: vsm.mapping_buf.device_address,
            depth: vsm.depth_buf.device_address,
        }
    } else {
        VsmRaster::zeroed()
    };
    let cam_bda = fb.camera_buf.device_address;
    let inst_bda = scene.world.instances_gpu_buf.device_address;
    let skin_bda = fb.skins_gpu_buf.device_address;
    let depth_format = if virtual_pages {
        Format::Undefined
    } else {
        Format::D32Sfloat
    };
    let sm_ext = smap_id.map_or(
        Extent2D {
            width: 1024,
            height: 1024,
        },
        |id| {
            let extent = rdg.image_info(id).extent;
            Extent2D {
                width: extent.width,
                height: extent.height,
            }
        },
    );
    let pipelines = &ctx.pipes;
    let indirect_stride = std::mem::size_of::<DrawIndexedIndirectCmd>() as u32;
    let pipeline = if virtual_pages {
        pipelines.vsm_raster
    } else {
        pipelines.shadow_depth
    };
    let visible_bda = visible.map_or(0, |v| v.address);
    let mut secondary_cmds =
        env.record_depth_batches(&casters, depth_format, sm_ext, pipeline, |rec, b| {
            let pc = ShadowDepthPush {
                raster,
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                visible_indices_bda: visible_bda,
                base_instance: if virtual_pages {
                    b.base_instance * engine_render_core::layout::VSM_PAGE_WIDTHS.len() as u32
                } else {
                    b.base_instance
                },
                _pad: 0,
            };
            rec.bind_index_buffer(b.index_buffer, 0, b.index_type);
            rec.push_constants(&pc);
            rec.draw_indexed_indirect(
                indirect.handle,
                u64::from(b.batch_idx) * u64::from(indirect_stride),
                1,
                indirect_stride,
            );
        })?;

    // Append Coarse-LOD Mesh Shader Cluster DAG Shadow Casters!
    if clusters_active {
        let clusters =
            env.transient_buffer_typed(rdg, tri_key, GpuSceneCache::MAX_SHADOW_CLUSTERS as u64)?;
        let has_voxels = scene.has_voxel_bricks();
        buffer_accesses.extend([
            (
                rdg.track_buffer(fb.cluster_args_buf.handle),
                RdgBufferUsage::IndirectAndGraphicsRead,
            ),
            (clusters.id, RdgBufferUsage::GraphicsStorageRead),
        ]);
        let bricks = if has_voxels {
            let b = env.transient_buffer_typed(
                rdg,
                bricks_key,
                GpuSceneCache::MAX_SHADOW_BRICK_JOBS as u64,
            )?;
            buffer_accesses.push((b.id, RdgBufferUsage::GraphicsStorageRead));
            Some(b)
        } else {
            None
        };
        let rec = env.begin_secondary(0, depth_format, sm_ext)?;
        let pc = ClusterShadowPush {
            raster,
            camera_bda: cam_bda,
            instances_bda: inst_bda,
            skin_mats_bda: skin_bda,
            shadow_clusters_bda: clusters.address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: tri + 3,
            capacity: GpuSceneCache::MAX_SHADOW_CLUSTERS as u32,
        };
        rec.bind_graphics_pipeline(if virtual_pages {
            pipelines.vsm_tri
        } else {
            pipelines.cluster_shadow_mesh
        });
        rec.push_constants(&pc);
        rec.draw_mesh_tasks_indirect(fb.cluster_args_buf.handle, u64::from(tri) * 4, 1, 16);

        // UE 5.7 VSM Nanite Voxels: Near & Far Cascade `4×4×4` Sparse Voxel Brick Shadow DDA!
        if let Some(bricks) = bricks {
            let bpc = BrickShadowPush {
                raster,
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                shadow_bricks_bda: bricks.address,
                cluster_args_bda: fb.cluster_args_buf.device_address,
                count_word_idx: brick + 3,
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
            rec.draw_mesh_tasks_indirect(fb.cluster_args_buf.handle, u64::from(brick) * 4, 1, 16);
        }
        secondary_cmds.push(rec.finish()?);
    }

    rdg.add_system(
        pass_name,
        RdgQueue::Graphics,
        smap_id
            .map(|id| RdgImageAccess::all(id, RdgUsage::DepthAttachmentWrite))
            .into_iter()
            .collect(),
        buffer_accesses,
        GpuCommand::GraphicsSecondary {
            rendering: DynamicRenderingPassDesc {
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: sm_ext,
                },
                color_attachments: vec![],
                depth_attachment: smap_id.map(|id| DynamicAttachmentDesc {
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
