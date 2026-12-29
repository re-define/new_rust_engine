//! Logical products and replacement slots. Concrete GPU accesses live with each kernel.
use crate::{RelaxAtrousDenoiser, temporal::Temporal};
use engine_render_core::{GraphProduct, RenderSystemGraph, SystemSpec as S, prod};

pub fn add_shadow_filter(g: &mut RenderSystemGraph) {
    g.add(
        S::new("TemporalShadow")
            .reads(&[
                prod::ShadowMask::NAME,
                prod::MotionVectors::NAME,
                prod::Visibility::NAME,
                prod::View::NAME,
                prod::GBuffer::NAME,
            ])
            .writes(&[prod::FilteredShadow::NAME]),
        Temporal::Shadow,
    );
}

pub fn add_diffuse_filter(g: &mut RenderSystemGraph) {
    g.add(
        S::new("RelaxAtrous")
            .reads(&[
                prod::Direct::NAME,
                prod::Indirect::NAME,
                prod::GBuffer::NAME,
                prod::View::NAME,
                prod::Visibility::NAME,
                prod::SkySpecular::NAME,
            ])
            .writes(&[prod::ResolvedLighting::NAME]),
        RelaxAtrousDenoiser,
    );
}

pub fn add_reflection_filter(g: &mut RenderSystemGraph) {
    g.add(
        S::new("TemporalReflections")
            .reads(&[
                prod::SpecularSignal::NAME,
                prod::MotionVectors::NAME,
                prod::Visibility::NAME,
                prod::View::NAME,
                prod::GBuffer::NAME,
                prod::WorldLightGrid::NAME,
            ])
            .writes(&[prod::FilteredSpecular::NAME]),
        Temporal::Reflection,
    );
}
