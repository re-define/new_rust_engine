//! Logical products and replacement slots. Concrete GPU accesses live with each kernel.
use crate::{
    DirectLighting, FilterLightVisibility, Gi12, Gtao, IrradianceCache, IrradianceField, LightGrid,
    LightGuide, LightingCache, RadianceCache, ResampleLocalLights, ResampleProbeRays, SkyLut,
    WorldLightGrid, WorldOccluders,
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
        S::new("PrepareLightGuide")
            .reads(&["View"])
            .writes(&["WorldVisibility"]),
        LightGuide::Prepare,
    );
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
                "WorldVisibility",
                "WorldLightGrid",
            ])
            .writes(&["LightProposals"]),
        DirectLighting::Generate,
    );
    g.add(
        S::new("ResampleLocalLights")
            .reads(&[
                "View",
                "Visibility",
                "GBuffer",
                "Materials",
                "LightBuffer",
                "MotionVectors",
                "LightProposals",
            ])
            .writes(&["ResampledLights"]),
        ResampleLocalLights,
    );
    g.add(
        S::new("MegaLightsVisibility")
            .reads(&[
                "View",
                "Visibility",
                "LightProposals",
                "ResampledLights",
                "TLAS",
                "LightBuffer",
                "Materials",
                "WorldVisibility",
            ])
            .writes(&[
                "LocalLightSamples",
                "LightVisibilityVotes",
                "WorldVisibilityVotes",
            ]),
        DirectLighting::Visibility,
    );
    g.add(
        S::new("DirectLighting")
            .reads(&[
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
        S::new("CommitLightGuide")
            .reads(&["View", "WorldVisibilityVotes"])
            .writes(&["WorldVisibilityHistory"]),
        LightGuide::Commit,
    );
}

/// Only traces consume direct lighting. Allocation and placement can start earlier.
pub fn add_indirect_systems(g: &mut RenderSystemGraph) {
    world_cache(g);
    place_probes(g);
    radiance_cache(g);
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
            .reads(&[
                "View",
                "GiResources",
                "GBuffer",
                "Materials",
                "MotionVectors",
                "Visibility",
            ])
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
                "MotionVectors",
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
            .reads(&["GiPlacement", "View", "GBuffer", "Visibility", "Materials"])
            .writes(&["GiSeeds"]),
        Gi12::ProjectBrdf,
    );
}

fn radiance_cache(g: &mut RenderSystemGraph) {
    g.add(
        S::new("RadianceBegin")
            .reads(&["View"])
            .writes(&["RadianceVolume"]),
        RadianceCache::Begin,
    );
    g.add(
        S::new("RadianceMark")
            .reads(&["View", "RadianceVolume", "GiSeeds", "Visibility", "GBuffer"])
            .writes(&["RadianceDemand"]),
        RadianceCache::Mark,
    );
    g.add(
        S::new("RadianceRank")
            .reads(&["View", "RadianceDemand", "WorldLightGrid"])
            .writes(&["RadiancePriorities"]),
        RadianceCache::Rank,
    );
    g.add(
        S::new("RadianceBudget")
            .reads(&["RadiancePriorities"])
            .writes(&["RadianceCutoff"]),
        RadianceCache::Budget,
    );
    g.add(
        S::new("RadianceCompact")
            .reads(&["RadianceCutoff", "RadiancePriorities"])
            .writes(&["RadianceQueue"]),
        RadianceCache::Compact,
    );
    g.add(
        S::new("RadianceScatterBrdf")
            .reads(&["View", "RadianceQueue", "GiSeeds", "Visibility", "GBuffer"])
            .writes(&["RadianceBrdf"]),
        RadianceCache::Guide,
    );
    g.add(
        S::new("RadianceBuildTiles")
            .reads(&["RadianceQueue", "RadianceBrdf"])
            .writes(&["RadianceTiles"]),
        RadianceCache::Tiles,
    );
    g.add(
        S::new("RadianceTrace")
            .reads(&[
                "View",
                "WorldCache",
                "RadianceQueue",
                "RadianceTiles",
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
            .writes(&["RadianceRaw"]),
        RadianceCache::Trace,
    );
    g.add(
        S::new("RadianceFilter")
            .reads(&["RadianceRaw", "RadianceQueue", "View", "WorldLightGrid"])
            .writes(&["RadianceFiltered"]),
        RadianceCache::Filter,
    );
    g.add(
        S::new("RadiancePublish")
            .reads(&["RadianceFiltered", "RadianceQueue", "View"])
            .writes(&["DirectionalCache"]),
        RadianceCache::Publish,
    );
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
            .writes(&["GiRayQueue", "GiReprojection"]),
        Gi12::Schedule,
    );
    g.add(
        S::new("GiResample")
            .reads(&[
                "View",
                "GiSeeds",
                "GiRayQueue",
                "GiReprojection",
                "GiPrevious",
            ])
            .writes(&["GiProposals"]),
        ResampleProbeRays,
    );
    g.add(
        S::new("GiTrace")
            .reads(&[
                "View",
                "CloudDensity",
                "GiSeeds",
                "GiRayQueue",
                "GiProposals",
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
            .reads(&[
                "View",
                "GiSeeds",
                "GiRayLights",
                "GiRayQueue",
                "GiReprojection",
                "GiPrevious",
                "WorldLightGrid",
            ])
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
            .reads(&["View", "GiSeeds", "GiDirections", "GiFiltered"])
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
    g.add(
        S::new("IrradianceBegin")
            .reads(&["View"])
            .writes(&["IrradianceVolume"]),
        IrradianceCache::Begin,
    );
    g.add(
        S::new("IrradianceMark")
            .reads(&["View", "IrradianceVolume", "Visibility", "GBuffer"])
            .writes(&["IrradianceDemand"]),
        IrradianceCache::Mark,
    );
    g.add(
        S::new("IrradianceRank")
            .reads(&["View", "IrradianceDemand", "WorldLightGrid"])
            .writes(&["IrradiancePriorities"]),
        IrradianceCache::Rank,
    );
    g.add(
        S::new("IrradianceBudget")
            .reads(&["IrradiancePriorities"])
            .writes(&["IrradianceCutoff"]),
        IrradianceCache::Budget,
    );
    g.add(
        S::new("IrradianceCompact")
            .reads(&["IrradianceCutoff", "IrradiancePriorities"])
            .writes(&["IrradianceQueue"]),
        IrradianceCache::Compact,
    );
    g.add(
        S::new("IrradianceRelocate")
            .reads(&["View", "IrradianceQueue", "Visibility", "GBuffer"])
            .writes(&["FieldOffsets"]),
        IrradianceCache::Guide,
    );
    g.add(
        S::new("IrradianceBuildTiles")
            .reads(&["IrradianceQueue", "FieldOffsets"])
            .writes(&["IrradianceTiles"]),
        IrradianceCache::Tiles,
    );
    g.add(
        S::new("IrradianceTrace")
            .reads(&[
                "View",
                "WorldCache",
                "IrradianceQueue",
                "IrradianceTiles",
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
            .writes(&["IrradianceRaw"]),
        IrradianceCache::Trace,
    );
    g.add(
        S::new("IrradianceFilter")
            .reads(&["IrradianceRaw", "IrradianceQueue", "View", "WorldLightGrid"])
            .writes(&["IrradianceFiltered"]),
        IrradianceCache::Filter,
    );
    g.add(
        S::new("IrradiancePublish")
            .reads(&["IrradianceFiltered", "IrradianceQueue", "View"])
            .writes(&["FieldRays"]),
        IrradianceCache::Publish,
    );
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
