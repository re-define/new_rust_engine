//! Indirect lighting graph topology: WorldCache, directional/irradiance probe
//! volumes, Gi12 screen gather and world-space irradiance field.
use crate::radiance::pick;
use crate::{Gi12, IrradianceField, LightingCache, ProbeUpdate};
use engine_render_core::{GraphProduct, RenderSystemGraph, SystemSpec as S, prod};

/// Only traces consume direct lighting. Allocation and placement can start earlier.
pub fn add_indirect_systems(g: &mut RenderSystemGraph) {
    world_cache(g);
    place_probes(g);
    add_probe_volume::<false>(g);
    gather_probes(g);
    irradiance_field(g);
}

fn world_cache(g: &mut RenderSystemGraph) {
    g.add(
        S::new("PrepareWorldCache")
            .reads(&[prod::View::NAME])
            .writes(&[prod::WorldAllocator::NAME]),
        LightingCache::Prepare,
    );
    g.add(
        S::new("RetireWorldCache")
            .reads(&[
                prod::View::NAME,
                prod::WorldAllocator::NAME,
                prod::WorldLightGrid::NAME,
            ])
            .writes(&[prod::WorldRetired::NAME, prod::WorldSums::NAME]),
        LightingCache::Retire,
    );
    g.add(
        S::new("DefragWorldCache")
            .reads(&[prod::WorldRetired::NAME])
            .writes(&[prod::WorldDirectory::NAME]),
        LightingCache::Defrag,
    );
    g.add(
        S::new("TraceWorldCache")
            .reads(&[
                prod::View::NAME,
                prod::HiZ::NAME,
                prod::WorldDirectory::NAME,
                prod::SkyPrefilter::NAME,
                prod::WorldLightGrid::NAME,
                prod::TLAS::NAME,
                prod::Materials::NAME,
                prod::GBuffer::NAME,
                prod::DiffuseExitance::NAME,
                prod::Visibility::NAME,
                prod::MotionVectors::NAME,
            ])
            .writes(&[prod::WorldPaths::NAME, prod::WorldReservations::NAME]),
        LightingCache::Trace,
    );
    g.add(
        S::new("DirectWorldCache")
            .reads(&[
                prod::SkySH::NAME,
                prod::View::NAME,
                prod::WorldPaths::NAME,
                prod::WorldReservations::NAME,
                prod::WorldLightGrid::NAME,
                prod::LightBuffer::NAME,
                prod::Materials::NAME,
                prod::TLAS::NAME,
                prod::CloudDensity::NAME,
            ])
            .writes(&[prod::LitWorldPaths::NAME]),
        LightingCache::Direct,
    );
    g.add(
        S::new("PropagateWorldCache")
            .reads(&[
                prod::View::NAME,
                prod::LitWorldPaths::NAME,
                prod::WorldSums::NAME,
                prod::WorldLightGrid::NAME,
                prod::CloudDensity::NAME,
            ])
            .writes(&[prod::WorldObservations::NAME]),
        LightingCache::Propagate,
    );
    g.add(
        S::new("PublishWorldCache")
            .reads(&[
                prod::View::NAME,
                prod::WorldObservations::NAME,
                prod::WorldReservations::NAME,
            ])
            .writes(&[prod::WorldCache::NAME]),
        LightingCache::Publish,
    );
}

fn place_probes(g: &mut RenderSystemGraph) {
    g.add(
        S::new("GiPrepare")
            .reads(&[
                prod::View::NAME,
                prod::TLAS::NAME,
                prod::LightBuffer::NAME,
                prod::WorldCache::NAME,
            ])
            .writes(&[prod::GiResources::NAME, prod::GiPrevious::NAME]),
        Gi12::Prepare,
    );
    g.add(
        S::new("GiPlaceUniform")
            .reads(&[
                prod::View::NAME,
                prod::GiResources::NAME,
                prod::GBuffer::NAME,
                prod::Materials::NAME,
                prod::Visibility::NAME,
            ])
            .writes(&[prod::UniformProbes::NAME]),
        Gi12::Place,
    );
    g.add(
        S::new("GiMarkAdaptive")
            .reads(&[
                prod::View::NAME,
                prod::UniformProbes::NAME,
                prod::GBuffer::NAME,
                prod::Materials::NAME,
                prod::Visibility::NAME,
            ])
            .writes(&[prod::UncoveredSurfaces::NAME]),
        Gi12::Mark,
    );
    g.add(
        S::new("GiSpawnAdaptive")
            .reads(&[
                prod::UniformProbes::NAME,
                prod::UncoveredSurfaces::NAME,
                prod::View::NAME,
            ])
            .writes(&[prod::GiPlacement::NAME]),
        Gi12::Spawn,
    );
    g.add(
        S::new("GiProjectBrdf")
            .reads(&[
                prod::GiPlacement::NAME,
                prod::View::NAME,
                prod::GBuffer::NAME,
                prod::Visibility::NAME,
                prod::Materials::NAME,
                prod::MotionVectors::NAME,
                prod::GiPrevious::NAME,
                prod::WorldLightGrid::NAME,
            ])
            .writes(&[prod::GiSeeds::NAME]),
        Gi12::ProjectBrdf,
    );
}

