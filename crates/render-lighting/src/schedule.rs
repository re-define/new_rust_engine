//! Logical products and replacement slots. Concrete GPU accesses live with each kernel.
use crate::direct::DirectFilter;
use crate::{
    DirectLighting, FilterLightVisibility, Gi12, Gtao, IrradianceField, LightGrid, LightingCache,
    ProbeUpdate, SkyLut, WorldLightGrid, WorldOccluders,
};
use engine_render_core::{RenderSystemGraph, SystemSpec as S};

/// Publish the sky, ambient occlusion and the view and world light grids.
pub fn add_environment_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("CloudField")
            .reads(&["View"])
            .writes(&["CloudDensity"]),
        SkyLut::Clouds,
    );
    g.add(
        S::new("SkyTransmittance")
            .reads(&["View"])
            .writes(&["Transmittance"]),
        SkyLut::Transmittance,
    );
    g.add(
        S::new("SkyMultiScatter")
            .reads(&["Transmittance"])
            .writes(&["MultiScatter"]),
        SkyLut::MultiScatter,
    );
    g.add(
        S::new("SkyView")
            .reads(&[
                "View",
                "CloudDensity",
                "LightBuffer",
                "Transmittance",
                "MultiScatter",
            ])
            .writes(&["SkyView"]),
        SkyLut::View,
    );
    g.add(
        S::new("SkyAerial")
            .reads(&[
                "View",
                "CloudDensity",
                "LightBuffer",
                "Transmittance",
                "MultiScatter",
            ])
            .writes(&["SkyAerial"]),
        SkyLut::Aerial,
    );
    g.add(
        S::new("SkyIrradiance")
            .reads(&["View", "LightBuffer", "SkyView", "Transmittance"])
            .writes(&["SkySH"]),
        SkyLut::Irradiance,
    );
    g.add(
        S::new("SkyPrefilter")
            .reads(&["SkyView"])
            .writes(&["SkyPrefilter"]),
        SkyLut::Prefilter,
    );
    g.add(
        S::new("GtaoSample")
            .reads(&["Visibility", "GBuffer"])
            .writes(&["RawAO"]),
        Gtao::Sample,
    );
    g.add(
        S::new("GtaoBilateral")
            .reads(&["RawAO", "Visibility", "GBuffer"])
            .writes(&["AO"]),
        Gtao::Bilateral,
    );
    g.add(
        S::new("LightGrid")
            .reads(&["LightBuffer", "View"])
            .writes(&["LightGrid"]),
        LightGrid,
    );
    g.add(
        S::new("WorldLightGrid")
            .reads(&["LightBuffer", "View"])
            .writes(&["WorldLampGrid"]),
        WorldLightGrid,
    );
    g.add(
        S::new("WorldOccluders")
            .reads(&["View", "WorldLampGrid", "Instances"])
            .writes(&["WorldLightGrid"]),
        WorldOccluders,
    );
}

