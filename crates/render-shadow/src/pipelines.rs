//! Crate-local shaders and lazily compiled pipelines for `render-shadow`.

use anyhow::{Context, Result};
use engine_render_core::RenderContext;
use engine_rhi::{
    Format, PipelineHandle,
    RasterSource::{Mesh, Vertex},
    RayTracingBackend,
};
use std::sync::Arc;

mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

pub(crate) struct ShadowPipelines {
    pub vsm_check: PipelineHandle,
    pub vsm_indexed: PipelineHandle,
    pub vsm_seed: PipelineHandle,
    pub vsm_nodes: PipelineHandle,
    pub vsm_retry: PipelineHandle,
    pub vsm_cull: PipelineHandle,
    pub vsm_clear: PipelineHandle,
    pub vsm_invalidate: PipelineHandle,
    pub vsm_mark: PipelineHandle,
    pub vsm_allocate: PipelineHandle,
    pub vsm_populate: PipelineHandle,
    pub shadow_mask: PipelineHandle,
    pub ray_shadow: PipelineHandle,
    pub shadow_depth: PipelineHandle,
    pub vsm_raster: PipelineHandle,
    pub cluster_shadow_mesh: PipelineHandle,
    pub brick_shadow_mesh: PipelineHandle,
    pub vsm_tri: PipelineHandle,
    pub vsm_brick: PipelineHandle,
}

impl ShadowPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.features.get_or_init(|| {
            let reg = &env.gpu_scene.pipeline_registry;
            let rays = env.gpu_scene.device.supports_ray_queries();
            let mut programs: Vec<(&'static str, &'static [u8])> = vec![
                ("vsm_check", shaders::VSM_CHECK_COMP),
                ("vsm_indexed", shaders::VSM_INDEXED_COMP),
                ("vsm_seed", shaders::VSM_SEED_COMP),
                ("vsm_nodes", shaders::VSM_NODES_COMP),
                ("vsm_retry", shaders::VSM_RETRY_COMP),
                ("vsm_cull", shaders::VSM_CULL_COMP),
                ("vsm_clear", shaders::VSM_CLEAR_COMP),
                ("vsm_invalidate", shaders::VSM_INVALIDATE_COMP),
                ("vsm_mark", shaders::VSM_MARK_COMP),
                ("vsm_allocate", shaders::VSM_ALLOCATE_COMP),
                ("vsm_populate", shaders::VSM_POPULATE_COMP),
                ("shadow_mask", shaders::SHADOW_MASK_COMP),
            ];
            if rays {
                programs.push(("ray_shadow", shaders::RAY_SHADOW_COMP));
            }
            let h = reg.compile_compute_batch(env.workers, &programs)?;
            let ray_shadow = if rays { h[12] } else { PipelineHandle::null() };

            let mesh = env.gpu_scene.device.supports_mesh_shader;
            let depth = Format::D32Sfloat;
            let atlas = Format::Undefined;
            let (
                shadow_depth,
                vsm_raster,
                cluster_shadow_mesh,
                brick_shadow_mesh,
                vsm_tri,
                vsm_brick,
            ) = reg.compile_graphics_batch("render_shadow_raster", |pool| {
                let shadow_depth = pool
                    .raster(
                        Vertex(shaders::SHADOW_DEPTH_VERT),
                        Some(shaders::FAR_COVERAGE_FRAG),
                        depth,
                    )
                    .context("shadow_depth")?;
                let vsm_raster = pool
                    .raster(
                        Vertex(shaders::SHADOW_DEPTH_VERT),
                        Some(shaders::VSM_RASTER_FRAG),
                        atlas,
                    )
                    .context("vsm_raster")?;
                let [csm, bsm, vt, vb] = if mesh {
                    [
                        pool.raster(
                            Mesh(shaders::CLUSTER_SHADOW_MESH),
                            Some(shaders::FAR_COVERAGE_FRAG),
                            depth,
                        )
                        .context("cluster_shadow_mesh")?,
                        pool.raster(
                            Mesh(shaders::BRICK_SHADOW_MESH),
                            Some(shaders::BRICK_SHADOW_FRAG),
                            depth,
                        )
                        .context("brick_shadow_mesh")?,
                        pool.raster(
                            Mesh(shaders::CLUSTER_SHADOW_MESH),
                            Some(shaders::VSM_RASTER_FRAG),
                            atlas,
                        )
                        .context("vsm_tri")?,
                        pool.raster(
                            Mesh(shaders::BRICK_SHADOW_MESH),
                            Some(shaders::VSM_BRICK_FRAG),
                            atlas,
                        )
                        .context("vsm_brick")?,
                    ]
                } else {
                    [PipelineHandle::null(); 4]
                };
                Ok((shadow_depth, vsm_raster, csm, bsm, vt, vb))
            })?;

            Ok(Self {
                vsm_check: h[0],
                vsm_indexed: h[1],
                vsm_seed: h[2],
                vsm_nodes: h[3],
                vsm_retry: h[4],
                vsm_cull: h[5],
                vsm_clear: h[6],
                vsm_invalidate: h[7],
                vsm_mark: h[8],
                vsm_allocate: h[9],
                vsm_populate: h[10],
                shadow_mask: h[11],
                ray_shadow,
                shadow_depth,
                vsm_raster,
                cluster_shadow_mesh,
                brick_shadow_mesh,
                vsm_tri,
                vsm_brick,
            })
        })
    }
}
