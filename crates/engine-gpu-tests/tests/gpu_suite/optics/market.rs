//! Fixed receiver, live animation. Do not use WARMUP for measured frames.
//! A camera-only still misses invalidations caused by actors outside the crop.
use super::*;
use engine_render_core::DenoiseMode;

const EXTENT: [u32; 2] = [1280, 720];
const FRAMES: u32 = 224;

#[derive(Default)]
struct Pixel {
    byte: usize,
    sum: u32,
    squares: u32,
    last: i32,
    delta: i32,
    spikes: u32,
}

impl Pixel {
    fn record(&mut self, frame: &[u8], i: u32) {
        let v = i32::from(frame[self.byte]);
        self.sum += v as u32;
        self.squares += (v * v) as u32;
        let d = v - self.last;
        if i >= 2 && self.delta * d < 0 && self.delta.abs().min(d.abs()) > 8 {
            self.spikes += 1;
        }
        self.delta = d;
        self.last = v;
    }
}

fn region(inside: impl Fn(i32, i32) -> bool) -> Vec<Pixel> {
    let [w, h] = EXTENT;
    (0..w * h)
        .filter(|&i| inside((i % w) as i32, (i / w) as i32))
        .map(|i| Pixel {
            byte: 4 * i as usize + 2,
            ..Default::default()
        })
        .collect()
}

fn strip(x: i32, y: i32, end_x: i32, end_y: i32, radius: i32) -> Vec<Pixel> {
    let height = end_y - y;
    region(|u, v| {
        (y..=end_y).contains(&v)
            && ((u - x) * height - (v - y) * (end_x - x)).abs() < radius * height
    })
}