pub(crate) struct ProbeVolume<const IRRADIANCE: bool>;

impl<const IRRADIANCE: bool> GraphProduct for ProbeVolume<IRRADIANCE> {
    const NAME: &str = pick::<IRRADIANCE>(prod::RadianceVolume::NAME, prod::IrradianceVolume::NAME);
    const ASYNC_COMPUTE: bool = if IRRADIANCE {
        prod::IrradianceVolume::ASYNC_COMPUTE
    } else {
        prod::RadianceVolume::ASYNC_COMPUTE
    };
}

pub(crate) struct ProbeHits<const IRRADIANCE: bool>;

impl<const IRRADIANCE: bool> GraphProduct for ProbeHits<IRRADIANCE> {
    const NAME: &str = pick::<IRRADIANCE>(prod::RadianceHits::NAME, prod::IrradianceHits::NAME);
    const ASYNC_COMPUTE: bool = true;
}

fn add_probe_volume<const IRRADIANCE: bool>(g: &mut RenderSystemGraph) {
    struct Specs<const IRRADIANCE: bool>;
    impl<const IRRADIANCE: bool> Specs<IRRADIANCE> {
        const VOLUME: &str = ProbeVolume::<IRRADIANCE>::NAME;
        const DEMAND: &str =
            pick::<IRRADIANCE>(prod::RadianceDemand::NAME, prod::IrradianceDemand::NAME);
        const PRIORITIES: &str = pick::<IRRADIANCE>(
            prod::RadiancePriorities::NAME,
            prod::IrradiancePriorities::NAME,
        );
        const CUTOFF: &str =
            pick::<IRRADIANCE>(prod::RadianceCutoff::NAME, prod::IrradianceCutoff::NAME);
        const QUEUE: &str =
            pick::<IRRADIANCE>(prod::RadianceQueue::NAME, prod::IrradianceQueue::NAME);
        const GUIDE_OUT: &str =
            pick::<IRRADIANCE>(prod::RadianceBrdf::NAME, prod::FieldOffsets::NAME);
        const TILES: &str =
            pick::<IRRADIANCE>(prod::RadianceTiles::NAME, prod::IrradianceTiles::NAME);
        const HITS: &str = ProbeHits::<IRRADIANCE>::NAME;
        const RAW: &str = pick::<IRRADIANCE>(prod::RadianceRaw::NAME, prod::IrradianceRaw::NAME);
        const FILTERED: &str =
            pick::<IRRADIANCE>(prod::RadianceFiltered::NAME, prod::IrradianceFiltered::NAME);
        const PUBLISHED: &str =
            pick::<IRRADIANCE>(prod::DirectionalCache::NAME, prod::FieldRays::NAME);

        const ALL: [(S, ProbeUpdate<IRRADIANCE>); 10] = [
            (
                S::new(pick::<IRRADIANCE>("RadianceBegin", "IrradianceBegin"))
                    .reads(&[prod::View::NAME])
                    .writes(&[Self::VOLUME]),
                ProbeUpdate::Begin,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceMark", "IrradianceMark"))
                    .reads(if IRRADIANCE {
                        &[
                            prod::View::NAME,
                            Self::VOLUME,
                            prod::Visibility::NAME,
                            prod::GBuffer::NAME,
                        ]
                    } else {
                        &[
                            prod::View::NAME,
                            Self::VOLUME,
                            prod::GiSeeds::NAME,
                            prod::Visibility::NAME,
                            prod::GBuffer::NAME,
                        ]
                    })
                    .writes(&[Self::DEMAND]),
                ProbeUpdate::Mark,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceRank", "IrradianceRank"))
                    .reads(&[prod::View::NAME, Self::DEMAND, prod::WorldLightGrid::NAME])
                    .writes(&[Self::PRIORITIES]),
                ProbeUpdate::Rank,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceBudget", "IrradianceBudget"))
                    .reads(&[Self::PRIORITIES])
                    .writes(&[Self::CUTOFF]),
                ProbeUpdate::Budget,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceCompact", "IrradianceCompact"))
                    .reads(&[Self::CUTOFF, Self::PRIORITIES])
                    .writes(&[Self::QUEUE]),
                ProbeUpdate::Compact,
            ),
            (
                S::new(pick::<IRRADIANCE>(
                    "RadianceScatterBrdf",
                    "IrradianceRelocate",
                ))
                .reads(if IRRADIANCE {
                    &[
                        prod::View::NAME,
                        Self::QUEUE,
                        prod::Visibility::NAME,
                        prod::GBuffer::NAME,
                    ]
                } else {
                    &[
                        prod::View::NAME,
                        Self::QUEUE,
                        prod::GiSeeds::NAME,
                        prod::Visibility::NAME,
                        prod::GBuffer::NAME,
                    ]
                })
                .writes(&[Self::GUIDE_OUT]),
                ProbeUpdate::Guide,
            ),
            (
                S::new(pick::<IRRADIANCE>(
                    "RadianceBuildTiles",
                    "IrradianceBuildTiles",
                ))
                .reads(&[Self::QUEUE, Self::GUIDE_OUT])
                .writes(&[Self::TILES]),
                ProbeUpdate::Tiles,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceTrace", "IrradianceTrace"))
                    .reads(&[
                        prod::View::NAME,
                        Self::QUEUE,
                        Self::TILES,
                        prod::Materials::NAME,
                        prod::TLAS::NAME,
                    ])
                    .writes(&[Self::HITS]),
                ProbeUpdate::Trace,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceDecode", "IrradianceDecode"))
                    .reads(&[
                        prod::View::NAME,
                        prod::WorldCache::NAME,
                        Self::QUEUE,
                        Self::HITS,
                        prod::Materials::NAME,
                        prod::LightBuffer::NAME,
                        prod::WorldLightGrid::NAME,
                        prod::TLAS::NAME,
                        prod::GBuffer::NAME,
                        prod::Visibility::NAME,
                        prod::MotionVectors::NAME,
                        prod::DiffuseExitance::NAME,
                        prod::CloudDensity::NAME,
                        prod::SkySH::NAME,
                    ])
                    .writes(&[Self::RAW]),
                ProbeUpdate::Decode,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceFilter", "IrradianceFilter"))
                    .reads(&[
                        Self::RAW,
                        Self::QUEUE,
                        prod::View::NAME,
                        prod::WorldLightGrid::NAME,
                    ])
                    .writes(&[Self::FILTERED, Self::PUBLISHED]),
                ProbeUpdate::Filter,
            ),
        ];
    }
    for (spec, stage) in Specs::<IRRADIANCE>::ALL {
        g.add(spec, stage);
    }
}

