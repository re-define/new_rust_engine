//! Logical products and replacement slots. Concrete GPU accesses live with each kernel.
use crate::{Atmosphere, ParticleStage, Reflections, Transmission, WorldScatter};
use engine_render_core::{RenderSystemGraph, SystemSpec as S};

pub fn add_fog_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("FogInject")
            .reads(&[
                "CloudDensity",
                "View",
                "LightGrid",
                "LightBuffer",
                "SkySH",
                "VsmPool",
                "VsmMapping",
                "TLAS",
            ])
            .writes(&["FogScattering"]),
        Atmosphere::FogInject,
    );
    g.add(
        S::new("FogIntegrate")
            .reads(&["FogScattering"])
            .writes(&["VolumetricFog"]),
        Atmosphere::FogIntegrate,
    );
}

pub fn add_reflection_trace(g: &mut RenderSystemGraph) {
    g.add(
        S::new("ReflectionTrace")
            .reads(&[
                "CloudDensity",
                "View",
                "ResolvedLighting",
                "GBuffer",
                "MotionVectors",
                "Visibility",
                "SkyPrefilter",
                "SkySpecular",
                "SkySH",
                "Materials",
                "TLAS",
                "LightBuffer",
                "WorldLightGrid",
                "WorldCache",
                "DirectionalCache",
            ])
            .writes(&["SpecularSignal"]),
        Reflections::Trace,
    );
}

/// Combine the filtered reflection before tracing transmission.
pub fn add_surface_composition(g: &mut RenderSystemGraph) {
    g.add(
        S::new("ReflectionComposite")
            .reads(&[
                "ResolvedLighting",
                "SkySpecular",
                "SpecularSignal",
                "FilteredSpecular",
            ])
            .writes(&["ReflectedLighting"]),
        Reflections::Composite,
    );
    g.add(
        S::new("Transmission")
            .reads(&[
                "CloudDensity",
                "ResolvedLighting",
                "ReflectedLighting",
                "SkyPrefilter",
                "SkySH",
                "Visibility",
                "View",
                "TLAS",
                "WorldLightGrid",
                "LightBuffer",
                "Materials",
                "GBuffer",
            ])
            .writes(&["TransmittedLighting"]),
        Transmission,
    );
}

pub fn add_atmosphere(g: &mut RenderSystemGraph) {
    g.add(
        S::new("Atmosphere")
            .reads(&[
                "View",
                "CloudDensity",
                "LightBuffer",
                "SkySH",
                "ResolvedLighting",
                "ReflectedLighting",
                "TransmittedLighting",
                "SkyView",
                "SkyAerial",
                "Visibility",
                "VolumetricFog",
            ])
            .writes(&["Hdr"]),
        Atmosphere::Composite,
    );
}

pub fn add_particle_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("WorldScatter")
            .reads(&["View"])
            .writes(&["PcgPoints"]),
        WorldScatter,
    );
    g.add(
        S::new("ParticleClear")
            .reads(&["PcgPoints"])
            .writes(&["ParticleEnergy"]),
        ParticleStage::Clear,
    );
    g.add(
        S::new("ParticleSplat")
            .reads(&["View", "PcgPoints", "Visibility"])
            .writes(&["ParticleEnergy"]),
        ParticleStage::Splat,
    );
    g.add(
        S::new("ParticleComposite")
            .reads(&["ParticleEnergy"])
            .writes(&["Hdr"]),
        ParticleStage::Composite,
    );
}
