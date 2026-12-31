//! Logical products and replacement slots. Concrete GPU accesses live with each kernel.
mod indirect;
pub use indirect::add_indirect_systems;
pub(crate) use indirect::{ProbeHits, ProbeVolume};

use crate::direct::DirectFilter;
use crate::{
    DirectLighting, FilterLightVisibility, Gtao, LightGrid, SkyLut, WorldLightGrid, WorldOccluders,
};
use engine_render_core::{GraphProduct, RenderSystemGraph, SystemSpec as S, prod};

/// Publish the sky, ambient occlusion and the view and world light grids.
pub fn add_environment_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("CloudField")
            .reads(&[prod::View::NAME])
            .writes(&[prod::CloudDensity::NAME]),
        SkyLut::Clouds,
    );
    g.add(
        S::new("SkyTransmittance")
            .reads(&[prod::View::NAME])
            .writes(&[prod::Transmittance::NAME]),
        SkyLut::Transmittance,
    );
    g.add(
        S::new("SkyMultiScatter")
            .reads(&[prod::Transmittance::NAME])
            .writes(&[prod::MultiScatter::NAME]),
        SkyLut::MultiScatter,
    );
    g.add(
        S::new("SkyView")
            .reads(&[
                prod::View::NAME,
                prod::CloudDensity::NAME,
                prod::LightBuffer::NAME,
                prod::Transmittance::NAME,
                prod::MultiScatter::NAME,
            ])
            .writes(&[prod::SkyView::NAME]),
        SkyLut::View,
    );
    g.add(
        S::new("SkyAerial")
            .reads(&[
                prod::View::NAME,
                prod::CloudDensity::NAME,
                prod::LightBuffer::NAME,
                prod::Transmittance::NAME,
                prod::MultiScatter::NAME,
            ])
            .writes(&[prod::SkyAerial::NAME]),
        SkyLut::Aerial,
    );
    g.add(
        S::new("SkyIrradiance")
            .reads(&[
                prod::View::NAME,
                prod::LightBuffer::NAME,
                prod::SkyView::NAME,
                prod::Transmittance::NAME,
            ])
            .writes(&[prod::SkySH::NAME]),
        SkyLut::Irradiance,
    );
    g.add(
        S::new("SkyPrefilter")
            .reads(&[prod::View::NAME, prod::SkyView::NAME])
            .writes(&[prod::SkyPrefilter::NAME]),
        SkyLut::Prefilter,
    );
    g.add(
        S::new("GtaoSample")
            .reads(&[prod::Visibility::NAME, prod::HiZ::NAME, prod::GBuffer::NAME])
            .writes(&[prod::RawAO::NAME]),
        Gtao::Sample,
    );
    g.add(
        S::new("GtaoBilateral")
            .reads(&[
                prod::RawAO::NAME,
                prod::Visibility::NAME,
                prod::GBuffer::NAME,
            ])
            .writes(&[prod::AO::NAME]),
        Gtao::Bilateral,
    );
    g.add(
        S::new("LightGrid")
            .reads(&[prod::LightBuffer::NAME, prod::View::NAME])
            .writes(&[prod::LightGrid::NAME]),
        LightGrid,
    );
    g.add(
        S::new("WorldLightGrid")
            .reads(&[prod::LightBuffer::NAME, prod::View::NAME])
            .writes(&[prod::WorldLampGrid::NAME]),
        WorldLightGrid,
    );
    g.add(
        S::new("WorldOccluders")
            .reads(&[
                prod::View::NAME,
                prod::WorldLampGrid::NAME,
                prod::Instances::NAME,
            ])
            .writes(&[prod::WorldLightGrid::NAME]),
        WorldOccluders,
    );
}

/// Publish direct and environment lighting, then update visibility guides.
pub fn add_direct_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("MegaLightsGenerate")
            .reads(&[
                prod::View::NAME,
                prod::GBuffer::NAME,
                prod::Visibility::NAME,
                prod::MotionVectors::NAME,
                prod::Materials::NAME,
                prod::LightBuffer::NAME,
                prod::LightGrid::NAME,
                prod::WorldLightGrid::NAME,
            ])
            .writes(&[prod::LightProposals::NAME]),
        DirectLighting::Generate,
    );
    g.add(
        S::new("MegaLightsVisibility")
            .reads(&[
                prod::View::NAME,
                prod::Visibility::NAME,
                prod::LightProposals::NAME,
                prod::HiZ::NAME,
                prod::ShadingMask::NAME,
                prod::TLAS::NAME,
                prod::LightBuffer::NAME,
                prod::Materials::NAME,
                prod::TexturePages::NAME,
            ])
            .writes(&[
                prod::LocalLightSamples::NAME,
                prod::LightVisibilityVotes::NAME,
            ]),
        DirectLighting::Visibility,
    );
    g.add(
        S::new("DirectLighting")
            .reads(&[
                prod::WorldLightGrid::NAME,
                prod::MotionVectors::NAME,
                prod::CloudDensity::NAME,
                prod::GBuffer::NAME,
                prod::Visibility::NAME,
                prod::ShadowMask::NAME,
                prod::FilteredShadow::NAME,
                prod::LocalLightSamples::NAME,
                prod::Materials::NAME,
                prod::TexturePages::NAME,
                prod::LightBuffer::NAME,
                prod::LightGrid::NAME,
                prod::View::NAME,
                prod::AO::NAME,
                prod::SkyPrefilter::NAME,
                prod::SkySH::NAME,
                prod::TLAS::NAME,
            ])
            .writes(&[
                prod::Direct::NAME,
                prod::DiffuseExitance::NAME,
                prod::Indirect::NAME,
                prod::SkySpecular::NAME,
                prod::StochasticDirect::NAME,
            ]),
        DirectLighting::Shade,
    );
    g.add(
        S::new("FilterLightVisibility")
            .reads(&[prod::View::NAME, prod::LightVisibilityVotes::NAME])
            .writes(&[prod::LightVisibility::NAME]),
        FilterLightVisibility,
    );
    g.add(
        S::new("TemporalDirect")
            .reads(&[
                prod::StochasticDirect::NAME,
                prod::MotionVectors::NAME,
                prod::Visibility::NAME,
                prod::View::NAME,
                prod::GBuffer::NAME,
                prod::WorldLightGrid::NAME,
                prod::Materials::NAME,
            ])
            .writes(&[prod::DirectHistory::NAME]),
        DirectFilter::Temporal,
    );
    g.add(
        S::new("SpatialDirect")
            .reads(&[
                prod::DirectHistory::NAME,
                prod::StochasticDirect::NAME,
                prod::GBuffer::NAME,
                prod::Materials::NAME,
                prod::Visibility::NAME,
                prod::View::NAME,
            ])
            .writes(&[prod::Direct::NAME, prod::DiffuseExitance::NAME]),
        DirectFilter::Spatial,
    );
}