fn gather_probes(g: &mut RenderSystemGraph) {
    g.add(
        S::new("GiScheduleRays")
            .reads(&[
                prod::GiSeeds::NAME,
                prod::DirectionalCache::NAME,
                prod::WorldLightGrid::NAME,
                prod::View::NAME,
                prod::MotionVectors::NAME,
                prod::GiPrevious::NAME,
            ])
            .writes(&[prod::GiRayQueue::NAME]),
        Gi12::Schedule,
    );
    g.add(
        S::new("GiTrace")
            .reads(&[
                prod::SkySH::NAME,
                prod::View::NAME,
                prod::HiZ::NAME,
                prod::CloudDensity::NAME,
                prod::GiSeeds::NAME,
                prod::GiRayQueue::NAME,
                prod::WorldCache::NAME,
                prod::DirectionalCache::NAME,
                prod::WorldLightGrid::NAME,
                prod::Materials::NAME,
                prod::TLAS::NAME,
                prod::LightBuffer::NAME,
                prod::GBuffer::NAME,
                prod::MotionVectors::NAME,
                prod::DiffuseExitance::NAME,
                prod::Visibility::NAME,
            ])
            .writes(&[prod::GiFirstHit::NAME, prod::GiBounceQueue::NAME]),
        Gi12::Trace,
    );
    g.add(
        S::new("GiBounce")
            .reads(&[
                prod::SkySH::NAME,
                prod::View::NAME,
                prod::CloudDensity::NAME,
                prod::SkyPrefilter::NAME,
                prod::GiFirstHit::NAME,
                prod::GiRayQueue::NAME,
                prod::GiBounceQueue::NAME,
                prod::WorldCache::NAME,
                prod::WorldLightGrid::NAME,
                prod::Materials::NAME,
                prod::TLAS::NAME,
                prod::LightBuffer::NAME,
                prod::GBuffer::NAME,
                prod::MotionVectors::NAME,
                prod::DiffuseExitance::NAME,
                prod::Visibility::NAME,
            ])
            .writes(&[prod::GiRayLights::NAME]),
        Gi12::Bounce,
    );
    g.add(
        S::new("GiScatter")
            .reads(&[
                prod::View::NAME,
                prod::GiSeeds::NAME,
                prod::GiRayLights::NAME,
                prod::GiRayQueue::NAME,
            ])
            .writes(&[prod::GiDirections::NAME]),
        Gi12::Scatter,
    );
    g.add(
        S::new("GiFilter1")
            .reads(&[
                prod::View::NAME,
                prod::GiSeeds::NAME,
                prod::GiDirections::NAME,
            ])
            .writes(&[prod::GiDenoised1::NAME]),
        Gi12::Filter1,
    );
    g.add(
        S::new("GiFilter2")
            .reads(&[
                prod::View::NAME,
                prod::GiSeeds::NAME,
                prod::GiDenoised1::NAME,
            ])
            .writes(&[prod::GiDenoised2::NAME]),
        Gi12::Filter2,
    );
    g.add(
        S::new("GiFilter3")
            .reads(&[
                prod::View::NAME,
                prod::GiSeeds::NAME,
                prod::GiDenoised2::NAME,
            ])
            .writes(&[prod::GiFiltered::NAME, prod::GiProbes::NAME]),
        Gi12::Filter3,
    );
    g.add(
        S::new("GiResolve")
            .reads(&[
                prod::SkySH::NAME,
                prod::View::NAME,
                prod::WorldCache::NAME,
                prod::WorldLightGrid::NAME,
                prod::GiResources::NAME,
                prod::GiPrevious::NAME,
                prod::GiProbes::NAME,
                prod::MotionVectors::NAME,
                prod::GBuffer::NAME,
                prod::Visibility::NAME,
                prod::Indirect::NAME,
            ])
            .writes(&[
                prod::Indirect::NAME,
                prod::GiPixels::NAME,
                prod::DiffuseSignal::NAME,
            ]),
        Gi12::Resolve,
    );
}

