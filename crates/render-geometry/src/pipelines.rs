//! Crate-local shaders and lazily compiled feature-scoped pipeline bundles for `render-geometry`.

use anyhow::{Context, Result};
use engine_render_core::RenderContext;
use engine_rhi::{
    CullMode, Format, GraphicsPipelineDesc, PipelineHandle,
    RasterSource::{self, Mesh, Vertex},
    RhiPipelineBuilder,
};
use std::sync::Arc;

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

const _: () = assert!(
    shaders::GEOMETRY_VIS_NO_VM_FRAG_PUSH_BYTES == shaders::GEOMETRY_VIS_FRAG_PUSH_BYTES
        && shaders::VIS_TRI_NO_VM_FRAG_PUSH_BYTES == shaders::VIS_TRI_FRAG_PUSH_BYTES
);

fn depth_pipeline(
    builder: &mut dyn RhiPipelineBuilder,
    source: RasterSource<'_>,
    fragment: &[u8],
    cull: CullMode,
    label: &'static str,
) -> Result<PipelineHandle> {
    builder
        .graphics(
            &GraphicsPipelineDesc::depth_only(source, Some(fragment), Format::D32Sfloat)
                .with_cull_mode(cull),
        )
        .context(label)
}

/// Three-bin mesh-shader visibility pipelines (coverage + no-VM coverage, culled opaque, two-sided opaque).
#[derive(Clone, Copy)]
pub(crate) struct ClusterMeshPipelines {
    pub coverage: PipelineHandle,
    pub coverage_no_vm: PipelineHandle,
    pub opaque: PipelineHandle,
    pub opaque_twosided: PipelineHandle,
}

impl ClusterMeshPipelines {
    fn null() -> Self {
        Self {
            coverage: PipelineHandle::null(),
            coverage_no_vm: PipelineHandle::null(),
            opaque: PipelineHandle::null(),
            opaque_twosided: PipelineHandle::null(),
        }
    }

    #[inline]
    pub(crate) fn select_coverage(&self, has_interpreted_cutout: bool) -> PipelineHandle {
        if has_interpreted_cutout {
            self.coverage
        } else {
            self.coverage_no_vm
        }
    }

