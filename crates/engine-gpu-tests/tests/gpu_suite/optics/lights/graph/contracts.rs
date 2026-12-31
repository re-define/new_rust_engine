//! Pure RDG frame-read, irradiance field counter, and cache-layer contract assertions.
use super::super::super::super::{node_reads, pass_ran};
use engine_core::system_graph::GraphNode;
use engine_render_core::layout::draw_flags::RC_PAGES;
use engine_render_core::{
    CameraSnapshot, GpuStreamStats, IndirectMode, ReflectionCache, RenderOptions, SecondaryRays,
    SurfaceMode,
};
use engine_runtime::FrameOutcome;

// Check actual captured buffer accesses, including indirect BDA loads. A clear
// or a screen-only pass must not acquire the dependencies of a ray hit shader.
pub(super) fn assert_frame_reads(nodes: &[GraphNode]) {
    // Both fixtures install an indexed receiver. Only the final dispatch in
    // each Hi-Z chain stores the camera in the pyramid's history footer.
    for prefix in ["HiZBuildMid_", "HiZBuildFinal_"] {
        let mut chunks = nodes
            .iter()
            .filter(|p| !p.skipped && p.name.starts_with(prefix))
            .peekable();
        assert!(chunks.peek().is_some(), "missing {prefix} passes");
        while let Some(chunk) = chunks.next() {
            let camera = node_reads(chunk, "camera_buf [B");
            assert_eq!(camera, chunks.peek().is_none(), "{}", chunk.name);
        }
    }
    for node in nodes.iter().filter(|p| !p.skipped) {
        let reads = |label: &str| node_reads(node, label);
        assert_indirect_resources(node);
        let (camera, atmosphere, shadow) = match node.name.as_str() {
            "AtmosphereComposite" | "HybridReflectionsShade" | "HybridTransmission" => {
                (true, true, false)
            }
            "VisibilityGeometryPass1" | "VisibilityGeometryPass2_Recovered" => {
                let draws = reads("indirect_main_buf [B") || reads("indirect_pass2_buf [B");
                (draws, false, false)
            }
            "DagBlasSelectClusters"
            | "DeformSelectClusters"
            | "GpuCullPass1_FrustumAndPrevHiZ"
            | "GpuCullPass2_RecoverDisoccluded"
            | "ClusterInstancesSeedPass"
            | "ClusterOcclusionPass1"
            | "ClusterOcclusionPass2_Recover"
            | "ClusterVisPass1"
            | "ClusterVisPass2"
            | "ClusterSoftRastPass1"
            | "ClusterSoftRastPass2_Recovered"
            | "BrickSoftRastPass1"
            | "BrickSoftRastPass2_Recovered"
            | "ClusterTessRastPass1"
            | "ClusterTessRastPass2"
            | "TessPatchRasterizePass1"
            | "TessPatchRasterizePass2"
            | "MegaGeometryRayShadows"
            | "ReflectionClassify"
            | "HybridReflections"
            | "ResampledHybridReflections"
            | "ScreenReflections"
            | "ResampledScreenReflections"
            | "TransmissionClassify"
            | "ScreenTransmission"
            | "PcgGrid"
            | "PcgScatter"
            | "ParticleSimulateAndSplat"
            | "ParticleComposite"
            | "NiagaraRenderHDR" => (true, false, false),
            "VsmAllocatePhysicalPagesPass" => {
                assert!(reads("vsm_wanted_buf [B"));
                (false, false, true)
            }
            "VsmMarkVisiblePagesPass"
            | "VsmInvalidateDynamicPass"
            | "IndexedShadowCull"
            | "ShadowInstanceSeed"
            | "ShadowCullClipmapsAndHorizon"
            | "ShadowRetryRootCut"
            | "ShadowMaskResolvePass" => (true, false, true),
            "VsmRasterDirtyPages" | "ShadowDepthPass_Far" => {
                let draws = reads("cluster_args_buf [B")
                    || reads("indirect_near_buf [B")
                    || reads("indirect_far_buf [B");
                (draws, false, draws && node.name == "VsmRasterDirtyPages")
            }
            "TessSeedOccludedPatchesP2"
            | "TessInitSplitArgsP1"
            | "TessInitSplitArgsP2"
            | "ClearVsmWantedBuf"
            | "ShadowCheckQueues"
            | "ShadowCheckRootCut"
            | "ParticleClear"
            | "ReflectionComposite" => (false, false, false),
            name if name.starts_with("ClusterBvh") || name.starts_with("TessPatchSplitP") => {
                (true, false, false)
            }
            name if name.starts_with("ShadowBvhLevel") => (true, false, true),
            _ => continue,
        };
        assert_eq!(reads("camera_buf [B"), camera, "{} camera", node.name);
        assert_eq!(
            reads("atmosphere_buf [B"),
            atmosphere,
            "{} atmosphere",
            node.name
        );
        assert_eq!(reads("vsm_frame_buf [B"), shadow, "{} clipmaps", node.name);
    }
}

