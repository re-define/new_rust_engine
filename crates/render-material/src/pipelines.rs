//! Crate-local shaders and lazily compiled pipelines for `render-material`.

use anyhow::{Context, Result};
use engine_render_core::RenderContext;
use engine_rhi::{
    ColorBlendAttachment, CompareOp, CullMode, Format, FrontFace, GraphicsPipelineDesc,
    GraphicsShaderStages, PipelineHandle, PolygonMode, SampleCount,
};
use std::sync::Arc;

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

pub(crate) struct MaterialPipelines {
    pub material_bin_count: PipelineHandle,
    pub material_bin_count_audit: PipelineHandle,
    pub material_bin_reserve: PipelineHandle,
    pub material_bin_scatter: PipelineHandle,
    pub material_resolve_pbr: PipelineHandle,
    pub material_resolve_pbr_extended: PipelineHandle,
    pub material_resolve_toon: PipelineHandle,
    pub material_resolve_foliage: PipelineHandle,
    pub material_resolve_water: PipelineHandle,
    pub material_resolve_emitter: PipelineHandle,
    pub material_resolve_terrain: PipelineHandle,
}

impl MaterialPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let h = env.gpu_scene.shared.pipeline_registry.compile_compute_batch(
                env.workers,
                &[
                    ("material_bin_count", shaders::MATERIAL_BIN_COUNT_COMP),
                    (
                        "material_bin_count_audit",
                        shaders::MATERIAL_BIN_COUNT_AUDIT_COMP,
                    ),
                    ("material_bin_reserve", shaders::MATERIAL_BIN_RESERVE_COMP),
                    ("material_bin_scatter", shaders::MATERIAL_BIN_SCATTER_COMP),
                    ("material_resolve_pbr", shaders::MATERIAL_RESOLVE_PBR_COMP),
                    (
                        "material_resolve_pbr_extended",
                        shaders::MATERIAL_RESOLVE_PBR_EXTENDED_COMP,
                    ),
                    ("material_resolve_toon", shaders::MATERIAL_RESOLVE_TOON_COMP),
                    (
                        "material_resolve_foliage",
                        shaders::MATERIAL_RESOLVE_FOLIAGE_COMP,
                    ),
                    (
                        "material_resolve_water",
                        shaders::MATERIAL_RESOLVE_WATER_COMP,
                    ),
                    (
                        "material_resolve_emitter",
                        shaders::MATERIAL_RESOLVE_EMITTER_COMP,
                    ),
                    (
                        "material_resolve_terrain",
                        shaders::MATERIAL_RESOLVE_TERRAIN_COMP,
                    ),
                ],
            )?;
            Ok(Self {
                material_bin_count: h[0],
                material_bin_count_audit: h[1],
                material_bin_reserve: h[2],
                material_bin_scatter: h[3],
                material_resolve_pbr: h[4],
                material_resolve_pbr_extended: h[5],
                material_resolve_toon: h[6],
                material_resolve_foliage: h[7],
                material_resolve_water: h[8],
                material_resolve_emitter: h[9],
                material_resolve_terrain: h[10],
            })
        })
    }
}

/// Lazily compiled Runtime Virtual Texture baking pipelines (skipped in non-RVT scenes).
pub(crate) struct RvtPipelines {
    pub rvt_raster: PipelineHandle,
    pub rvt_finalize: PipelineHandle,
}

impl RvtPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let h = env
                .gpu_scene
                .shared
                .pipeline_registry
                .compile_compute_batch(env.workers, &[("rvt_finalize", shaders::RVT_FINALIZE_COMP)])?;
            let rvt_formats = [
                Format::R8G8B8A8Unorm,
                Format::R8G8B8A8Unorm,
                Format::R16G16B16A16Sfloat,
            ];
            let rvt_blends = [ColorBlendAttachment::opaque(); 3];
            let rvt_raster = env
                .gpu_scene
                .shared
                .pipeline_registry
                .compile_graphics_batch("render_material_rvt", |pool| {
                    pool.graphics(&GraphicsPipelineDesc {
                        stages: GraphicsShaderStages::Vertex {
                            vertex: shaders::RVT_BAKE_VERT,
                            fragment: Some(shaders::RVT_BAKE_FRAG),
                        },
                        entry_point: "main",
                        color_formats: &rvt_formats,
                        color_blends: &rvt_blends,
                        depth_format: Format::D32Sfloat,
                        depth_test: true,
                        depth_write: true,
                        depth_compare: CompareOp::Greater,
                        cull_mode: CullMode::None,
                        front_face: FrontFace::CounterClockwise,
                        polygon_mode: PolygonMode::Fill,
                        samples: SampleCount::Type1,
                        depth_bias: None,
                        specialization: &[],
                    })
                    .context("rvt_raster")
                })?;
            Ok(Self {
                rvt_raster,
                rvt_finalize: h[0],
            })
        })
    }
}
