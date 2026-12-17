use super::default_render_systems;
use engine_render_core::SystemSpec as S;
use render_lighting::{DirectLighting, LightGrid};

#[test]
fn default_systems_are_replaceable_with_fixed_frame_boundaries() -> anyhow::Result<()> {
    let mut g = default_render_systems();
    g.validate()?;
    g.replace("DirectLighting", DirectLighting::Shade)?;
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
        [
            "MaterialScatter",
            "MaterialShadeBin_PbrExtended",
            "RayShadow",
            "DirectLighting",
        ],
        ["GtaoSample", "GtaoBilateral", "DirectLighting", "GiTrace"],
        [
            "MegaLightsGenerate",
            "MegaLightsVisibility",
            "DirectLighting",
            "TemporalDirect",
        ],
        [
            "MegaLightsVisibility",
            "DirectLighting",
            "TemporalDirect",
            "SpatialDirect",
        ],
        ["TemporalDirect", "SpatialDirect", "GiTrace", "GiResolve"],
        [
            "WorldLightGrid",
            "WorldOccluders",
            "MegaLightsVisibility",
            "FilterLightVisibility",
        ],
        [
            "MegaLightsGenerate",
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
            "DefragWorldCache",
            "TraceWorldCache",
        ],
        [
            "RetireWorldCache",
            "DefragWorldCache",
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
            "GiProjectBrdf",
        ],
        [
            "GiProjectBrdf",
            "RadianceMark",
            "RadianceRank",
            "RadianceBudget",
        ],
        [
            "RadianceBudget",
            "RadianceCompact",
            "RadianceScatterBrdf",
            "RadianceBuildTiles",
        ],
        [
            "RadianceBuildTiles",
            "RadianceTrace",
            "RadianceFilter",
            "RadiancePublish",
        ],
        [
            "RadianceFilter",
            "RadiancePublish",
            "GiScheduleRays",
            "GiTrace",
        ],
        [
            "IrradianceMark",
            "IrradianceRank",
            "IrradianceBudget",
            "IrradianceCompact",
        ],
        [
            "IrradianceCompact",
            "IrradianceRelocate",
            "IrradianceBuildTiles",
            "IrradianceTrace",
        ],
        [
            "IrradianceTrace",
            "IrradianceFilter",
            "IrradiancePublish",
            "IrradianceIntegrate",
        ],
        [
            "IrradiancePublish",
            "IrradianceOcclusion",
            "IrradianceInterpolate",
            "IrradianceResolve",
        ],
        [
            "IrradianceIntegrate",
            "IrradianceInterpolate",
            "IrradianceResolve",
            "ImageReconstruction",
        ],
        ["GiScheduleRays", "GiTrace", "GiBounce", "GiScatter"],
        ["GiTrace", "GiBounce", "GiScatter", "GiIntegrate"],
        ["GiScatter", "GiFilter1", "GiFilter2", "GiFilter3"],
        ["GiFilter2", "GiFilter3", "GiIntegrate", "GiResolve"],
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

#[test]
fn extensions_keep_the_original_producers() -> anyhow::Result<()> {
    for (after, before, consumer) in [
        (
            &["MegaLightsGenerate"],
            &["MegaLightsVisibility"],
            "DirectLighting",
        ),
        (
            &["MegaLightsVisibility"],
            &["DirectLighting"],
            "TemporalDirect",
        ),
        (&["DirectWorldCache"], &["PublishWorldCache"], "GiPrepare"),
        (&["GiTrace"], &["GiResolve"], "RelaxAtrous"),
        (&["GiResolve"], &["ReconstructionGuides"], "Atmosphere"),
        (&["FogInject"], &["FogIntegrate"], "ReflectionComposite"),
    ] {
        let mut g = default_render_systems();
        g.add(S::new("Inspect").after(after).before(before), LightGrid);
        let view = g.describe()?;
        let level = |name: &str| view.nodes.iter().find(|n| n.name == name).unwrap().level;
        assert!(level(after[0]) < level("Inspect"));
        assert!(level("Inspect") < level(before[0]));
        assert!(
            level(before[0]) < level(consumer),
            "{consumer} raced {before:?}"
        );
    }
    Ok(())
}

#[test]
fn extensions_cannot_outlive_aliased_targets() -> anyhow::Result<()> {
    for (products, writer) in [
        (&["GBuffer"], "Atmosphere"),
        (&["Direct"], "FogInject"),
        (&["FogScattering"], "ReflectionComposite"),
        (&["AO"], "RelaxAtrous"),
        (&["Indirect"], "FogIntegrate"),
        (&["Hdr"], "Tonemap"),
    ] {
        let mut g = default_render_systems();
        g.add(S::new("Inspect").reads(products), LightGrid);
        let view = g.describe()?;
        let level = |name: &str| view.nodes.iter().find(|n| n.name == name).unwrap().level;
        assert!(
            level("Inspect") < level(writer),
            "{writer} overwrote {products:?}"
        );
    }
    let mut g = default_render_systems();
    g.add(
        S::new("TooLate").reads(&["GBuffer"]).after(&["Atmosphere"]),
        LightGrid,
    );
    assert!(g.validate().unwrap_err().to_string().contains("TooLate"));
    Ok(())
}

#[test]
fn every_builtin_read_has_a_producer_or_an_external_input() -> anyhow::Result<()> {
    let mut view = default_render_systems().describe()?;
    let mut inputs = std::collections::HashSet::from([
        "RetiredSlot",
        "Assets",
        "Camera",
        "Geometry",
        "Transforms",
        "Surfaces",
        "Motion",
        "Lights",
        "SkinPalette",
        // Culling starts with last frame's pyramid, rebuilt by HiZMid and HiZFinal.
        "HiZ",
        "PreviousResolvedHdr",
    ]);
    view.nodes.sort_by_key(|node| node.level);
    for batch in view.nodes.chunk_by(|a, b| a.level == b.level) {
        for node in batch {
            for key in &node.reads {
                assert!(
                    inputs.contains(key.as_str()),
                    "{} has no producer for {key}",
                    node.name
                );
            }
        }
        for node in batch {
            inputs.extend(node.writes.iter().map(String::as_str));
        }
    }
    Ok(())
}
