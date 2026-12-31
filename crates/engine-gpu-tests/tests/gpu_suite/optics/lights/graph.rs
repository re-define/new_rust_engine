//! RDG frame-buffer read contracts, cache layer ownership, and probe history survival.
mod contracts;

use super::*;
use contracts::{assert_cache_layer_frame, assert_frame_reads};
use engine_render_core::{RadianceMode, ReflectionCache, SecondaryRays};

fn check_world_grid_and_vsm_clears(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    base: RenderOptions,
) -> Result<Vec<engine_core::EntityId>> {
    let mat = e
        .assets
        .insert_named("grid/receiver", MaterialAsset::default());
    let receiver = panel(e, cam, mat.id, 3., 2.)?;
    e.render_config.capture_graph = true;
    e.render_config.enable_shadows = true;
    for (options, lights, revisions) in [
        (base, false, false),
        (
            RenderOptions {
                reflections: SurfaceMode::Screen,
                ..base
            },
            true,
            true,
        ),
        (
            RenderOptions {
                direct: DirectMode::Mega,
                ..base
            },
            true,
            false,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Gi12,
                ..base
            },
            true,
            true,
        ),
        (
            RenderOptions {
                shadow: ShadowMode::Vsm,
                pcg: PcgMode::Scatter,
                particles: ParticleMode::Fireflies,
                ..base
            },
            false,
            false,
        ),
        (base, false, false),
    ] {
        e.render_config.options = options;
        let result = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
        let nodes = &result.metrics.rdg.graph.as_ref().unwrap().gpu.nodes;
        let ran = |name: &str| pass_ran(nodes, name);
        assert_frame_reads(nodes);
        assert!(ran("AtmosphereComposite"));
        assert!(ran("GpuCullPass1_FrustumAndPrevHiZ") && ran("VisibilityGeometryPass1"));
        assert_eq!(
            ran("ScreenReflections"),
            options.reflections == SurfaceMode::Screen
        );
        assert_eq!(ran("WorldLightGridReset"), lights, "{options:?}");
        assert_eq!(ran("WorldOccluders"), revisions, "{options:?}");
        let wanted = nodes.iter().find(|p| p.name == "ClearVsmWantedBuf");
        if options.shadow == ShadowMode::Vsm {
            let clear = wanted.expect("VSM has to initialize its own request mask");
            assert_eq!(clear.group, "VsmMark");
            assert!(!clear.skipped && ran("VsmMarkVisiblePagesPass"));
            assert!(ran("VsmAllocatePhysicalPagesPass") && ran("ShadowMaskResolvePass"));
            assert!(
                ran("PcgScatter") && ran("ParticleSimulateAndSplat") && ran("ParticleComposite")
            );
        } else {
            assert!(wanted.is_none());
        }
    }
    Ok(vec![receiver])
}

fn check_cache_layer_combinations(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    cache_base: RenderOptions,
) -> Result<Vec<engine_core::EntityId>> {
    let mat = e
        .assets
        .insert_named("cache/receiver", MaterialAsset::default());
    let receiver = panel(e, cam, mat.id, 3., 2.)?;
    e.render_config.capture_graph = true;
    for (opts, surface, far) in [
        (
            RenderOptions {
                indirect: IndirectMode::Gi12,
                rays: SecondaryRays::Hardware,
                ..cache_base
            },
            true,
            true,
        ),
        (cache_base, true, true),
        (
            RenderOptions {
                radiance_cache: RadianceMode::Directional,
                ..cache_base
            },
            false,
            true,
        ),
        (
            RenderOptions {
                radiance_cache: RadianceMode::World,
                ..cache_base
            },
            true,
            false,
        ),
        (
            RenderOptions {
                reflection_cache: ReflectionCache::Shared,
                ..cache_base
            },
            false,
            false,
        ),
        (
            RenderOptions {
                reflection_cache: ReflectionCache::Off,
                ..cache_base
            },
            false,
            false,
        ),
        (
            RenderOptions {
                rays: SecondaryRays::Screen,
                ..cache_base
            },
            false,
            false,
        ),
        (
            RenderOptions {
                reflections: SurfaceMode::Off,
                ..cache_base
            },
            false,
            false,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Gi12,
                reflection_cache: ReflectionCache::Off,
                ..cache_base
            },
            true,
            true,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Irradiance,
                ..cache_base
            },
            true,
            true,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Irradiance,
                reflection_cache: ReflectionCache::Shared,
                ..cache_base
            },
            true,
            false,
        ),
        (
            RenderOptions {
                indirect: IndirectMode::Irradiance,
                radiance_cache: RadianceMode::Off,
                ..cache_base
            },
            false,
            false,
        ),
        (cache_base, true, true),
    ] {
        e.render_config.options = opts;
        let result = step_warmup(e, cam, phase, 5)?;
        assert_cache_layer_frame(&result, cam, opts, surface, far);
    }
    super::indirect::check_world_gi_switches(e, cam, phase)?;
    Ok(vec![receiver])
}

