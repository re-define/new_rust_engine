//! Crate-local shaders and lazily compiled pipelines for `render-denoise`.

use anyhow::Result;
use engine_render_core::RenderContext;
use engine_rhi::PipelineHandle;
use std::sync::Arc;

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

pub(crate) struct DenoisePipelines {
    pub denoise_atrous: PipelineHandle,
    pub temporal_shadow: PipelineHandle,
    pub temporal_specular: PipelineHandle,
}

impl DenoisePipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let handles = env.gpu_scene.shared.pipeline_registry.compile_compute_batch(
                env.workers,
                &[
                    ("denoise_atrous", shaders::DENOISE_ATROUS_COMP),
                    ("temporal_shadow", shaders::TEMPORAL_SHADOW_COMP),
                    ("temporal_specular", shaders::TEMPORAL_SPECULAR_COMP),
                ],
            )?;
            Ok(Self {
                denoise_atrous: handles[0],
                temporal_shadow: handles[1],
                temporal_specular: handles[2],
            })
        })
    }
}
