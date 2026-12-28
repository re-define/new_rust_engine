//! Crate-local shaders and lazily compiled pipelines for `render-denoise`.

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct DenoisePipelines {
        compute {
            denoise_atrous => shaders::DENOISE_ATROUS_COMP,
            temporal_shadow => shaders::TEMPORAL_SHADOW_COMP,
            temporal_specular => shaders::TEMPORAL_SPECULAR_COMP,
        }
    }
}
