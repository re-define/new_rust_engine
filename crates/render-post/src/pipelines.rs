//! Crate-local shaders and lazily compiled pipelines for `render-post`.

use anyhow::Result;
use engine_render_core::RenderContext;
use engine_rhi::PipelineHandle;
use std::sync::Arc;

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

pub(crate) struct PostPipelines {
    pub reconstruction_guides: PipelineHandle,
    pub auto_exposure_hist: PipelineHandle,
    pub auto_exposure_adapt: PipelineHandle,
    pub bloom_prefilter: PipelineHandle,
    pub bloom_down: PipelineHandle,
    pub bloom_up: PipelineHandle,
    pub post_taa_aces: PipelineHandle,
    pub post_tonemap: PipelineHandle,
    pub debug_view: PipelineHandle,
}

impl PostPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let h = env.gpu_scene.shared.pipeline_registry.compile_compute_batch(
                env.workers,
                &[
                    ("reconstruction_guides", shaders::RECONSTRUCTION_GUIDES_COMP),
                    ("auto_exposure_hist", shaders::AUTO_EXPOSURE_HIST_COMP),
                    ("auto_exposure_adapt", shaders::AUTO_EXPOSURE_ADAPT_COMP),
                    ("bloom_prefilter", shaders::BLOOM_PREFILTER_COMP),
                    ("bloom_down", shaders::BLOOM_DOWN_COMP),
                    ("bloom_up", shaders::BLOOM_UP_COMP),
                    ("post_taa_aces", shaders::POST_TAA_ACES_COMP),
                    ("post_tonemap", shaders::POST_TONEMAP_COMP),
                    ("debug_view", shaders::DEBUG_VIEW_COMP),
                ],
            )?;
            Ok(Self {
                reconstruction_guides: h[0],
                auto_exposure_hist: h[1],
                auto_exposure_adapt: h[2],
                bloom_prefilter: h[3],
                bloom_down: h[4],
                bloom_up: h[5],
                post_taa_aces: h[6],
                post_tonemap: h[7],
                debug_view: h[8],
            })
        })
    }
}