fn check(name: &str, pixels: &[Pixel]) -> f64 {
    let n = f64::from(FRAMES);
    let count = pixels.len() as f64;
    let mut blue = 0.;
    let mut sd = 0.;
    let mut spikes = 0;
    for p in pixels {
        let mean = f64::from(p.sum) / n;
        blue += mean;
        sd += (f64::from(p.squares) / n - mean * mean).max(0.).sqrt();
        spikes += p.spikes;
    }
    blue /= count;
    sd /= count;
    eprintln!("neon-floor {name} B={blue:.2} mean pixel SD={sd:.3} reversals>8={spikes}");
    assert!(sd < 1.45 && spikes <= 12, "{name} flicker regression");
    blue
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn stationary_wet_paving_under_moving_crowd() -> Result<()> {
    let mut scene = packages::afterlight()?;
    scene.set_camera(serde_json::from_slice(&std::fs::read(
        scene.directory().join("cameras/neon-floor.json"),
    )?)?)?;
    let run = packages::StudioRun {
        size: EXTENT,
        npcs: 48,
        hour: Some(20.65),
        render: RenderOptions {
            particles: ParticleMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = true;
    let view = scene.sample_camera(0.);
    let (_, settled, _) = settle_view(&mut engine, &mut clock, &scene, view, EXTENT, false)?;
    assert!(settled, "streaming must settle before measuring lighting");
    let mut runner = MarketRunner {
        engine,
        clock,
        scene,
        view,
        interactive: false,
        fixed: FrameInput::offline(60)?,
        previous: None,
    };
    // Run Fixed (plus ray mode switches), Interactive (async streaming), then
    // Reflection resampling (plus provider transition checks) on one settled view.
    for scenario in [Scenario::Fixed, Scenario::Interactive, Scenario::Reflection] {
        runner.run_scenario(scenario)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Fixed,
    Interactive,
    Reflection,
}

struct MarketRunner {
    engine: EngineRuntime,
    clock: engine_runtime::scene::SceneClock,
    scene: StudioScene,
    view: (DVec3, DVec3),
    interactive: bool,
    fixed: FrameInput,
    previous: Option<std::time::Instant>,
}

impl MarketRunner {
    fn draw(&mut self, i: u32, cut: bool, readback: bool) -> Result<engine_runtime::FrameOutcome> {
        let (step, phase) = if self.interactive {
            let now = std::time::Instant::now();
            let elapsed = self
                .previous
                .replace(now)
                .map_or(FrameInput::BENCHMARK.game_s(), |t| {
                    now.duration_since(t).as_secs_f64()
                });
            (
                FrameInput::interactive(elapsed, 1.),
                self.engine.frame_time().frame_id as u32,
            )
        } else {
            (self.fixed, i)
        };
        let input = if cut { step.with_camera_cut() } else { step };
        let cel = self.clock.publish_daylight(
            &mut self.engine.sim.world,
            self.engine.studio.hour_override,
            self.engine.studio.day_cycle_enabled,
            input,
        );
        let cam = make_camera(
            self.scene.camera(),
            self.view,
            EXTENT,
            EXTENT,
            &cel,
            jitter(phase, EXTENT[0], EXTENT[1]),
        );
        self.engine
            .step_frame(cam, input, readback, None, cel.phase)
    }

    fn run_scenario(&mut self, scenario: Scenario) -> Result<()> {
        let resample = scenario == Scenario::Reflection;
        let interactive = scenario == Scenario::Interactive;
        self.interactive = interactive;
        self.previous = None;
        self.engine.synchronous_streaming = !interactive;
        self.engine.render_config.options.reflection_resampling = resample;
        let mut regions = [
            region(|x, y| (x - 784).abs() <= 38 && (y - 416).abs() <= 31),
            strip(731, 334, 709, 517, 14),
            strip(1161, 214, 1056, 356, 13),
            region(|x, y| (x - 815).abs() <= 15 && (y - 483).abs() <= 12),
            // Test a short segment with a rough receiver. Its contrast can
            // disappear even as the full strip remains bright and stable.
            strip(737, 340, 732, 367, 7),
            strip(714, 340, 709, 367, 7),
            strip(760, 340, 755, 367, 7),
        ];
        let mut totals = [[0u64; 4]; 3];
        const PRE: u32 = 48;
        let mut measured = std::time::Instant::now();
        for i in 0..PRE + FRAMES {
            if i == PRE {
                measured = std::time::Instant::now();
            }
            let frame = self.draw(i, i == 0, i >= PRE)?;
            if i >= PRE {
                let stats = frame.metrics.gpu_stream;
                for (total, counters) in totals.iter_mut().zip([
                    stats.direct_history,
                    stats.gather_history,
                    stats.reflection_resampling,
                ]) {
                    for (sum, n) in total.iter_mut().zip(counters) {
                        *sum += u64::from(n);
                    }
                }
                let rgba = frame.rgba8.expect("requested a frame readback");
                for p in regions.iter_mut().flatten() {
                    p.record(&rgba, i - PRE);
                }
            }
        }
        self.engine.flush_gpu()?;
        if interactive {
            eprintln!(
                "neon-floor interactive {FRAMES} readbacks in {:.3}s",
                measured.elapsed().as_secs_f64()
            );
        }
        let background = check("tile", &regions[0]);
        assert!(background > 38., "indirect lighting lost");
        assert!(check("left", &regions[1]) > background + 20.);
        assert!(check("right", &regions[2]) > background + 20.);
        assert!(check("spot", &regions[3]) > background + 10.);
        let near = check("near", &regions[4]);
        let adjacent = (check("near_l", &regions[5]) + check("near_r", &regions[6])) * 0.5;
        assert!(
            near > adjacent + 15.,
            "lost near reflection: {near} vs {adjacent}"
        );
        let [direct, gi, specular] = totals;
        eprintln!("neon-floor direct {direct:?}, gather {gi:?}, specular {specular:?}");
        assert!(direct[0] > 0 && direct[1] > 0 && direct[2] > 0 && direct[2] <= direct[1]);
        assert!(gi[0] > 0 && gi[1] > 0);
        assert!(
            gi[2] * 2 < gi[1],
            "stationary view stuck in fast-response mode"
        );
        if resample {
            let [fresh, temporal, spatial, selected] = specular;
            assert!(fresh > 0 && temporal > 0 && spatial > 0 && selected > 0);
            assert!(temporal + spatial <= fresh && selected <= temporal + spatial);
            self.check_resampling_transitions(PRE + FRAMES)?;
        } else {
            assert_eq!(specular, [0; 4]);
        }
        if !resample && !interactive {
            self.check_ray_mode_switches(PRE + FRAMES)?;
        }
        Ok(())
    }

    fn check_resampling_transitions(&mut self, base_frame: u32) -> Result<()> {
        // Change specular paths on a live renderer. The old reflection
        // reservoir must expire without discarding the other two signals.
        for (stage, enabled) in [false, true, false, true].into_iter().enumerate() {
            self.engine.render_config.options.reflection_resampling = enabled;
            if stage >= 2 {
                self.engine.render_config.options.denoise = DenoiseMode::Off;
                self.engine.render_config.options.reflections = SurfaceMode::Screen;
            }
            let mut restart = false;
            for frame in 0..18 {
                let input_index = base_frame + stage as u32 * 18 + frame;
                let stats = self.draw(input_index, false, true)?.metrics.gpu_stream;
                assert!(
                    stats.direct_history[1] > 0 && stats.gather_history[1] > 0,
                    "stage {stage} frame {frame} direct {:?} GI {:?}",
                    stats.direct_history,
                    stats.gather_history
                );
                let [new, temporal, spatial, selected] = stats.reflection_resampling;
                restart |= new > 0 && temporal + spatial + selected == 0;
                if frame >= 10 {
                    if enabled {
                        assert!(restart && new > 0 && temporal > 0 && spatial > 0 && selected > 0);
                    } else {
                        assert_eq!([new, temporal, spatial, selected], [0; 4]);
                    }
                }
            }
        }
        self.engine.flush_gpu()
    }

    fn check_ray_mode_switches(&mut self, mut phase: u32) -> Result<()> {
        use engine_render_core::SecondaryRays;
        // The wet paving contains both a short blocked segment and rays
        // that must leave the screen. Switch back without recreating the view.
        for rays in [
            SecondaryRays::Hardware,
            SecondaryRays::Mega,
            SecondaryRays::Auto,
        ] {
            self.engine.render_config.options.rays = rays;
            // Counters are read at frame-slot retirement, not at image readback.
            for _ in 0..engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT {
                self.draw(phase, false, false)?;
                phase += 1;
            }
            let stats = self.draw(phase, false, true)?.metrics.gpu_stream;
            phase += 1;
            let [blocked, clear, hardware, contact] = stats.mega_traversal;
            assert_eq!(contact, 0);
            assert!(hardware > 0);
            assert_eq!(blocked + clear + hardware, stats.mega_work[1]);
            assert_eq!(blocked > 0, rays == SecondaryRays::Mega, "{rays:?}");
            assert_eq!(stats.gi_traversal[0] > 0, rays == SecondaryRays::Mega);
            if rays != SecondaryRays::Mega {
                assert_eq!(clear, 0);
            }
        }
        Ok(())
    }
}