fn assert_indirect_resources(node: &GraphNode) {
    let reads = |label: &str| node_reads(node, label);
    let writes = |label: &str| node.writes.iter().any(|name| name.starts_with(label));
    let name = node.name.as_str();
    let tables = match name {
        "VsmInvalidateDynamicPass"
        | "ShadowInstanceSeed"
        | "ShadowCullClipmapsAndHorizon"
        | "ShadowRetryRootCut" => (true, true),
        n if n.starts_with("ShadowBvhLevel") => (true, true),
        "IndexedShadowCull" => (true, false),
        "VsmRasterDirtyPages" | "ShadowDepthPass_Far" => {
            let clusters = reads("cluster_args_buf [B");
            (
                clusters || reads("indirect_near_buf [B") || reads("indirect_far_buf [B"),
                clusters,
            )
        }
        "GiProjectBrdf" => {
            assert!(reads("world_light_grid [B"), "{name}");
            return;
        }
        "Gi12EvalFar" | "PropagateWorldCache" => {
            assert!(reads("vis_frame_buf [B"), "{name}");
            return;
        }
        "HybridReflectionsShade" | "HybridTransmission" => {
            assert!(
                writes("geom_page_used_bits_buf [B"),
                "{name} missing ray page touch"
            );
            assert!(
                writes("feedback_buf [B"),
                "{name} missing hit lighting counters"
            );
            return;
        }
        "ScreenReflections" | "ResampledScreenReflections" | "ScreenTransmission" => {
            assert!(
                !writes("geom_page_used_bits_buf [B"),
                "{name} cannot touch hit geometry"
            );
            return;
        }
        "CopyGeomPageUsedBitsToHost" => {
            assert!(
                reads("geom_page_used_bits_buf [B")
                    && writes("geom_page_used_bits_readback_buf [B")
            );
            return;
        }
        _ => return,
    };
    assert_eq!(reads("mesh_table_buf [B"), tables.0, "{name} mesh table");
    assert_eq!(
        reads("assembly_transforms_buf [B"),
        tables.1,
        "{name} assembly transforms"
    );
}

fn assert_irradiance_field_stats(
    stats: &GpuStreamStats,
    opts: RenderOptions,
    surface: bool,
    field: bool,
) {
    let [
        marked,
        ready,
        traced,
        _,
        screen,
        world,
        sky,
        base,
        detail,
        stalls,
        pages,
        moved,
        invalid,
        pixels,
        missing,
    ] = stats.irradiance_field;
    assert_eq!(marked > 0, field, "{opts:?}");
    if field {
        assert!(marked >= ready && ready > 0 && traced > 0);
        assert!(screen + world + sky <= base + detail);
        assert!(moved <= traced && invalid <= traced && pages >= ready && pages <= RC_PAGES);
        assert!(
            pixels > 0 && missing < pixels && stalls == 0,
            "{:?}",
            stats.irradiance_field
        );
        if !surface {
            assert_eq!(world, 0);
        }
    } else {
        assert_eq!(stats.irradiance_field, [0; 15]);
    }
}

