//! NDAG city traversal audit, sample rejection, temporal culling, and synthetic geometry checks.
use super::*;
use engine_render_core::{
    CameraSnapshot, DenoiseMode, DirectMode, GeometryTuning, GpuStreamStats, IndirectMode,
    ParticleMode, PcgMode, RadianceMode, RenderOptions, SecondaryRays, ShadowMode, SurfaceMode,
};
use engine_runtime::{EngineRuntime, scene::CelestialFrame};
use std::sync::Arc;

mod synthetic;

const SIZE: [u32; 2] = [641, 359];

fn ndag_render_options() -> RenderOptions {
    RenderOptions {
        shadow: ShadowMode::Vsm,
        rays: SecondaryRays::Screen,
        direct: DirectMode::Clustered,
        indirect: IndirectMode::Ibl,
        particles: ParticleMode::Off,
        pcg: PcgMode::Off,
        reflections: SurfaceMode::Off,
        transmission: SurfaceMode::Off,
        radiance_cache: RadianceMode::Off,
        denoise: DenoiseMode::Off,
        ..Default::default()
    }
}

fn fixture() -> Result<(EngineRuntime, StudioScene, CelestialFrame)> {
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        size: SIZE,
        render: ndag_render_options(),
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = true;
    engine.world.update_streaming(scene.sample_camera(0.).0)?;
    engine.render_config.enable_taa = false;
    engine.render_config.capture_visibility = true;
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
        false,
        FrameInput::WARMUP,
    );
    Ok((engine, scene, cel))
}

fn single_level() -> GeometryTuning {
    GeometryTuning {
        instance_hierarchy: false,
        instance_hiz: false,
        node_hiz: false,
        cluster_hiz: false,
        cluster_samples: false,
        expansion_groups: 0,
        ..Default::default()
    }
}

fn vis_depth(v: u64) -> f32 {
    f32::from_bits((v >> 32) as u32)
}

fn capture(
    engine: &mut EngineRuntime,
    view: &CameraSnapshot,
    phase: &str,
    setting: GeometryTuning,
    count: usize,
    input: FrameInput,
) -> Result<(Arc<[u64]>, GpuStreamStats)> {
    engine.render_config.geometry = setting;
    let mut out = engine.step_frame(view.clone(), input, true, None, phase)?;
    if count > 1 {
        // A cold high-density view can require more uploads than the fixed
        // warmup allows. Only compare cuts of the same resident geometry.
        // Preserve single-frame tests of moving and newly unoccluded views.
        let mut quiet = u32::from(settled(&out.metrics.gpu_stream));
        let mut n = 1;
        while (n < count || quiet < QUIET) && n < MAX_WARMUP as usize {
            out = engine.step_frame(view.clone(), input, true, None, phase)?;
            n += 1;
            quiet = if settled(&out.metrics.gpu_stream) {
                quiet + 1
            } else {
                0
            };
        }
        let s = &out.metrics.gpu_stream;
        println!(
            "NDAG view settled in {n} frames, {} stream pages, {} far clusters",
            s.geom_stream_pages_resident, s.shadow_far_clusters
        );
        assert!(quiet >= QUIET, "streaming did not converge");
    }
    let stats = out.metrics.gpu_stream;
    assert_eq!(
        (stats.traversal.overflow, stats.traversal.shadow_spill),
        (0, 0)
    );
    assert!(!stats.shadow_retried);
    Ok((out.metrics.visibility.unwrap(), stats))
}

fn compare(a: &[u64], b: &[u64]) {
    assert_eq!(a.len(), (SIZE[0] * SIZE[1]) as usize);
    assert_eq!(a.len(), b.len());
    let mut changed = 0usize;
    let mut missing = 0usize;
    let mut worst = 0f32;
    for (index, (&x, &y)) in a.iter().zip(b).enumerate() {
        let (before, after) = (vis_depth(x), vis_depth(y));
        if before != after && changed < 4 {
            println!(
                "Vis64 mismatch at ({},{}): {x:016x} vs {y:016x}",
                index % SIZE[0] as usize,
                index / SIZE[0] as usize
            );
        }
        changed += usize::from(before != after);
        missing += usize::from((before == 0.) != (after == 0.));
        worst = worst.max((before - after).abs());
    }
    println!(
        "NDAG raw depth differences {changed}, coverage differences {missing}, max delta {worst}"
    );
    assert_eq!(missing, 0);
    assert_eq!(changed, 0);
}

