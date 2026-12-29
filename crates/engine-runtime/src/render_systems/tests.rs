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
        ["VsmClearMask", "VsmMark", "VsmAllocate", "ShadowTraversal"],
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
        [
            "RvtBake",
            "SoftTriangles",
            "HiZMid",
            "RecoverySoftTriangles",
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
            "GiScheduleRays",
        ],
        [
            "RadianceTrace",
            "RadianceFilter",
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
            "IrradianceBuildTiles",
            "IrradianceTrace",
            "IrradianceFilter",
            "IrradianceIntegrate",
        ],
        [
            "IrradianceFilter",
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
        ["GiTrace", "GiBounce", "GiScatter", "GiFilter3"],
        ["GiScatter", "GiFilter1", "GiFilter2", "GiFilter3"],
        ["GiFilter1", "GiFilter2", "GiFilter3", "GiResolve"],
        [
            "WorldScatter",
            "ParticleSplat",
            "ParticleComposite",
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
            assert!(
                level(pair[0]) < level(pair[1]),
                "{} must precede {}",
                pair[0],
                pair[1]
            );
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
fn dynamic_transient_packing_aliases_disjoint_and_repacks_extended_lifetimes() -> anyhow::Result<()>
{
    use engine_render_core::{
        IntervalPackSpec, TransientExtent, TransientImageDesc, gpu_scene::BuiltInTransient,
        pack_transient_intervals,
    };
    use engine_rhi_vulkan::{Format, ImageUsage};

    let pack_for_graph = |g: &engine_render_core::RenderSystemGraph| -> anyhow::Result<_> {
        let plan = g.transient_lifetimes()?;
        let mut descs = BuiltInTransient::descriptors(Format::B10G11R11UfloatPack32);
        descs.extend(plan.custom_images.iter().cloned());
        let specs: Vec<IntervalPackSpec> = descs
            .iter()
            .map(|d| {
                let ext = d.extent.resolve([1280, 720], [1280, 720]);
                let bpp = match d.format {
                    Format::R8Unorm => 1u64,
                    Format::R16Sfloat => 2u64,
                    Format::R8G8B8A8Unorm | Format::B10G11R11UfloatPack32 => 4u64,
                    _ => 8u64,
                };
                let size = u64::from(ext[0]) * u64::from(ext[1]) * bpp;
                IntervalPackSpec {
                    size,
                    alignment: 65536,
                    memory_type_bits: 0b1,
                    interval: plan
                        .interval_for(d.products, d.external_output)
                        .expect("default transient target referenced by graph"),
                }
            })
            .collect();
        Ok(pack_transient_intervals(&specs))
    };

    // 1. Default graph automatically achieves strong transient aliasing with zero manual reuse hints.
    let g_default = default_render_systems();
    let packed_default = pack_for_graph(&g_default)?;
    assert_eq!(packed_default.heap_sizes.len(), 1);
    assert!(
        packed_default.saved_bytes() * 10 > packed_default.unaliased_bytes * 4,
        "expected >40% automatic transient aliasing savings (saved {} / {} B)",
        packed_default.saved_bytes(),
        packed_default.unaliased_bytes
    );

    // 2. A plugin extending GBuffer past Atmosphere is ACCEPTED (no artificial cycle error!)
    //    and the dynamic packer automatically places GBuf_Albedo & HdrColor at non-overlapping offsets.
    let mut g_extended = default_render_systems();
    g_extended.add(
        S::new("LateGbufReader")
            .reads(&["GBuffer"])
            .after(&["Atmosphere"]),
        LightGrid,
    );
    g_extended.declare_transient_image(TransientImageDesc::color_2d(
        "CustomPluginOverlay",
        TransientExtent::FullInput,
        Format::R16G16B16A16Sfloat,
        ImageUsage::SAMPLED | ImageUsage::STORAGE,
        &["GBuffer"],
    ));
    g_extended.validate()?;
    let packed_ext = pack_for_graph(&g_extended)?;
    let gbuf = packed_ext.placements[BuiltInTransient::GBufAlbedo.index()].as_rdg_region();
    let hdr = packed_ext.placements[BuiltInTransient::HdrColor.index()].as_rdg_region();
    assert!(
        !gbuf.overlaps(hdr),
        "dynamic packer must separate GBuf_Albedo ({gbuf:?}) and HdrColor ({hdr:?}) when a plugin extends GBuffer past Atmosphere"
    );

    // 3. Pass-level `pass_image_intervals` live in the exact same 256-tick coordinate space
    //    as `product_intervals`, allowing disjoint sub-passes within the same system group to alias!
    let mut refined_plan = g_default.transient_lifetimes()?;
    let gbuf_sys = refined_plan
        .interval_for(&["GBuffer"], false)
        .expect("GBuffer interval");
    assert_eq!(gbuf_sys.first_use % 256, 0);
    assert_eq!(gbuf_sys.last_use % 256, 255);
    let base_tick = gbuf_sys.first_use;
    refined_plan.pass_image_intervals.insert(
        "SubPassA",
        engine_render_core::TransientInterval::new(base_tick, base_tick + 1, false),
    );
    refined_plan.pass_image_intervals.insert(
        "SubPassB",
        engine_render_core::TransientInterval::new(base_tick + 2, base_tick + 3, false),
    );
    let iv_a = refined_plan
        .interval_for_image("SubPassA", &["GBuffer"], false)
        .unwrap();
    let iv_b = refined_plan
        .interval_for_image("SubPassB", &["GBuffer"], false)
        .unwrap();
    assert!(!iv_a.conflicts_with(iv_b));
    let sub_packed = pack_transient_intervals(&[
        IntervalPackSpec {
            size: 1024 * 1024,
            alignment: 65536,
            memory_type_bits: 0b1,
            interval: iv_a,
        },
        IntervalPackSpec {
            size: 1024 * 1024,
            alignment: 65536,
            memory_type_bits: 0b1,
            interval: iv_b,
        },
    ]);
    assert_eq!(sub_packed.heap_sizes, vec![1024 * 1024]);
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
