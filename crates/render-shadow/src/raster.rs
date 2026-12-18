//! Near physical pages and the far cascade share draw encoding.
use super::*;

pub(super) fn record(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &RenderBlackboard,
    virtual_pages: bool,
) -> Result<()> {
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
    let [near_clusters, far_clusters] = fb.shadow_triangle_queues();
    let smap_id = (!virtual_pages).then_some(bb.shadow_map_far);
    let (pass_name, indirect, visible, clusters, bricks, tri, brick) = if virtual_pages {
        (
            "VsmRasterDirtyPages",
            &fb.indirect_near_buf,
            &fb.visible_near_buf,
            near_clusters,
            &fb.shadow_near_bricks_buf,
            cluster_args::SHADOW_NEAR_TRI,
            cluster_args::SHADOW_NEAR_BRICK,
        )
    } else {
        (
            "ShadowDepthPass_Far",
            &fb.indirect_far_buf,
            &fb.visible_far_buf,
            far_clusters,
            &fb.shadow_far_bricks_buf,
            cluster_args::SHADOW_FAR_TRI,
            cluster_args::SHADOW_FAR_BRICK,
        )
    };
    let mut buffer_accesses = vec![
        (
            rdg.track_buffer(scene.instances_gpu_buf.handle),
            RdgBufferUsage::GraphicsStorageRead,
        ),
        (
            rdg.track_buffer(indirect.handle),
            RdgBufferUsage::IndirectArgsRead,
        ),
        (
            rdg.track_buffer(visible.handle),
            RdgBufferUsage::GraphicsStorageRead,
        ),
    ];
    scene.material_reads(rdg, &mut buffer_accesses);
    buffer_accesses.push((
        rdg.track_buffer(fb.vis_frame_buf.handle),
        RdgBufferUsage::GraphicsStorageRead,
    ));
    let raster = if virtual_pages {
        buffer_accesses.push((
            rdg.track_buffer(scene.vsm_mapping_buf.handle),
            RdgBufferUsage::GraphicsStorageRead,
        ));
        buffer_accesses.push((
            rdg.track_buffer(scene.vsm_depth_buf.handle),
            RdgBufferUsage::GraphicsStorageReadWrite,
        ));
        VsmRaster {
            frame: fb.vsm_frame_buf.device_address,
            mapping: scene.vsm_mapping_buf.device_address,
            depth: scene.vsm_depth_buf.device_address,
        }
    } else {
        VsmRaster::zeroed()
    };
    let casters: Vec<_> = scene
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
    let cam_bda = fb.camera_buf.device_address;
    let inst_bda = scene.instances_gpu_buf.device_address;
    let skin_bda = fb.skins_gpu_buf.device_address;
    let dag_active = scene.device.supports_mesh_shader
        && scene.active_dag_instance_count > 0
        && scene.active_instance_count > 0;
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
        env.record_depth_batches(&casters, depth_format, sm_ext, pipeline, |rec, b| {
            let pc = ShadowDepthPush {
                raster,
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                visible_indices_bda: visible.device_address,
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

    // Append Coarse-LOD `VK_EXT_mesh_shader` Cluster DAG Shadow Casters!
    if dag_active && let Some(mesh_fn) = env.gpu_scene.device.mesh_shader_fn.as_ref() {
        buffer_accesses.extend([
            (
                rdg.track_buffer(fb.cluster_args_buf.handle),
                RdgBufferUsage::IndirectAndGraphicsRead,
            ),
            (
                rdg.track_buffer(clusters.handle),
                RdgBufferUsage::GraphicsStorageRead,
            ),
            (
                rdg.track_buffer(bricks.handle),
                RdgBufferUsage::GraphicsStorageRead,
            ),
        ]);
        let rec = env.begin_secondary(0, depth_format, sm_ext)?;
        let pc = ClusterShadowPush {
            raster,
            camera_bda: cam_bda,
            instances_bda: inst_bda,
            skin_mats_bda: skin_bda,
            shadow_clusters_bda: clusters.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: tri + 3,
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
            fb.cluster_args_buf.handle,
            u64::from(tri) * 4,
            1,
            16,
        );

        // UE 5.7 VSM Nanite Voxels: Near & Far Cascade `4×4×4` Sparse Voxel Brick Shadow DDA!
        {
            let bpc = BrickShadowPush {
                raster,
                camera_bda: cam_bda,
                instances_bda: inst_bda,
                skin_mats_bda: skin_bda,
                shadow_bricks_bda: bricks.device_address,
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
            rec.draw_mesh_tasks_indirect_ext(
                mesh_fn,
                fb.cluster_args_buf.handle,
                u64::from(brick) * 4,
                1,
                16,
            );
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