fn check_direct_sampling_preserves_history(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    let mat = e
        .assets
        .insert_named("history/receiver", MaterialAsset::default());
    let ids = vec![
        panel(e, cam, mat.id, 3., 20.)?,
        panel(e, cam, mat.id, -4., 20.)?,
    ];
    // Ignore pipelined feedback frames retired from Phase 2 or clear_phase's camera cut.
    let phase_start = e.frame_time().frame_id + 1;
    let mut start = u64::MAX;
    let mut cut = None;
    let mut checked = 0;
    let mut cleared = false;
    let mut prior_rows = None;
    for i in 0..42 {
        let mut input = FrameInput::WARMUP;
        if (22..32).contains(&i) {
            let o = &mut e.render_config.options;
            o.light_samples = [LightSamples::Two, LightSamples::One][i % 2];
            o.direct = [DirectMode::MegaFull, DirectMode::Mega][i % 2];
            o.reflections = [SurfaceMode::Off, SurfaceMode::Hybrid][i % 2];
        }
        if i == 32 {
            input = input.with_camera_cut();
        }
        let out = e.step_frame(cam.clone(), input, false, None, phase)?;
        if i == 32 {
            cut = Some(out.time.frame_id);
        }
        if i == 22 {
            start = out.time.frame_id;
        }
        let stats = out.metrics.gpu_stream;
        let Some(frame) = stats.feedback_frame_id else {
            continue;
        };
        if frame < phase_start {
            continue;
        }
        super::super::gi::assert_probe_capacity(&stats);
        // Every successful reservation contributes a measurement. Many
        // observers may merge into one row, but a row is published only once.
        let [_, _, _, offers, stored, _] = stats.radiance;
        let [_, _, _, _, _, _, full, no_data, new, retired, active, ..] = stats.world_cache;
        assert!(new <= stored && stored <= active, "frame {frame}");
        assert!(stored + stats.radiance_merged + full + no_data <= offers);
        if let Some((last, rows)) = prior_rows
            && last + 1 == frame
            && Some(frame) != cut
        {
            assert_eq!(rows + new, active + retired, "row accounting at {frame}");
        }
        prior_rows = Some((frame, active));
        // Same-frame publications may already be hit on a camera cut.
        let support = [
            active - new,
            stats.directional[1],
            stats.probe_directions[1],
        ];
        if Some(frame) == cut {
            assert_eq!(support, [0; 3], "cut {frame}");
            cleared = true;
        } else if frame >= start && cut.is_none_or(|c| frame < c) {
            assert!(
                support.iter().all(|&n| n > 0),
                "frame {frame}, cache survivors/ready/history {support:?}"
            );
            checked += 1;
        }
    }
    assert!(cleared);
    assert_eq!(checked, 10);
    Ok(ids)
}

#[test]
#[ignore = "requires MegaGeometry, Vulkan and Afterlight assets"]
fn rdg_frame_reads_cache_layers_and_irradiance_overlap() -> Result<()> {
    let base = RenderOptions {
        direct: DirectMode::Clustered,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        transmission: SurfaceMode::Off,
        shadow: ShadowMode::Off,
        local_shadows: LocalShadows::Off,
        rays: SecondaryRays::Screen,
        particles: ParticleMode::Off,
        ..Default::default()
    };
    let (mut e, cam, phase, validation) = fixture_afterlight_sized(base, 20.65, [323, 185])?;
    let mut ids = Vec::new();

    // Phase 1: consumers request the world grid and VSM owns its clear.
    ids.extend(check_world_grid_and_vsm_clears(&mut e, &cam, phase, base)?);

    // Phase 2: independent cache consumers request and release each layer + world GI switches.
    let cache_base = RenderOptions {
        indirect: IndirectMode::Ibl,
        rays: SecondaryRays::Mega,
        reflection_cache: ReflectionCache::Request,
        ..Default::default()
    };
    clear_phase(&mut e, &mut ids, &cam, phase, cache_base)?;
    ids.extend(check_cache_layer_combinations(
        &mut e, &cam, phase, cache_base,
    )?);

    // Phase 3: changing direct sampling preserves probe and cache history until a cut.
    clear_phase(&mut e, &mut ids, &cam, phase, RenderOptions::default())?;
    ids.extend(check_direct_sampling_preserves_history(
        &mut e, &cam, phase,
    )?);

    // Phase 4: irradiance field reuses overlap after travel and clears on explicit cut.
    clear_phase(
        &mut e,
        &mut ids,
        &cam,
        phase,
        RenderOptions {
            indirect: IndirectMode::Irradiance,
            radiance_cache: RadianceMode::Off,
            reflections: SurfaceMode::Off,
            ..Default::default()
        },
    )?;
    ids.extend(super::super::gi::check_irradiance_overlap_and_cut(
        &mut e, &cam, phase,
    )?);
    despawn_all(&mut e.world, &mut ids);
    finish_fixture(e, validation)
}
