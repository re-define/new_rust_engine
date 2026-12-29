//! Crate-local shaders and lazily compiled pipelines for `render-post`.

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct PostPipelines {
        compute {
            reconstruction_guides => shaders::RECONSTRUCTION_GUIDES_COMP,
            auto_exposure_hist => shaders::AUTO_EXPOSURE_HIST_COMP,
            auto_exposure_adapt => shaders::AUTO_EXPOSURE_ADAPT_COMP,
            bloom_prefilter => shaders::BLOOM_PREFILTER_COMP,
            bloom_down => shaders::BLOOM_DOWN_COMP,
            bloom_up => shaders::BLOOM_UP_COMP,
            post_taa_aces => shaders::POST_TAA_ACES_COMP,
            post_tonemap => shaders::POST_TONEMAP_COMP,
            debug_view => shaders::DEBUG_VIEW_COMP,
            hud => shaders::HUD_COMP,
        }
    }
}