    fn compile(
        builder: &mut dyn RhiPipelineBuilder,
        coverage_frag: &[u8],
        coverage_no_vm_frag: Option<&[u8]>,
        opaque_frag: &[u8],
        labels: [&'static str; 4],
    ) -> Result<Self> {
        let coverage = depth_pipeline(
            builder,
            Mesh(shaders::CLUSTER_MESH_MESH),
            coverage_frag,
            CullMode::None,
            labels[0],
        )?;
        let coverage_no_vm = match coverage_no_vm_frag {
            Some(frag) => depth_pipeline(
                builder,
                Mesh(shaders::CLUSTER_MESH_MESH),
                frag,
                CullMode::None,
                labels[1],
            )?,
            None => coverage,
        };
        Ok(Self {
            coverage,
            coverage_no_vm,
            opaque: depth_pipeline(
                builder,
                Mesh(shaders::CLUSTER_OPAQUE_MESH),
                opaque_frag,
                CullMode::Back,
                labels[2],
            )?,
            opaque_twosided: depth_pipeline(
                builder,
                Mesh(shaders::CLUSTER_OPAQUE_MESH),
                opaque_frag,
                CullMode::None,
                labels[3],
            )?,
        })
    }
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
    pub geometry_vis_no_vm: PipelineHandle,
    pub geometry_vis_cull: PipelineHandle,
    pub geometry_vis_cull_no_vm: PipelineHandle,
    pub geometry_vis_opaque: PipelineHandle,
    pub geometry_vis_opaque_cull: PipelineHandle,
    pub cluster: ClusterMeshPipelines,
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
            reg.compile_graphics_batch("render_geometry_raster", |builder| {
                let vert = Vertex(shaders::GEOMETRY_VIS_VERT);
                Ok(Self {
                    gpu_scene_scatter: h[0],
                    cull_frustum: h[1],
                    hiz_build: h[2],
                    cluster_instances: h[3],
                    cluster_bvh: h[4],
                    cluster_occlusion: h[5],
                    cluster_soft_rast: h[6],
                    geometry_vis: depth_pipeline(
                        builder,
                        vert,
                        shaders::GEOMETRY_VIS_FRAG,
                        CullMode::None,
                        "geometry_vis",
                    )?,
                    geometry_vis_no_vm: depth_pipeline(
                        builder,
                        vert,
                        shaders::GEOMETRY_VIS_NO_VM_FRAG,
                        CullMode::None,
                        "geometry_vis_no_vm",
                    )?,
                    geometry_vis_cull: depth_pipeline(
                        builder,
                        vert,
                        shaders::GEOMETRY_VIS_FRAG,
                        CullMode::Back,
                        "geometry_vis_cull",
                    )?,
                    geometry_vis_cull_no_vm: depth_pipeline(
                        builder,
                        vert,
                        shaders::GEOMETRY_VIS_NO_VM_FRAG,
                        CullMode::Back,
                        "geometry_vis_cull_no_vm",
                    )?,
                    geometry_vis_opaque: depth_pipeline(
                        builder,
                        vert,
                        shaders::GEOMETRY_VIS_OPAQUE_FRAG,
                        CullMode::None,
                        "geometry_vis_opaque",
                    )?,
                    geometry_vis_opaque_cull: depth_pipeline(
                        builder,
                        vert,
                        shaders::GEOMETRY_VIS_OPAQUE_FRAG,
                        CullMode::Back,
                        "geometry_vis_opaque_cull",
                    )?,
                    cluster: if mesh {
                        ClusterMeshPipelines::compile(
                            builder,
                            shaders::VIS_TRI_FRAG,
                            Some(shaders::VIS_TRI_NO_VM_FRAG),
                            shaders::VIS_OPAQUE_FRAG,
                            [
                                "cluster_mesh",
                                "cluster_mesh_no_vm",
                                "cluster_opaque",
                                "cluster_opaque_twosided",
                            ],
                        )?
                    } else {
                        ClusterMeshPipelines::null()
                    },
                })
            })
        })
    }
}

// Lazily compiled Nanite Tessellation sub-bundle (skipped in non-tessellated scenes).
engine_render_core::define_compute_pipelines! {
    pub(crate) struct TessPipelines {
        compute {
            cluster_tess_rast => shaders::CLUSTER_TESS_RAST_COMP,
            tess_seed_occluded => shaders::TESS_SEED_OCCLUDED_COMP,
            tess_init_split_args => shaders::TESS_INIT_SPLIT_ARGS_COMP,
            tess_patch_split => shaders::TESS_PATCH_SPLIT_COMP,
            tess_patch_rasterize => shaders::TESS_PATCH_RASTERIZE_COMP,
        }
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
                reg.compile_graphics_batch("render_geometry_brick", |builder| {
                    depth_pipeline(
                        builder,
                        Mesh(shaders::BRICK_MESH_MESH),
                        shaders::BRICK_FRAG_FRAG,
                        CullMode::None,
                        "brick_mesh",
                    )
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
    pub cluster: ClusterMeshPipelines,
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
            let cluster = if env.gpu_scene.supports_mesh_shader() {
                reg.compile_graphics_batch("render_geometry_audit", |builder| {
                    ClusterMeshPipelines::compile(
                        builder,
                        shaders::VIS_TRI_AUDIT_FRAG,
                        None,
                        shaders::VIS_OPAQUE_AUDIT_FRAG,
                        [
                            "cluster_mesh_audit",
                            "cluster_mesh_audit",
                            "cluster_opaque_audit",
                            "cluster_opaque_twosided_audit",
                        ],
                    )
                })?
            } else {
                ClusterMeshPipelines::null()
            };
            Ok(Self {
                cluster_soft_rast_audit: h[0],
                cluster,
            })
        })
    }
}
