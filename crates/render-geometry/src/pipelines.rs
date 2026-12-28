//! Crate-local shaders and lazily compiled feature-scoped pipeline bundles for `render-geometry`.

use anyhow::{Context, Result};
use engine_render_core::RenderContext;
use engine_rhi::{
    CullMode, Format, GraphicsPipelineDesc, PipelineHandle,
    RasterSource::{Mesh, Vertex},
};
use std::sync::Arc;

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

/// Always-used core visibility culling, Hi-Z, and triangle rasterization pipelines.
pub(crate) struct GeometryPipelines {
    pub gpu_scene_scatter: PipelineHandle,
    pub cull_frustum: PipelineHandle,
    pub hiz_build: PipelineHandle,
    pub cluster_instances: PipelineHandle,
    pub cluster_bvh: PipelineHandle,
    pub cluster_occlusion: PipelineHandle,
    pub cluster_soft_rast: PipelineHandle,
    pub geometry_vis: PipelineHandle,
    pub geometry_vis_cull: PipelineHandle,
    pub geometry_vis_opaque: PipelineHandle,
    pub geometry_vis_opaque_cull: PipelineHandle,
    pub cluster_mesh: PipelineHandle,
    pub cluster_opaque: PipelineHandle,
    pub cluster_opaque_twosided: PipelineHandle,
}

impl GeometryPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let reg = &env.gpu_scene.shared.pipeline_registry;
            let h = reg.compile_compute_batch(
                env.workers,
                &[
                    ("gpu_scene_scatter", shaders::GPU_SCENE_SCATTER_COMP),
                    ("cull_frustum", shaders::CULL_FRUSTUM_COMP),
                    ("hiz_build", shaders::HIZ_BUILD_COMP),
                    ("cluster_instances", shaders::CLUSTER_INSTANCES_COMP),
                    ("cluster_bvh", shaders::CLUSTER_BVH_COMP),
                    ("cluster_occlusion", shaders::CLUSTER_OCCLUSION_COMP),
                    ("cluster_soft_rast", shaders::CLUSTER_SOFT_RAST_COMP),
                ],
            )?;
            let mesh = env.gpu_scene.supports_mesh_shader();
            let depth = Format::D32Sfloat;
            let (
                geometry_vis,
                geometry_vis_cull,
                geometry_vis_opaque,
                geometry_vis_opaque_cull,
                cluster_mesh,
                cluster_opaque,
                cluster_opaque_twosided,
            ) = reg.compile_graphics_batch("render_geometry_raster", |pool| {
                let geometry_vis = pool
                    .raster(
                        Vertex(shaders::GEOMETRY_VIS_VERT),
                        Some(shaders::GEOMETRY_VIS_FRAG),
                        depth,
                    )
                    .context("geometry_vis")?;
                let geometry_vis_cull = pool
                    .graphics(
                        &GraphicsPipelineDesc::depth_only(
                            Vertex(shaders::GEOMETRY_VIS_VERT),
                            Some(shaders::GEOMETRY_VIS_FRAG),
                            depth,
                        )
                        .with_cull_mode(CullMode::Back),
                    )
                    .context("geometry_vis_cull")?;
                let geometry_vis_opaque = pool
                    .raster(
                        Vertex(shaders::GEOMETRY_VIS_VERT),
                        Some(shaders::GEOMETRY_VIS_OPAQUE_FRAG),
                        depth,
                    )
                    .context("geometry_vis_opaque")?;
                let geometry_vis_opaque_cull = pool
                    .graphics(
                        &GraphicsPipelineDesc::depth_only(
                            Vertex(shaders::GEOMETRY_VIS_VERT),
                            Some(shaders::GEOMETRY_VIS_OPAQUE_FRAG),
                            depth,
                        )
                        .with_cull_mode(CullMode::Back),
                    )
                    .context("geometry_vis_opaque_cull")?;
                let [cm, co, cot] = if mesh {
                    [
                        pool.raster(
                            Mesh(shaders::CLUSTER_MESH_MESH),
                            Some(shaders::VIS_TRI_FRAG),
                            depth,
                        )
                        .context("cluster_mesh")?,
                        pool.graphics(
                            &GraphicsPipelineDesc::depth_only(
                                Mesh(shaders::CLUSTER_OPAQUE_MESH),
                                Some(shaders::VIS_OPAQUE_FRAG),
                                depth,
                            )
                            .with_cull_mode(CullMode::Back),
                        )
                        .context("cluster_opaque")?,
                        pool.raster(
                            Mesh(shaders::CLUSTER_OPAQUE_MESH),
                            Some(shaders::VIS_OPAQUE_FRAG),
                            depth,
                        )
                        .context("cluster_opaque_twosided")?,
                    ]
                } else {
                    [PipelineHandle::null(); 3]
                };
                Ok((
                    geometry_vis,
                    geometry_vis_cull,
                    geometry_vis_opaque,
                    geometry_vis_opaque_cull,
                    cm,
                    co,
                    cot,
                ))
            })?;
            Ok(Self {
                gpu_scene_scatter: h[0],
                cull_frustum: h[1],
                hiz_build: h[2],
                cluster_instances: h[3],
                cluster_bvh: h[4],
                cluster_occlusion: h[5],
                cluster_soft_rast: h[6],
                geometry_vis,
                geometry_vis_cull,
                geometry_vis_opaque,
                geometry_vis_opaque_cull,
                cluster_mesh,
                cluster_opaque,
                cluster_opaque_twosided,
            })
        })
    }
}

