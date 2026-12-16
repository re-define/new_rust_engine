//! Default render ECS composition. Applications may replace any feature by name.
use engine_render_core::{RenderSystemGraph, SystemSpec as S};
use render_denoise::{RelaxAtrousDenoiser, Temporal};
use render_effects::Atmosphere;
use render_lighting::{DirectLighting, Gtao, LightGrid, SkyLut};
use render_shadow::{RayShadows, Vsm};
pub fn default_render_systems() -> RenderSystemGraph {
    let mut graph = RenderSystemGraph::default();
    render_geometry::add_visibility_systems(&mut graph);
    render_material::add_material_systems(&mut graph);
    shadows(&mut graph);
    lighting(&mut graph);
    indirect(&mut graph);
    graph.add(
        S::new("RelaxAtrous")
            .after(&["GiResolve"])
            .reads(&["Direct", "Indirect", "GBuffer", "Visibility", "SkySpecular"])
            .writes(&["ResolvedLighting"]),
        RelaxAtrousDenoiser,
    );
    graph.add(
        S::new("FogInject")
            .after(&["LightGrid", "VsmMerge", "SkyIrradiance"])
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
    graph.add(
        S::new("FogIntegrate")
            .after(&["FogInject"])
            .reads(&["FogScattering"])
            .writes(&["VolumetricFog"]),
        Atmosphere::FogIntegrate,
    );
    graph.add(
        S::new("ReflectionTrace")
            .after(&["RelaxAtrous", "FogIntegrate"])
            .reads(&[
                "CloudDensity",
                "View",
                "ResolvedLighting",
                "GBuffer",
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
        render_effects::Reflections::Trace,
    );
    graph.add(
        S::new("TemporalReflections")
            .after(&["ReflectionTrace"])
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
    graph.add(
        S::new("ReflectionComposite")
            .after(&["TemporalReflections"])
            .reads(&[
                "ResolvedLighting",
                "SkySpecular",
                "SpecularSignal",
                "FilteredSpecular",
            ])
            .writes(&["ReflectedLighting"]),
        render_effects::Reflections::Composite,
    );
    graph.add(
        S::new("Transmission")
            .after(&["ReflectionComposite"])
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
        render_effects::Transmission,
    );
    graph.add(
        S::new("ReconstructionGuides")
            .reads(&[
                "View",
                "Visibility",
                "GBuffer",
                "MotionVectors",
                "Materials",
                "SpecularSignal",
                "DiffuseSignal",
            ])
            .writes(&["ReconstructionInputs"]),
        render_post::ReconstructionGuides,
    );
    graph.add(
        S::new("Atmosphere")
            .after(&["Transmission", "ReconstructionGuides"])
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
    graph.add(
        S::new("WorldScatter")
            .reads(&["View"])
            .writes(&["PcgPoints"]),
        render_effects::WorldScatter,
    );
    use render_effects::ParticleStage;
    graph.add(
        S::new("ParticleClear")
            .reads(&["PcgPoints"])
            .writes(&["ParticleEnergy"]),
        ParticleStage::Clear,
    );
    graph.add(
        S::new("ParticleSplat")
            .reads(&["View", "PcgPoints", "Visibility"])
            .writes(&["ParticleEnergy"]),
        ParticleStage::Splat,
    );
    graph.add(
        S::new("ParticleComposite")
            .reads(&["ParticleEnergy"])
            .writes(&["Hdr"]),
        ParticleStage::Composite,
    );
    render_post::add_post_systems(&mut graph);
    graph
}

fn radiance_cache(g: &mut RenderSystemGraph) {
    use render_lighting::RadianceCache;
    g.add(
        S::new("RadianceBegin")
            .after(&["GiSpawnAdaptive"])
            .reads(&["View"])
            .writes(&["RadianceVolume"]),
        RadianceCache::Begin,
    );
    g.add(
        S::new("RadianceMark")
            .reads(&["View", "RadianceVolume", "GiSeeds"])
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
        S::new("RadianceTrace")
            .reads(&[
                "View",
                "WorldCache",
                "RadianceQueue",
                "Materials",
                "LightBuffer",
                "WorldLightGrid",
                "TLAS",
                "GBuffer",
                "Visibility",
                "MotionVectors",
                "Direct",
                "CloudDensity",
                "SkySH",
            ])
            .writes(&["DirectionalCache"]),
        RadianceCache::Trace,
    );
}

fn indirect(g: &mut RenderSystemGraph) {
    use render_lighting::{Gi12, LightingCache};
    g.add(
        S::new("PrepareWorldCache")
            .after(&["TemporalDirect"])
            .reads(&["View"])
            .writes(&["WorldAllocator"]),
        LightingCache::Prepare,
    );
    g.add(
        S::new("RetireWorldCache")
            .reads(&["View", "WorldAllocator", "WorldLightGrid"])
            .writes(&["WorldDirectory", "WorldSums"]),
        LightingCache::Retire,
    );
    g.add(
        S::new("TraceWorldCache")
            .reads(&[
                "View",
                "WorldDirectory",
                "WorldLightGrid",
                "TLAS",
                "Materials",
                "GBuffer",
                "Direct",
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
    g.add(
        S::new("GiPrepare")
            .after(&["PublishWorldCache"])
            .reads(&["View", "TLAS", "LightBuffer", "WorldCache"])
            .writes(&["GiResources", "GiPrevious"]),
        Gi12::Prepare,
    );
    g.add(
        S::new("GiPlaceUniform")
            .after(&["GiPrepare"])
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
            .writes(&["GiSeeds"]),
        Gi12::Spawn,
    );
    radiance_cache(g);
    g.add(
        S::new("GiScheduleRays")
            .reads(&[
                "GiSeeds",
                "GBuffer",
                "Visibility",
                "Materials",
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
        S::new("GiTrace")
            .reads(&[
                "View",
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
                "Direct",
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
                "GiBounceQueue",
                "WorldCache",
                "WorldLightGrid",
                "Materials",
                "TLAS",
                "LightBuffer",
                "GBuffer",
                "MotionVectors",
                "Direct",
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
            .writes(&["GiScratch"]),
        Gi12::Filter1,
    );
    g.add(
        S::new("GiFilter2")
            .reads(&["View", "GiSeeds", "GiScratch"])
            .writes(&["GiFiltered"]),
        Gi12::Filter2,
    );
    g.add(
        S::new("GiIntegrate")
            .reads(&["View", "GiSeeds", "GiDirections", "GiFiltered"])
            .writes(&["GiProbes"]),
        Gi12::Integrate,
    );
    g.add(
        S::new("GiResolve")
            .after(&["GiIntegrate"])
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

fn shadows(g: &mut RenderSystemGraph) {
    g.add(
        S::new("RayShadow")
            .reads(&["GBuffer", "Visibility", "TLAS", "View", "Materials"])
            .writes(&["ShadowMask"]),
        RayShadows,
    );
    g.add(
        S::new("VsmClearMask").writes(&["DynamicMask"]),
        Vsm::ClearMask,
    );
    g.add(
        S::new("VsmInvalidate")
            .after(&["VsmClearMask"])
            .reads(&[
                "Instances",
                "ShadowView",
                "SkinBuffer",
                "Materials",
                "GeometryPages",
            ])
            .writes(&["DynamicMask"]),
        Vsm::Invalidate,
    );
    g.add(
        S::new("VsmMark")
            .after(&["HiZFinal"])
            .reads(&["Visibility", "ShadowView"])
            .writes(&["WantedPages"]),
        Vsm::Mark,
    );
    g.add(
        S::new("VsmAllocate")
            .after(&["VsmMark", "VsmInvalidate"])
            .reads(&["WantedPages", "DynamicMask"])
            .writes(&["VsmMapping", "DirtyPages"]),
        Vsm::Allocate,
    );
    g.add(
        S::new("ShadowTraversal")
            .after(&["VsmAllocate"])
            .reads(&[
                "GeometryPages",
                "VsmMapping",
                "WantedPages",
                "Instances",
                "Materials",
                "SkinBuffer",
            ])
            .writes(&["NodeQueue", "Candidates", "ClusterArgs"]),
        Vsm::Traverse,
    );
    g.add(
        S::new("ShadowCull")
            .after(&["ShadowTraversal"])
            .reads(&[
                "GeometryPages",
                "VsmMapping",
                "Candidates",
                "Instances",
                "Materials",
                "SkinBuffer",
            ])
            .writes(&["NodeQueue", "ShadowJobs", "ClusterArgs", "GeometryFeedback"]),
        Vsm::Cull,
    );
    g.add(
        S::new("ShadowCheck").after(&["ShadowCull"]).writes(&[
            "ShadowJobs",
            "VsmMapping",
            "ClusterArgs",
        ]),
        Vsm::Check,
    );
    g.add(
        S::new("ShadowRetry")
            .after(&["ShadowCheck"])
            .reads(&[
                "GeometryPages",
                "VsmMapping",
                "WantedPages",
                "Instances",
                "Materials",
                "SkinBuffer",
            ])
            .writes(&["NodeQueue", "ShadowJobs", "ClusterArgs", "GeometryFeedback"]),
        Vsm::Retry,
    );
    g.add(
        S::new("ShadowCheckRetry").after(&["ShadowRetry"]).writes(&[
            "ShadowJobs",
            "VsmMapping",
            "ClusterArgs",
        ]),
        Vsm::CheckRetry,
    );
    g.add(
        S::new("IndexedShadowCull")
            .after(&["VsmAllocate", "ShadowCheckRetry"])
            .reads(&["Instances", "VsmMapping", "WantedPages", "DrawBatches"])
            .writes(&["IndexedShadowLists"]),
        Vsm::Indexed,
    );
    g.add(
        S::new("VsmClearTiles")
            .after(&["VsmAllocate"])
            .reads(&["DirtyPages"])
            .writes(&["VsmDepth"]),
        Vsm::ClearTiles,
    );
    g.add(
        S::new("VsmRasterNear")
            .after(&["VsmClearTiles", "ShadowCheckRetry", "IndexedShadowCull"])
            .reads(&[
                "VsmMapping",
                "NodeQueue",
                "ShadowJobs",
                "IndexedShadowLists",
                "SkinBuffer",
            ])
            .writes(&["VsmDepth"]),
        Vsm::RasterNear,
    );
    g.add(
        S::new("VsmRasterFar")
            .after(&["ShadowCheckRetry", "IndexedShadowCull"])
            .reads(&[
                "NodeQueue",
                "ShadowJobs",
                "IndexedShadowLists",
                "SkinBuffer",
            ])
            .writes(&["FarDepth"]),
        Vsm::RasterFar,
    );
    g.add(
        S::new("VsmMerge")
            .after(&["VsmRasterNear"])
            .reads(&["VsmDepth", "DirtyPages"])
            .writes(&["VsmPool"]),
        Vsm::Merge,
    );
    g.add(
        S::new("VsmResolve")
            .after(&["VsmMerge", "VsmRasterFar"])
            .reads(&["FarDepth", "VsmPool", "GBuffer", "Visibility", "VsmMapping"])
            .writes(&["ShadowMask"]),
        Vsm::Resolve,
    );
}

fn lighting(g: &mut RenderSystemGraph) {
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
            .after(&["SkyTransmittance"])
            .reads(&["Transmittance"])
            .writes(&["MultiScatter"]),
        SkyLut::MultiScatter,
    );
    g.add(
        S::new("SkyView")
            .after(&["SkyMultiScatter"])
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
            .after(&["SkyMultiScatter"])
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
            .after(&["SkyView"])
            .reads(&["View", "LightBuffer", "SkyView", "Transmittance"])
            .writes(&["SkySH"]),
        SkyLut::Irradiance,
    );
    g.add(
        S::new("SkyPrefilter")
            .after(&["SkyView"])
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
            .after(&["GtaoSample"])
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
        render_lighting::WorldLightGrid,
    );
    g.add(
        S::new("WorldOccluders")
            .reads(&["View", "WorldLampGrid", "Instances"])
            .writes(&["WorldLightGrid"]),
        render_lighting::WorldOccluders,
    );
    g.add(
        S::new("TemporalShadow")
            .after(&["RayShadow", "VsmResolve"])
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
    g.add(
        S::new("PrepareLightGuide")
            .reads(&["View"])
            .writes(&["WorldVisibility"]),
        render_lighting::LightGuide::Prepare,
    );
    g.add(
        S::new("DirectLighting")
            .after(&[
                "TemporalShadow",
                "RayShadow",
                "VsmResolve",
                "SkyIrradiance",
                "SkyPrefilter",
                "GtaoBilateral",
                "LightGrid",
            ])
            .reads(&[
                "CloudDensity",
                "GBuffer",
                "Visibility",
                "ShadowMask",
                "FilteredShadow",
                "WorldVisibility",
                "WorldLightGrid",
                "MotionVectors",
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
                "Indirect",
                "SkySpecular",
                "StochasticDirect",
                "LightVisibility",
                "WorldVisibilityVotes",
            ]),
        DirectLighting,
    );
    g.add(
        S::new("CommitLightGuide")
            .reads(&["View", "WorldVisibilityVotes"])
            .writes(&["WorldVisibilityHistory"]),
        render_lighting::LightGuide::Commit,
    );
    g.add(
        S::new("TemporalDirect")
            .after(&["DirectLighting"])
            .reads(&[
                "StochasticDirect",
                "LightVisibility",
                "MotionVectors",
                "Visibility",
                "View",
                "GBuffer",
                "WorldLightGrid",
            ])
            .writes(&["Direct"]),
        Temporal::Direct,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_systems_are_replaceable_with_fixed_frame_boundaries() -> anyhow::Result<()> {
        let mut g = default_render_systems();
        g.validate()?;
        g.replace("DirectLighting", DirectLighting)?;
        assert!(g.replace("BindTargets", LightGrid).is_err());
        assert!(g.replace("Unknown", LightGrid).is_err());
        let view = g.describe()?;
        let level = |name: &str| view.nodes.iter().find(|n| n.name == name).unwrap().level;
        for chain in [
            [
                "BindTargets",
                "MaterialShadeBin_Terrain",
                "RayShadow",
                "DirectLighting",
            ],
            [
                "VsmAllocate",
                "ShadowCheckRetry",
                "VsmResolve",
                "DirectLighting",
            ],
            [
                "ClusterSeed",
                "ClusterTraversal",
                "ClusterOcclusion",
                "HardwareRaster",
            ],
            ["SoftBricks", "HiZMid", "ClusterRecovery", "ClusterRetest"],
            [
                "ClusterRetest",
                "RecoverySoftBricks",
                "HiZFinal",
                "MaterialCount",
            ],
            [
                "MaterialCount",
                "MaterialReserve",
                "MaterialScatter",
                "MaterialShadeBin_Pbr",
            ],
            [
                "MaterialScatter",
                "MaterialShadeBin_Foliage",
                "GtaoSample",
                "DirectLighting",
            ],
            ["GtaoSample", "GtaoBilateral", "DirectLighting", "GiTrace"],
            [
                "WorldLightGrid",
                "WorldOccluders",
                "DirectLighting",
                "CommitLightGuide",
            ],
            [
                "PrepareLightGuide",
                "DirectLighting",
                "TemporalDirect",
                "GiTrace",
            ],
            [
                "DirectLighting",
                "Atmosphere",
                "ImageReconstruction",
                "FrameOutput",
            ],
            [
                "ReflectionComposite",
                "Transmission",
                "Atmosphere",
                "ParticleComposite",
            ],
            [
                "PrepareWorldCache",
                "RetireWorldCache",
                "TraceWorldCache",
                "DirectWorldCache",
            ],
            [
                "DirectWorldCache",
                "PropagateWorldCache",
                "PublishWorldCache",
                "GiPrepare",
            ],
            [
                "GiPlaceUniform",
                "GiMarkAdaptive",
                "GiSpawnAdaptive",
                "GiScheduleRays",
            ],
            [
                "GiSpawnAdaptive",
                "RadianceMark",
                "RadianceRank",
                "RadianceBudget",
            ],
            [
                "RadianceBudget",
                "RadianceCompact",
                "RadianceTrace",
                "GiScheduleRays",
            ],
            ["GiScheduleRays", "GiTrace", "GiBounce", "GiScatter"],
            ["GiFilter1", "GiFilter2", "GiIntegrate", "GiResolve"],
            [
                "WorldScatter",
                "ParticleSplat",
                "ParticleComposite",
                "ImageReconstruction",
            ],
            [
                "FogInject",
                "FogIntegrate",
                "Atmosphere",
                "ImageReconstruction",
            ],
            ["CloudField", "SkyView", "SkyIrradiance", "DirectLighting"],
            [
                "ImageReconstruction",
                "ExposureHistogram",
                "ExposureAdapt",
                "Tonemap",
            ],
            ["BloomDownMip1", "BloomDownMip5", "BloomUpMip0", "Tonemap"],
        ] {
            for pair in chain.windows(2) {
                assert!(level(pair[0]) < level(pair[1]));
            }
        }
        g.add(S::new("Invalid").after(&["FrameOutput"]), LightGrid);
        assert!(g.validate().is_err());
        Ok(())
    }
}
