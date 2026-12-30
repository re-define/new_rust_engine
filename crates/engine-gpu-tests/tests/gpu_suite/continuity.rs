//! Compare the same HLOD cuts with and without sampled local shadows.
//! Both runs keep directional VSM, the viewpoint and all gameplay fixed.
use super::*;
use crate::camera::prime_view;
use engine_render_core::{
    DirectMode, IndirectMode, LocalShadows, RenderOptions, ShadowMode, SurfaceMode,
};
use engine_world::{RepresentationConfig, RepresentationIndex, World, static_scene::StaticScene};

fn install_cut(world: &mut World, config: RepresentationConfig) -> Result<()> {
    let nodes = world.representation_index().unwrap().nodes().to_vec();
    let pages = world.resource::<StaticScene>().unwrap().pages().len();
    world.install_representations(RepresentationIndex::new(config, nodes, pages.try_into()?)?);
    Ok(())
}

fn changes(a: &[u8], b: &[u8]) -> [usize; 2] {
    assert_eq!(a.len(), b.len());
    let mut counts = [0; 2];
    for (x, y) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
        let peak = x[0]
            .abs_diff(y[0])
            .max(x[1].abs_diff(y[1]))
            .max(x[2].abs_diff(y[2]));
        counts[0] += usize::from(peak > 8);
        counts[1] += usize::from(peak > 22);
    }
    counts
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_hlod_fixed_view_round_trip() -> Result<()> {
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        size: [1280, 720],
        render: RenderOptions {
            local_shadows: LocalShadows::Auto,
            shadow: ShadowMode::Vsm,
            direct: DirectMode::Clustered,
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            transmission: SurfaceMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut sky) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    engine.render_config.enable_taa = false;
    let near = engine.world.config().representation.unwrap();
    let fine = RepresentationConfig {
        aggregate_m: near.aggregate_m + 35.,
        max_error_px: near.max_error_px * 0.8,
        ..near
    };
    for local_shadows in [LocalShadows::Auto, LocalShadows::Off] {
        engine.render_config.options.local_shadows = local_shadows;
        let mut transitions = 0;
        let mut largest_endpoint = 0;
        let mut largest_step = 0;
        for position in [0., 0.395, 0.565, 0.657, 0.716, 0.951] {
            let view = scene.sample_camera(position);
            install_cut(&mut engine.world, near)?;
            prime_view(&mut engine.world, scene.camera(), view, run.size)?;
            let mut last = Vec::new();
            let mut reference = Vec::new();
            let mut peak = [0; 2];
            let mut overlap = 0;
            for step in -48..=48 {
                if step == 1 || step == 25 {
                    install_cut(&mut engine.world, if step == 1 { fine } else { near })?;
                    peak = [0; 2];
                    overlap = 0;
                }
                let input = if step == -48 {
                    FrameInput::WARMUP.with_camera_cut()
                } else {
                    FrameInput::WARMUP
                };
                let cel = sky.publish_daylight(
                    &mut engine.sim.world,
                    engine.studio.hour_override,
                    false,
                    input,
                );
                let camera = make_camera(scene.camera(), view, run.size, run.size, &cel, [0.; 2]);
                let out = engine.step_frame(camera, input, step >= -1, None, cel.phase)?;
                if step < -1 {
                    continue;
                }
                let block = out.metrics.gpu_stream.static_blocks;
                assert_eq!(block.skipped_transitions, 0);
                overlap = overlap.max(block.transition_rows);
                let rgba = out.rgba8.unwrap();
                if step >= 0 {
                    let delta = changes(&last, &rgba);
                    for i in 0..2 {
                        peak[i] = peak[i].max(delta[i]);
                    }
                    if step % 24 == 0 {
                        let ab = if step == 0 {
                            delta
                        } else {
                            changes(&reference, &rgba)
                        };
                        println!(
                            "HLOD {local_shadows:?} view={position:.3} step={step} overlap={overlap} peak={peak:?} endpoint={ab:?}"
                        );
                        assert_eq!(block.transition_rows, 0);
                        if step == 0 {
                            // No representation has changed yet. A noisy baseline
                            // would dominate both the step and endpoint metrics.
                            assert!(
                                delta[0] < 64 && delta[1] < 16,
                                "unstable fixed view {position:.3} before HLOD transition: {delta:?}"
                            );
                        } else if overlap != 0 {
                            transitions += 1;
                            largest_endpoint = largest_endpoint.max(ab[0]);
                            largest_step = largest_step.max(peak[0]);
                        }
                        reference.clone_from(&rgba);
                    }
                }
                last = rgba;
            }
        }
        assert!(transitions > 0, "the probe must exercise a real handoff");
        assert!(
            largest_step < largest_endpoint,
            "a handoff frame changed {largest_step} pixels, endpoint difference was {largest_endpoint}"
        );
    }
    engine.flush_gpu()
}

/// Recording can wait for disk reads, but must not turn every sample into
/// a camera cut. Walk the same ascent with the same elapsed view time.
#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_offline_and_interactive_views_select_the_same_hlod_pages() -> Result<()> {
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        size: [480, 270],
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            direct: DirectMode::Clustered,
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            transmission: SurfaceMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut sky) = run.load_offscreen(&scene)?;
    engine.render_config.enable_shadows = false;
    let mut reference = Vec::new();
    let mut switches = 0;
    for blocking in [true, false] {
        engine.synchronous_streaming = blocking;
        let tick = if blocking {
            FrameInput::offline(30)?
        } else {
            FrameInput::interactive(1. / 30., 1.)
        };
        for sample in 0..=40 {
            let input = if sample == 0 {
                tick.with_camera_cut()
            } else {
                tick
            };
            let view = scene.sample_camera(0.33 + sample as f32 * 0.002);
            let cel = sky.publish_daylight(&mut engine.world, Some(20.65), false, input);
            let camera = make_camera(scene.camera(), view, run.size, run.size, &cel, [0.; 2]);
            engine.step_frame(camera, input, false, None, cel.phase)?;
            if blocking && sample == 0 {
                // A synchronous world load still submits an asynchronous render frame.
                // Draining that first frame must enable the GPU residency gate exactly once.
                let version = |engine: &engine_runtime::EngineRuntime| {
                    engine
                        .world
                        .representation_index()
                        .unwrap()
                        .residency_version()
                };
                let before = version(&engine);
                engine.flush_gpu()?;
                let after = version(&engine);
                assert!(after > before, "flush lost the first GPU residency report");
                engine.flush_gpu()?;
                assert_eq!(version(&engine), after, "empty flush replayed a report");
            }
            let cut = engine.world.representation_selection().unwrap();
            if sample == 0 {
                assert_eq!(cut.stats.switches, 0);
            }
            if blocking {
                switches += cut.stats.switches;
                reference.push((cut.visible.clone(), cut.prewarm.clone(), cut.stats.switches));
            } else {
                let (visible, prewarm, changed) = &reference[sample];
                assert!(
                    cut.visible == *visible,
                    "selected pages differ at sample {sample}"
                );
                assert!(
                    cut.prewarm == *prewarm,
                    "prewarm differs at sample {sample}"
                );
                assert_eq!(cut.stats.switches, *changed, "sample {sample}");
            }
        }
    }
    println!("Afterlight matched live and captured HLOD selections across {switches} switches");
    assert!(switches > 0);
    engine.flush_gpu()
}
