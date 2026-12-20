//! Crate-local shaders and lazily compiled pipelines for `render-material`.

use anyhow::Result;
use engine_render_core::RenderContext;
use engine_rhi::PipelineHandle;
use std::sync::Arc;

mod shaders {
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
        env.gpu_scene.features.get_or_init(|| {
            let h = env.gpu_scene.pipeline_registry.compile_compute_batch(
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