/// Phase 1: sample rejection preserves depth across pixel phases on the 0.57 view.
/// Run first while only 0.57 pages exist so unrelated earlier views cannot hit
/// idle-page eviction mid-comparison.
fn check_sample_rejection_phases(
    engine: &mut EngineRuntime,
    scene: &StudioScene,
    cel: &CelestialFrame,
    plain: GeometryTuning,
) -> Result<()> {
    let filtered = GeometryTuning {
        cluster_samples: true,
        ..plain
    };
    let limits = engine.render_config.page_budgets;
    let mut saved = 0;
    for jitter in [[0., 0.], [0.875, -0.75], [-0.375, 0.625]] {
        let view = make_camera(
            scene.camera(),
            scene.sample_camera(0.57),
            SIZE,
            SIZE,
            cel,
            [jitter[0] / SIZE[0] as f32, jitter[1] / SIZE[1] as f32],
        );
        let (depth, before) = capture(engine, &view, cel.phase, plain, 8, FrameInput::WARMUP)?;
        engine.render_config.page_budgets.geometry_installs = 0;
        engine.render_config.page_budgets.texture_uploads = 0;
        let (visible, after) = capture(
            engine,
            &view,
            cel.phase,
            filtered,
            8,
            FrameInput::interactive(0., 0.),
        )?;
        engine.render_config.page_budgets = limits;
        compare(&depth, &visible);
        assert_eq!(
            before.geom_stream_pages_resident,
            after.geom_stream_pages_resident
        );
        println!(
            "Sample phase {jitter:?} submitted triangles {} -> {}, bricks {} -> {}",
            before.effective_cluster_tris_main,
            after.effective_cluster_tris_main,
            before.voxel_bricks_rendered,
            after.voxel_bricks_rendered
        );
        assert!(after.effective_cluster_tris_main <= before.effective_cluster_tris_main);
        saved += before.effective_cluster_tris_main - after.effective_cluster_tris_main;
    }
    assert!(saved > 0);
    Ok(())
}