/// Publish direct and environment lighting, then update visibility guides.
pub fn add_direct_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("MegaLightsGenerate")
            .reads(&[
                "View",
                "GBuffer",
                "Visibility",
                "MotionVectors",
                "Materials",
                "LightBuffer",
                "LightGrid",
                "WorldLightGrid",
            ])
            .writes(&["LightProposals"]),
        DirectLighting::Generate,
    );
    g.add(
        S::new("MegaLightsVisibility")
            .reads(&[
                "View",
                "Visibility",
                "LightProposals",
                "HiZ",
                "ShadingMask",
                "TLAS",
                "LightBuffer",
                "Materials",
            ])
            .writes(&["LocalLightSamples", "LightVisibilityVotes"]),
        DirectLighting::Visibility,
    );
    g.add(
        S::new("DirectLighting")
            .reads(&[
                "WorldLightGrid",
                "MotionVectors",
                "CloudDensity",
                "GBuffer",
                "Visibility",
                "ShadowMask",
                "FilteredShadow",
                "LocalLightSamples",
                "Materials",
                "LightBuffer",
                "LightGrid",
                "View",
                "AO",
                "SkyPrefilter",
                "SkySH",
                "TLAS",
            ])
            .writes(&[
                "Direct",
                "DiffuseExitance",
                "Indirect",
                "SkySpecular",
                "StochasticDirect",
            ]),
        DirectLighting::Shade,
    );
    g.add(
        S::new("FilterLightVisibility")
            .reads(&["View", "LightVisibilityVotes"])
            .writes(&["LightVisibility"]),
        FilterLightVisibility,
    );
    g.add(
        S::new("TemporalDirect")
            .reads(&[
                "StochasticDirect",
                "MotionVectors",
                "Visibility",
                "View",
                "GBuffer",
                "WorldLightGrid",
                "Materials",
            ])
            .writes(&["DirectHistory"]),
        DirectFilter::Temporal,
    );
    g.add(
        S::new("SpatialDirect")
            .reads(&[
                "DirectHistory",
                "StochasticDirect",
                "GBuffer",
                "Materials",
                "Visibility",
                "View",
            ])
            .writes(&["Direct", "DiffuseExitance"]),
        DirectFilter::Spatial,
    );
}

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
            .reads(&["View"])
            .writes(&["WorldAllocator"]),
        LightingCache::Prepare,
    );
    g.add(
        S::new("RetireWorldCache")
            .reads(&["View", "WorldAllocator", "WorldLightGrid"])
            .writes(&["WorldRetired", "WorldSums"]),
        LightingCache::Retire,
    );
    g.add(
        S::new("DefragWorldCache")
            .reads(&["WorldRetired"])
            .writes(&["WorldDirectory"]),
        LightingCache::Defrag,
    );
    g.add(
        S::new("TraceWorldCache")
            .reads(&[
                "View",
                "HiZ",
                "WorldDirectory",
                "SkyPrefilter",
                "WorldLightGrid",
                "TLAS",
                "Materials",
                "GBuffer",
                "DiffuseExitance",
                "Visibility",
                "MotionVectors",
            ])
            .writes(&["WorldPaths", "WorldReservations"]),
        LightingCache::Trace,
    );
    g.add(
        S::new("DirectWorldCache")
            .reads(&[
                "View",
                "WorldPaths",
                "WorldReservations",
                "WorldLightGrid",
                "LightBuffer",
                "Materials",
                "TLAS",
                "CloudDensity",
            ])
            .writes(&["LitWorldPaths"]),
        LightingCache::Direct,
    );
    g.add(
        S::new("PropagateWorldCache")
            .reads(&[
                "View",
                "LitWorldPaths",
                "WorldSums",
                "WorldLightGrid",
                "CloudDensity",
            ])
            .writes(&["WorldObservations"]),
        LightingCache::Propagate,
    );
    g.add(
        S::new("PublishWorldCache")
            .reads(&["View", "WorldObservations", "WorldReservations"])
            .writes(&["WorldCache"]),
        LightingCache::Publish,
    );
}

fn place_probes(g: &mut RenderSystemGraph) {
    g.add(
        S::new("GiPrepare")
            .reads(&["View", "TLAS", "LightBuffer", "WorldCache"])
            .writes(&["GiResources", "GiPrevious"]),
        Gi12::Prepare,
    );
    g.add(
        S::new("GiPlaceUniform")
            .reads(&["View", "GiResources", "GBuffer", "Materials", "Visibility"])
            .writes(&["UniformProbes"]),
        Gi12::Place,
    );
    g.add(
        S::new("GiMarkAdaptive")
            .reads(&[
                "View",
                "UniformProbes",
                "GBuffer",
                "Materials",
                "Visibility",
            ])
            .writes(&["UncoveredSurfaces"]),
        Gi12::Mark,
    );
    g.add(
        S::new("GiSpawnAdaptive")
            .reads(&["UniformProbes", "UncoveredSurfaces", "View"])
            .writes(&["GiPlacement"]),
        Gi12::Spawn,
    );
    g.add(
        S::new("GiProjectBrdf")
            .reads(&[
                "GiPlacement",
                "View",
                "GBuffer",
                "Visibility",
                "Materials",
                "MotionVectors",
                "GiPrevious",
                "WorldLightGrid",
            ])
            .writes(&["GiSeeds"]),
        Gi12::ProjectBrdf,
    );
}