/// Lazily compiled Nanite Tessellation sub-bundle (skipped in non-tessellated scenes).
pub(crate) struct TessPipelines {
    pub cluster_tess_rast: PipelineHandle,
    pub tess_seed_occluded: PipelineHandle,
    pub tess_init_split_args: PipelineHandle,
    pub tess_patch_split: PipelineHandle,
    pub tess_patch_rasterize: PipelineHandle,
}

impl TessPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let h = env.gpu_scene.shared.pipeline_registry.compile_compute_batch(
                env.workers,
                &[
                    ("cluster_tess_rast", shaders::CLUSTER_TESS_RAST_COMP),
                    ("tess_seed_occluded", shaders::TESS_SEED_OCCLUDED_COMP),
                    ("tess_init_split_args", shaders::TESS_INIT_SPLIT_ARGS_COMP),
                    ("tess_patch_split", shaders::TESS_PATCH_SPLIT_COMP),
                    ("tess_patch_rasterize", shaders::TESS_PATCH_RASTERIZE_COMP),
                ],
            )?;
            Ok(Self {
                cluster_tess_rast: h[0],
                tess_seed_occluded: h[1],
                tess_init_split_args: h[2],
                tess_patch_split: h[3],
                tess_patch_rasterize: h[4],
            })
        })
    }
}

/// Lazily compiled 4×4×4 sparse voxel brick DDA sub-bundle (skipped in scenes without voxel trees).
pub(crate) struct BrickPipelines {
    pub brick_depth_prefix: PipelineHandle,
    pub brick_depth_scatter: PipelineHandle,
    pub brick_soft_rast: PipelineHandle,
    pub brick_mesh: PipelineHandle,
}

impl BrickPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let reg = &env.gpu_scene.shared.pipeline_registry;
            let h = reg.compile_compute_batch(
                env.workers,
                &[
                    ("brick_depth_prefix", shaders::BRICK_DEPTH_PREFIX_COMP),
                    ("brick_depth_scatter", shaders::BRICK_DEPTH_SCATTER_COMP),
                    ("brick_soft_rast", shaders::BRICK_SOFT_RAST_COMP),
                ],
            )?;
            let brick_mesh = if env.gpu_scene.supports_mesh_shader() {
                reg.compile_graphics_batch("render_geometry_brick", |pool| {
                    pool.raster(
                        Mesh(shaders::BRICK_MESH_MESH),
                        Some(shaders::BRICK_FRAG_FRAG),
                        Format::D32Sfloat,
                    )
                    .context("brick_mesh")
                })?
            } else {
                PipelineHandle::null()
            };
            Ok(Self {
                brick_depth_prefix: h[0],
                brick_depth_scatter: h[1],
                brick_soft_rast: h[2],
                brick_mesh,
            })
        })
    }
}

/// Lazily compiled raster-audit diagnostic sub-bundle (only compiled under `--raster-audit`).
pub(crate) struct AuditPipelines {
    pub cluster_soft_rast_audit: PipelineHandle,
    pub cluster_mesh_audit: PipelineHandle,
    pub cluster_opaque_audit: PipelineHandle,
    pub cluster_opaque_twosided_audit: PipelineHandle,
}

impl AuditPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let reg = &env.gpu_scene.shared.pipeline_registry;
            let h = reg.compile_compute_batch(
                env.workers,
                &[(
                    "cluster_soft_rast_audit",
                    shaders::CLUSTER_SOFT_RAST_AUDIT_COMP,
                )],
            )?;
            let depth = Format::D32Sfloat;
            let [cma, coa, cota] = if env.gpu_scene.supports_mesh_shader() {
                reg.compile_graphics_batch("render_geometry_audit", |pool| {
                    Ok([
                        pool.raster(
                            Mesh(shaders::CLUSTER_MESH_MESH),
                            Some(shaders::VIS_TRI_AUDIT_FRAG),
                            depth,
                        )
                        .context("cluster_mesh_audit")?,
                        pool.graphics(
                            &GraphicsPipelineDesc::depth_only(
                                Mesh(shaders::CLUSTER_OPAQUE_MESH),
                                Some(shaders::VIS_OPAQUE_AUDIT_FRAG),
                                depth,
                            )
                            .with_cull_mode(CullMode::Back),
                        )
                        .context("cluster_opaque_audit")?,
                        pool.raster(
                            Mesh(shaders::CLUSTER_OPAQUE_MESH),
                            Some(shaders::VIS_OPAQUE_AUDIT_FRAG),
                            depth,
                        )
                        .context("cluster_opaque_twosided_audit")?,
                    ])
                })?
            } else {
                [PipelineHandle::null(); 3]
            };
            Ok(Self {
                cluster_soft_rast_audit: h[0],
                cluster_mesh_audit: cma,
                cluster_opaque_audit: coa,
                cluster_opaque_twosided_audit: cota,
            })
        })
    }
}