pub(super) fn assert_cache_layer_frame(
    result: &FrameOutcome,
    cam: &CameraSnapshot,
    opts: RenderOptions,
    surface: bool,
    far: bool,
) {
    let nodes = &result.metrics.rdg.graph.as_ref().unwrap().gpu.nodes;
    let ran = |name: &str| pass_ran(nodes, name);
    assert_frame_reads(nodes);
    let hybrid = opts.reflections == SurfaceMode::Hybrid && opts.rays != SecondaryRays::Screen;
    assert_eq!(ran("HybridReflectionsShade"), hybrid, "{opts:?}");
    assert_eq!(ran("PublishWorldCache"), surface, "{opts:?}");
    assert_eq!(ran("TraceWorldCache"), surface, "{opts:?}");
    assert_eq!(ran("RadianceMark"), far, "{opts:?}");
    assert_eq!(ran("RadianceTrace"), far, "{opts:?}");
    assert_eq!(ran("RadianceDecodeHits"), far, "{opts:?}");
    let gather = opts.indirect == IndirectMode::Gi12;
    assert_eq!(ran("Gi12TraceProbes"), gather);
    let field = opts.indirect == IndirectMode::Irradiance;
    for (resource, reset, active) in [
        ("ReflectionHits [B", "ResetReflectionHits", hybrid),
        ("RadianceShadeJobs [B", "ResetRadianceShadeJobs", far),
        ("IrradianceShadeJobs [B", "ResetIrradianceShadeJobs", field),
    ] {
        assert_eq!(ran(reset), active, "{reset} {opts:?}");
        let mut users = nodes.iter().filter(|pass| {
            !pass.skipped
                && pass
                    .reads
                    .iter()
                    .chain(&pass.writes)
                    .any(|s| s.starts_with(resource))
        });
        if active {
            let clear = users.next().expect("missing queue reset");
            assert_eq!(clear.name, reset);
            assert_eq!(clear.queue, "Graphics");
            // Decode/trace and shade must share the reset queue without extending
            // its lifetime into a concurrent classification or ray pass.
            let consumers = users.inspect(|pass| {
                assert_eq!(pass.group, clear.group, "{}", pass.name);
                assert_eq!(pass.queue, clear.queue, "{}", pass.name);
            });
            assert_eq!(consumers.count(), 2, "{resource}");
        } else {
            assert!(users.next().is_none(), "{resource}");
        }
    }
    for pass in [
        "IrradianceMark",
        "IrradianceRelocate",
        "IrradianceTrace",
        "IrradianceDecodeHits",
        "IrradianceIntegrate",
        "IrradianceOcclusion",
        "IrradianceInterpolate",
        "IrradianceResolve",
    ] {
        assert_eq!(ran(pass), field, "{pass} {opts:?}");
    }
    assert_eq!(ran("Gi12Resolve"), gather);
    let produced = nodes
        .iter()
        .any(|n| !n.skipped && n.writes.iter().any(|s| s.starts_with("DiffuseExitance ")));
    assert_eq!(produced, surface || far || gather || field);
    let gi_wavefront = opts.rays != SecondaryRays::Screen && !opts.rays.screen_first(true);
    assert_eq!(ran("GiBinScatter"), gather && gi_wavefront, "{opts:?}");
    assert_eq!(
        ran("Gi12TraceResume"),
        gather && gi_wavefront && far,
        "{opts:?}"
    );
    for node in nodes.iter().filter(|p| !p.skipped) {
        // Split ray passes only find hits; screen lighting (`DiffuseExitance`) is sampled during
        // pure-compute decode, while non-split paths sample it directly.
        let reads_exitance = match node.name.as_str() {
            "RadianceTrace" | "IrradianceTrace" => false,
            "Gi12TraceProbes" | "GiTraceBounces" => !gi_wavefront,
            "TraceWorldCache"
            | "RadianceDecodeHits"
            | "IrradianceDecodeHits"
            | "Gi12DecodeHits"
            | "GiBounceDecodeHits" => true,
            _ => continue,
        };
        assert_eq!(
            node_reads(node, "DiffuseExitance "),
            reads_exitance,
            "{}",
            node.name
        );
        assert!(!node_reads(node, "RawDirect "), "{}", node.name);
    }
    let stats = result.metrics.gpu_stream;
    assert_eq!(stats.directional[0] > 0, far, "{opts:?}");
    super::super::super::gi::assert_probe_capacity(&stats);
    assert_irradiance_field_stats(&stats, opts, surface, field);
    let [redundant, rejected, pairs] = stats.adaptive_allocation;
    let allocated = stats.radiance[1];
    let tiles = cam.width.div_ceil(16) * cam.height.div_ceil(16);
    assert_eq!(allocated + redundant + rejected, stats.probe_coverage[0]);
    assert!(2 * pairs <= allocated && allocated <= tiles.div_ceil(2));
    if opts.rays == SecondaryRays::Hardware {
        let [
            screen,
            first,
            resumed,
            reused,
            bounce,
            second,
            world_screen,
            world_hw,
        ] = stats.gi_traversal;
        assert_eq!((screen, world_screen), (0, 0));
        assert_eq!(first, stats.world_cache[15]);
        assert_eq!(bounce, second);
        assert!(first > 0 && world_hw > 0 && resumed <= first && reused <= first);
    }
    if opts.reflection_cache == ReflectionCache::Off {
        assert_eq!(stats.directional[8], 0);
    }
}