const fn pick<const IRRADIANCE: bool>(r: &'static str, i: &'static str) -> &'static str {
    if IRRADIANCE { i } else { r }
}

fn add_probe_volume<const IRRADIANCE: bool>(g: &mut RenderSystemGraph) {
    struct Specs<const IRRADIANCE: bool>;
    impl<const IRRADIANCE: bool> Specs<IRRADIANCE> {
        const VOLUME: &str = pick::<IRRADIANCE>("RadianceVolume", "IrradianceVolume");
        const DEMAND: &str = pick::<IRRADIANCE>("RadianceDemand", "IrradianceDemand");
        const PRIORITIES: &str = pick::<IRRADIANCE>("RadiancePriorities", "IrradiancePriorities");
        const CUTOFF: &str = pick::<IRRADIANCE>("RadianceCutoff", "IrradianceCutoff");
        const QUEUE: &str = pick::<IRRADIANCE>("RadianceQueue", "IrradianceQueue");
        const GUIDE_OUT: &str = pick::<IRRADIANCE>("RadianceBrdf", "FieldOffsets");
        const TILES: &str = pick::<IRRADIANCE>("RadianceTiles", "IrradianceTiles");
        const RAW: &str = pick::<IRRADIANCE>("RadianceRaw", "IrradianceRaw");
        const FILTERED: &str = pick::<IRRADIANCE>("RadianceFiltered", "IrradianceFiltered");
        const PUBLISHED: &str = pick::<IRRADIANCE>("DirectionalCache", "FieldRays");

        const ALL: [(S, ProbeUpdate<IRRADIANCE>); 10] = [
            (
                S::new(pick::<IRRADIANCE>("RadianceBegin", "IrradianceBegin"))
                    .reads(&["View"])
                    .writes(&[Self::VOLUME]),
                ProbeUpdate::Begin,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceMark", "IrradianceMark"))
                    .reads(if IRRADIANCE {
                        &["View", Self::VOLUME, "Visibility", "GBuffer"]
                    } else {
                        &["View", Self::VOLUME, "GiSeeds", "Visibility", "GBuffer"]
                    })
                    .writes(&[Self::DEMAND]),
                ProbeUpdate::Mark,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceRank", "IrradianceRank"))
                    .reads(&["View", Self::DEMAND, "WorldLightGrid"])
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
                    &["View", Self::QUEUE, "Visibility", "GBuffer"]
                } else {
                    &["View", Self::QUEUE, "GiSeeds", "Visibility", "GBuffer"]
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
                        "View",
                        "WorldCache",
                        Self::QUEUE,
                        Self::TILES,
                        "Materials",
                        "LightBuffer",
                        "WorldLightGrid",
                        "TLAS",
                        "GBuffer",
                        "Visibility",
                        "MotionVectors",
                        "DiffuseExitance",
                        "CloudDensity",
                        "SkySH",
                    ])
                    .writes(&[Self::RAW]),
                ProbeUpdate::Trace,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadianceFilter", "IrradianceFilter"))
                    .reads(&[Self::RAW, Self::QUEUE, "View", "WorldLightGrid"])
                    .writes(&[Self::FILTERED]),
                ProbeUpdate::Filter,
            ),
            (
                S::new(pick::<IRRADIANCE>("RadiancePublish", "IrradiancePublish"))
                    .reads(&[Self::FILTERED, Self::QUEUE, "View"])
                    .writes(&[Self::PUBLISHED]),
                ProbeUpdate::Publish,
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
                "GiSeeds",
                "DirectionalCache",
                "WorldLightGrid",
                "View",
                "MotionVectors",
                "GiPrevious",
            ])
            .writes(&["GiRayQueue"]),
        Gi12::Schedule,
    );
    g.add(
        S::new("GiTrace")
            .reads(&[
                "View",
                "HiZ",
                "CloudDensity",
                "GiSeeds",
                "GiRayQueue",
                "WorldCache",
                "DirectionalCache",
                "WorldLightGrid",
                "Materials",
                "TLAS",
                "LightBuffer",
                "GBuffer",
                "MotionVectors",
                "DiffuseExitance",
                "Visibility",
            ])
            .writes(&["GiFirstHit", "GiBounceQueue"]),
        Gi12::Trace,
    );
    g.add(
        S::new("GiBounce")
            .reads(&[
                "View",
                "CloudDensity",
                "GiFirstHit",
                "GiRayQueue",
                "GiBounceQueue",
                "WorldCache",
                "WorldLightGrid",
                "Materials",
                "TLAS",
                "LightBuffer",
                "GBuffer",
                "MotionVectors",
                "DiffuseExitance",
                "Visibility",
            ])
            .writes(&["GiRayLights"]),
        Gi12::Bounce,
    );
    g.add(
        S::new("GiScatter")
            .reads(&["View", "GiSeeds", "GiRayLights", "GiRayQueue"])
            .writes(&["GiDirections"]),
        Gi12::Scatter,
    );
    g.add(
        S::new("GiFilter1")
            .reads(&["View", "GiSeeds", "GiDirections"])
            .writes(&["GiDenoised1"]),
        Gi12::Filter1,
    );
    g.add(
        S::new("GiFilter2")
            .reads(&["View", "GiSeeds", "GiDenoised1"])
            .writes(&["GiDenoised2"]),
        Gi12::Filter2,
    );
    g.add(
        S::new("GiFilter3")
            .reads(&["View", "GiSeeds", "GiDenoised2"])
            .writes(&["GiFiltered"]),
        Gi12::Filter3,
    );
    g.add(
        S::new("GiIntegrate")
            .reads(&["View", "GiSeeds", "GiFiltered"])
            .writes(&["GiProbes"]),
        Gi12::Integrate,
    );
    g.add(
        S::new("GiResolve")
            .reads(&[
                "WorldCache",
                "WorldLightGrid",
                "GiResources",
                "GiPrevious",
                "GiProbes",
                "MotionVectors",
                "GBuffer",
                "Visibility",
                "Indirect",
            ])
            .writes(&["Indirect", "GiPixels", "DiffuseSignal"]),
        Gi12::Resolve,
    );
}