/// Phase 2: fused walk, temporal culling, raster audit (at 0.32), and moving recovery.
fn check_traversal_audit_and_moving_recovery(
    engine: &mut EngineRuntime,
    scene: &StudioScene,
    cel: &CelestialFrame,
    plain: GeometryTuning,
) -> Result<()> {
    let mut frame = |at, setting: GeometryTuning, count, input| {
        let view = make_camera(
            scene.camera(),
            scene.sample_camera(at),
            SIZE,
            SIZE,
            cel,
            [0.; 2],
        );
        // Freeze stream installations on the reference draw. A disk read
        // completing between the two submissions must not refine its cut.
        let limits = engine.render_config.page_budgets;
        if count == 1 && !setting.instance_hierarchy {
            engine.render_config.page_budgets.geometry_installs = 0;
            engine.render_config.page_budgets.texture_uploads = 0;
        }
        let result = capture(engine, &view, cel.phase, setting, count, input);
        engine.render_config.page_budgets = limits;
        result
    };
    let mut seen = [false; 4];
    for at in [0., 0.32, 0.57] {
        let (depth, base) = frame(at, plain, 28, FrameInput::WARMUP)?;
        assert_eq!(base.traversal.fused_groups, 0);
        assert_eq!(base.traversal.deferred, 0);
        seen[0] |= base.traversal.simple > 0;
        seen[1] |= base.traversal.complex > 0;
        assert!(base.traversal.ranges > 0 && base.traversal.ranges < base.traversal.range_clusters);
        if at == 0.32 {
            assert_eq!(base.raster_work, [0; 14]);
            let audit = GeometryTuning {
                raster_audit: true,
                ..plain
            };
            let (audited, stats) = frame(at, audit, 8, FrameInput::WARMUP)?;
            let [tris, boxes, covered, lost, mask, cut, hw, hw_lost, ..] = stats.raster_work;
            println!("Audited raster work {:?}", stats.raster_work);
            assert!(tris > 0 && tris <= stats.effective_cluster_tris_main);
            assert!(boxes >= covered && covered >= lost && covered > 0);
            assert!(hw > 0 && hw >= hw_lost && mask >= cut);
            compare(&depth, &audited);
        }
        let (fused, wide) = frame(
            at,
            GeometryTuning {
                expansion_groups: 32768,
                ..plain
            },
            10,
            FrameInput::WARMUP,
        )?;
        assert!(wide.traversal.fused_groups > 0 && wide.traversal.shadow_ranges > 0);
        assert!(wide.traversal.shadow_shared > 0);
        // Fusing can conservatively visit children whose parent would have
        // been rejected. The winning depth must nevertheless be bit-identical.
        assert_eq!(base.shadow_far_clusters, wide.shadow_far_clusters);
        compare(&depth, &fused);
        let (temporal, culled) = frame(at, GeometryTuning::default(), 12, FrameInput::WARMUP)?;
        seen[2] |= culled.traversal.deferred > 0;
        assert!(culled.traversal.recovered <= culled.traversal.deferred);
        seen[3] |= culled.traversal.cell_frustum > 0;
        compare(&depth, &temporal);
    }
    assert_eq!(seen, [true; 4]);
    // Alternate reference and temporal frames. A newly revealed surface must
    // recover on the first moving frame, before the history has settled.
    let mut recovered = 0;
    for step in 1..=20 {
        let at = 0.57 + step as f32 * 0.001;
        let (moving, a) = frame(at, GeometryTuning::default(), 1, FrameInput::WARMUP)?;
        // Re-render the same presentation instant. A second warmup tick would
        // advance the indexed HLOD masks independently of the NDAG traversal.
        let (reference, b) = frame(at, plain, 1, FrameInput::interactive(0., 0.))?;
        assert_eq!(
            a.static_blocks.transition_rows,
            b.static_blocks.transition_rows
        );
        assert_eq!(b.geom_pages_uploaded_this_frame, 0);
        assert_eq!(b.svt_tiles_uploaded_this_frame, 0);
        assert_eq!(a.geom_stream_pages_resident, b.geom_stream_pages_resident);
        compare(&reference, &moving);
        recovered += a.traversal.recovered + b.traversal.recovered;
    }
    assert!(
        recovered > 0,
        "moving camera did not exercise instance recovery"
    );
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn ndag_city_audit_sample_rejection_and_temporal_culling() -> Result<()> {
    let (mut engine, scene, cel) = fixture()?;
    let plain = single_level();
    check_sample_rejection_phases(&mut engine, &scene, &cel, plain)?;
    check_traversal_audit_and_moving_recovery(&mut engine, &scene, &cel, plain)
}

#[test]
#[ignore = "requires Vulkan"]
fn ndag_synthetic_wide_meshlet_coverage_occlusion_and_skin_bounds() -> Result<()> {
    let (mut engine, view) = synthetic::fixture()?;
    let mut spawned = Vec::new();

    // Phase 1: wide meshlet rasterizes all 128 triangles on both HW and SW paths.
    spawned.extend(synthetic::check_wide_meshlet_hw_sw(&mut engine, &view)?);
    despawn_all(&mut engine.world, &mut spawned);

    // Phase 2: coverage and opaque jobs share a list without writing depth through holes.
    spawned.extend(synthetic::check_coverage_and_opaque(&mut engine, &view)?);
    despawn_all(&mut engine.world, &mut spawned);

    // Phase 3: recovers complete Morton cells as soon as the occluder leaves.
    spawned.extend(synthetic::check_morton_cell_occlusion_recovery(
        &mut engine,
        &view,
    )?);
    despawn_all(&mut engine.world, &mut spawned);

    // Phase 4: skin bounds include unweighted vertices in a mixed mesh.
    synthetic::check_mixed_weight_skin_bounds(&mut engine, &view)
}
