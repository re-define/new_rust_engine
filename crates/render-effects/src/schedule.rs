//! Logical products and replacement slots. Concrete GPU accesses live with each kernel.
use crate::{Atmosphere, ParticleStage, Reflections, Transmission, WorldScatter};
use engine_render_core::{GraphProduct, RenderSystemGraph, SystemSpec as S, prod};

pub fn add_reflection_trace(g: &mut RenderSystemGraph) {
    g.add(
        S::new("ReflectionTrace")
            .reads(&[
                prod::CloudDensity::NAME,
                prod::View::NAME,
                prod::ResolvedLighting::NAME,
                prod::GBuffer::NAME,
                prod::MotionVectors::NAME,
                prod::Visibility::NAME,
                prod::SkyPrefilter::NAME,
                prod::SkySpecular::NAME,
                prod::SkySH::NAME,
                prod::Materials::NAME,
                prod::TLAS::NAME,
                prod::LightBuffer::NAME,
                prod::WorldLightGrid::NAME,
                prod::WorldCache::NAME,
                prod::DirectionalCache::NAME,
            ])
            .writes(&[prod::SpecularSignal::NAME]),
        Reflections::Trace,
    );
}

/// Combine the filtered reflection before tracing transmission.
pub fn add_surface_composition(g: &mut RenderSystemGraph) {
    g.add(
        S::new("ReflectionComposite")
            .reads(&[
                prod::ResolvedLighting::NAME,
                prod::SkySpecular::NAME,
                prod::SpecularSignal::NAME,
                prod::FilteredSpecular::NAME,
            ])
            .writes(&[prod::ReflectedLighting::NAME]),
        Reflections::Composite,
    );
    g.add(
        S::new("Transmission")
            .reads(&[
                prod::CloudDensity::NAME,
                prod::ResolvedLighting::NAME,
                prod::ReflectedLighting::NAME,
                prod::SkyPrefilter::NAME,
                prod::SkySH::NAME,
                prod::Visibility::NAME,
                prod::View::NAME,
                prod::TLAS::NAME,
                prod::WorldLightGrid::NAME,
                prod::LightBuffer::NAME,
                prod::Materials::NAME,
                prod::GBuffer::NAME,
            ])
            .writes(&[prod::TransmittedLighting::NAME]),
        Transmission,
    );
}

pub fn add_atmosphere(g: &mut RenderSystemGraph) {
    g.add(
        S::new("Atmosphere")
            .reads(&[
                prod::View::NAME,
                prod::CloudDensity::NAME,
                prod::LightBuffer::NAME,
                prod::SkySH::NAME,
                prod::ResolvedLighting::NAME,
                prod::ReflectedLighting::NAME,
                prod::TransmittedLighting::NAME,
                prod::SkyView::NAME,
                prod::SkyAerial::NAME,
                prod::Visibility::NAME,
            ])
            .writes(&[prod::Hdr::NAME]),
        Atmosphere,
    );
}

pub fn add_particle_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("WorldScatter")
            .reads(&[prod::View::NAME])
            .writes(&[prod::PcgPoints::NAME]),
        WorldScatter,
    );
    g.add(
        S::new("ParticleClear")
            .reads(&[prod::PcgPoints::NAME])
            .writes(&[prod::ParticleEnergy::NAME]),
        ParticleStage::Clear,
    );
    g.add(
        S::new("ParticleSplat")
            .reads(&[
                prod::View::NAME,
                prod::PcgPoints::NAME,
                prod::Visibility::NAME,
            ])
            .writes(&[prod::ParticleEnergy::NAME]),
        ParticleStage::Splat,
    );
    g.add(
        S::new("ParticleComposite")
            .reads(&[prod::ParticleEnergy::NAME])
            .writes(&[prod::Hdr::NAME]),
        ParticleStage::Composite,
    );
}