fn irradiance_field(g: &mut RenderSystemGraph) {
    add_probe_volume::<true>(g);
    g.add(
        S::new("IrradianceIntegrate")
            .reads(&["FieldRays", "IrradianceQueue"])
            .writes(&["FieldIrradiance"]),
        IrradianceField::Integrate,
    );
    g.add(
        S::new("IrradianceOcclusion")
            .reads(&["FieldRays", "IrradianceQueue"])
            .writes(&["FieldMoments"]),
        IrradianceField::Occlusion,
    );
    g.add(
        S::new("IrradianceInterpolate")
            .reads(&[
                "View",
                "FieldIrradiance",
                "FieldMoments",
                "Visibility",
                "Materials",
                "GBuffer",
                "MotionVectors",
            ])
            .writes(&["FieldSamples"]),
        IrradianceField::Interpolate,
    );
    g.add(
        S::new("IrradianceResolve")
            .reads(&[
                "View",
                "FieldSamples",
                "FieldIrradiance",
                "FieldMoments",
                "WorldCache",
                "WorldLightGrid",
                "GBuffer",
                "Visibility",
                "Materials",
                "MotionVectors",
                "Indirect",
            ])
            .writes(&["Indirect", "FieldPixels", "DiffuseSignal"]),
        IrradianceField::Resolve,
    );
}
