//! Logical products and replacement slots. Concrete GPU accesses live with each kernel.
use crate::{RelaxAtrousDenoiser, SpatialDirect, Temporal};
use engine_render_core::{RenderSystemGraph, SystemSpec as S};

pub fn add_shadow_filter(g: &mut RenderSystemGraph) {
    g.add(
        S::new("TemporalShadow")
            .reads(&[
                "ShadowMask",
                "MotionVectors",
                "Visibility",
                "View",
                "GBuffer",
            ])
            .writes(&["FilteredShadow"]),
        Temporal::Shadow,
    );
}

pub fn add_direct_filters(g: &mut RenderSystemGraph) {
    g.add(
        S::new("TemporalDirect")
            .reads(&[
                "StochasticDirect",
                "LightVisibility",
                "MotionVectors",
                "Visibility",
                "View",
                "GBuffer",
                "WorldLightGrid",
            ])
            .writes(&["DirectHistory"]),
        Temporal::Direct,
    );
    g.add(
        S::new("SpatialDirect")
            .reads(&["DirectHistory", "StochasticDirect", "Visibility", "View"])
            .writes(&["Direct", "DiffuseExitance"]),
        SpatialDirect,
    );
}

pub fn add_diffuse_filter(g: &mut RenderSystemGraph) {
    g.add(
        S::new("RelaxAtrous")
            .reads(&["Direct", "Indirect", "GBuffer", "Visibility", "SkySpecular"])
            .writes(&["ResolvedLighting"]),
        RelaxAtrousDenoiser,
    );
}

pub fn add_reflection_filter(g: &mut RenderSystemGraph) {
    g.add(
        S::new("TemporalReflections")
            .reads(&[
                "SpecularSignal",
                "MotionVectors",
                "Visibility",
                "View",
                "GBuffer",
                "WorldLightGrid",
            ])
            .writes(&["FilteredSpecular"]),
        Temporal::Reflection,
    );
}