fn irradiance_field(g: &mut RenderSystemGraph) {
    add_probe_volume::<true>(g);
    g.add(
        S::new("IrradianceIntegrate")
            .reads(&[prod::FieldRays::NAME, prod::IrradianceQueue::NAME])
            .writes(&[prod::FieldIrradiance::NAME]),
        IrradianceField::Integrate,
    );
    g.add(
        S::new("IrradianceOcclusion")
            .reads(&[prod::FieldRays::NAME, prod::IrradianceQueue::NAME])
            .writes(&[prod::FieldMoments::NAME]),
        IrradianceField::Occlusion,
    );
    g.add(
        S::new("IrradianceInterpolate")
            .reads(&[
                prod::View::NAME,
                prod::FieldIrradiance::NAME,
                prod::FieldMoments::NAME,
                prod::Visibility::NAME,
                prod::Materials::NAME,
                prod::GBuffer::NAME,
                prod::MotionVectors::NAME,
            ])
            .writes(&[prod::FieldSamples::NAME]),
        IrradianceField::Interpolate,
    );
    g.add(
        S::new("IrradianceResolve")
            .reads(&[
                prod::SkySH::NAME,
                prod::View::NAME,
                prod::FieldSamples::NAME,
                prod::FieldIrradiance::NAME,
                prod::FieldMoments::NAME,
                prod::WorldCache::NAME,
                prod::WorldLightGrid::NAME,
                prod::GBuffer::NAME,
                prod::Visibility::NAME,
                prod::Materials::NAME,
                prod::MotionVectors::NAME,
                prod::Indirect::NAME,
            ])
            .writes(&[
                prod::Indirect::NAME,
                prod::FieldPixels::NAME,
                prod::DiffuseSignal::NAME,
            ]),
        IrradianceField::Resolve,
    );
}
