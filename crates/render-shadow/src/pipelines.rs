//! Crate-local shaders and lazily compiled pipelines for `render-shadow`.
//! Split into standalone `RayShadowPipeline` (3 compute variants) and lazy `VsmPipelines`
//! (21 VSM shader targets) so hardware ray-traced shadow mode compiles zero unused VSM pipelines.

use anyhow::{Context, Result};
use engine_render_core::RenderContext;
use engine_rhi::{
    Format, PipelineHandle,
    RasterSource::{Mesh, Vertex},
    RhiPipelineBuilder,
};
use std::sync::Arc;

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct RayShadowPipeline {
        compute {
            ray_shadow => shaders::RAY_SHADOW_COMP,
            ray_shadow_fixed => shaders::RAY_SHADOW_FIXED_COMP,
            ray_shadow_no_vm => shaders::RAY_SHADOW_NO_VM_COMP,
        }
    }
}

impl RayShadowPipeline {
    #[inline]
    pub(crate) fn select(&self, rays: &engine_render_core::ray_scene::RayScene) -> PipelineHandle {
        rays.select_traversal_pipeline(
            self.ray_shadow_fixed,
            self.ray_shadow_no_vm,
            self.ray_shadow,
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CutoutPair {
    full: PipelineHandle,
    no_vm: PipelineHandle,
}

impl CutoutPair {
    const NULL: Self = Self {
        full: PipelineHandle::null(),
        no_vm: PipelineHandle::null(),
    };

    #[inline]
    pub(crate) fn select(self, has_interpreted_cutout: bool) -> PipelineHandle {
        if has_interpreted_cutout {
            self.full
        } else {
            self.no_vm
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ShadowPassPipelines {
    pub indexed: CutoutPair,
    pub tri: CutoutPair,
    pub brick: PipelineHandle,
}

struct PassShaders {
    depth_format: Format,
    frag_full: &'static [u8],
    frag_no_vm: &'static [u8],
    brick_frag: &'static [u8],
    names: [&'static str; 5],
}

impl ShadowPassPipelines {
    fn compile(pool: &mut dyn RhiPipelineBuilder, mesh: bool, s: PassShaders) -> Result<Self> {
        let mut build = |src, frag, name: &'static str| {
            pool.raster(src, Some(frag), s.depth_format).context(name)
        };
        let indexed = CutoutPair {
            full: build(Vertex(shaders::SHADOW_DEPTH_VERT), s.frag_full, s.names[0])?,
            no_vm: build(Vertex(shaders::SHADOW_DEPTH_VERT), s.frag_no_vm, s.names[1])?,
        };
        let (tri, brick) = if mesh {
            (
                CutoutPair {
                    full: build(Mesh(shaders::CLUSTER_SHADOW_MESH), s.frag_full, s.names[2])?,
                    no_vm: build(Mesh(shaders::CLUSTER_SHADOW_MESH), s.frag_no_vm, s.names[3])?,
                },
                build(Mesh(shaders::BRICK_SHADOW_MESH), s.brick_frag, s.names[4])?,
            )
        } else {
            (CutoutPair::NULL, PipelineHandle::null())
        };
        Ok(Self {
            indexed,
            tri,
            brick,
        })
    }
}

pub(crate) struct VsmPipelines {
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
    pub far: ShadowPassPipelines,
    pub near: ShadowPassPipelines,
}

impl VsmPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let reg = &env.gpu_scene.shared.pipeline_registry;
            let programs: [(&'static str, &'static [u8]); 12] = [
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
            let h = reg.compile_compute_batch(env.workers, &programs)?;
            let mesh = env.gpu_scene.supports_mesh_shader();
            let (far, near) = reg.compile_graphics_batch("render_shadow_raster", |pool| {
                let far = ShadowPassPipelines::compile(
                    pool,
                    mesh,
                    PassShaders {
                        depth_format: Format::D32Sfloat,
                        frag_full: shaders::FAR_COVERAGE_FRAG,
                        frag_no_vm: shaders::FAR_COVERAGE_NO_VM_FRAG,
                        brick_frag: shaders::BRICK_SHADOW_FRAG,
                        names: [
                            "shadow_depth",
                            "shadow_depth_no_vm",
                            "cluster_shadow_mesh",
                            "cluster_shadow_mesh_no_vm",
                            "brick_shadow_mesh",
                        ],
                    },
                )?;
                let near = ShadowPassPipelines::compile(
                    pool,
                    mesh,
                    PassShaders {
                        depth_format: Format::Undefined,
                        frag_full: shaders::VSM_RASTER_FRAG,
                        frag_no_vm: shaders::VSM_RASTER_NO_VM_FRAG,
                        brick_frag: shaders::VSM_BRICK_FRAG,
                        names: [
                            "vsm_raster",
                            "vsm_raster_no_vm",
                            "vsm_tri",
                            "vsm_tri_no_vm",
                            "vsm_brick",
                        ],
                    },
                )?;
                Ok((far, near))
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
                far,
                near,
            })
        })
    }
}
