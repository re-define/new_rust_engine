//! Fixed receiver, live animation. Do not use WARMUP for measured frames.
//! A camera-only still misses invalidations caused by actors outside the crop.
use super::*;
use engine_render_core::{DenoiseMode, ResamplingOptions};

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
    check_neon_floor(Scenario::Fixed)
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn resampled_wet_paving_with_moving_crowd_and_live_switches() -> Result<()> {
    check_neon_floor(Scenario::Reuse)
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn stationary_wet_paving_with_interactive_clock_and_async_streaming() -> Result<()> {
    check_neon_floor(Scenario::Interactive)
}

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Fixed,
    Interactive,
    Reuse,
}

fn check_neon_floor(scenario: Scenario) -> Result<()> {
    let resample = scenario == Scenario::Reuse;
    let interactive = scenario == Scenario::Interactive;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join("scenes/afterlight");
    let mut scene = packages::catalog()?.open(&path)?;
    scene.set_camera(serde_json::from_slice(&std::fs::read(
        path.join("cameras/neon-floor.json"),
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
    let (mut engine, mut clock) = packages::load_offscreen(&scene, &root.join("assets"), &run)?;
    engine.synchronous_streaming = true;
    engine.use_scene_camera = true;
    let view = scene.sample_camera(0.);
    let (_, settled, _) = settle_view(&mut engine, &mut clock, &scene, view, EXTENT, false)?;
    assert!(settled, "streaming must settle before measuring lighting");
    engine.synchronous_streaming = !interactive;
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
    let enabled = ResamplingOptions {
        direct: true,
        indirect: true,
        reflection: true,
    };
    // Change settings after the same renderer has already drawn default frames.
    if resample {
        engine.render_config.options.restir = enabled;
    }
    let mut totals = [[0u64; 4]; 3];
    const PRE: u32 = 48;
    let fixed = FrameInput::offline(60)?;
    let mut previous = None;
    let mut draw = |engine: &mut EngineRuntime, i, cut: bool, readback| {
        let (step, phase) = if interactive {
            let now = std::time::Instant::now();
            let elapsed = previous
                .replace(now)
                .map_or(FrameInput::BENCHMARK.game_s(), |t| {
                    now.duration_since(t).as_secs_f64()
                });
            (
                FrameInput::interactive(elapsed, 1.),
                engine.frame_time().frame_id as u32,
            )
        } else {
            (fixed, i)
        };
        let input = if cut { step.with_camera_cut() } else { step };
        let cel = clock.publish_daylight(
            &mut engine.world,
            engine.hour_override,
            engine.day_cycle_enabled,
            input,
        );
        let cam = make_camera(
            scene.camera(),
            view,
            EXTENT,
            EXTENT,
            &cel,
            jitter(phase, EXTENT[0], EXTENT[1]),
        );
        engine.step_frame(cam, input, readback, None, cel.phase)
    };
    let mut measured = std::time::Instant::now();
    for i in 0..PRE + FRAMES {
        if i == PRE {
            measured = std::time::Instant::now();
        }
        let frame = draw(&mut engine, i, i == 0, i >= PRE)?;
        if i >= PRE {
            for (total, counters) in totals.iter_mut().zip(frame.metrics.gpu_stream.resampling) {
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
    engine.flush_gpu()?;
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
    eprintln!("neon-floor reuse {totals:?}");
    if resample {
        // This view contains no stochastic light tail. Test DI reuse on
        // dense panels in lights.rs, including the independent cut test.
        let [direct, gi, specular] = totals;
        assert_eq!(direct, [0; 4]);
        for [fresh, temporal, spatial, selected] in [gi, specular] {
            assert!(fresh > 0 && temporal > 0 && spatial > 0 && selected > 0);
            assert!(temporal + spatial <= fresh && selected <= temporal + spatial);
        }
        let mut i = PRE + FRAMES;
        // Allow for delayed feedback. An uninterrupted stream should never
        // lose all its previous samples as another stream is toggled. A
        // restarted stream must have a fresh-only frame before it recovers.
        for mode in [
            ResamplingOptions {
                direct: false,
                ..enabled
            },
            ResamplingOptions {
                indirect: false,
                ..enabled
            },
            enabled,
            ResamplingOptions {
                reflection: false,
                ..enabled
            },
            enabled,
        ] {
            let before = engine.render_config.options.restir;
            engine.render_config.options.restir = mode;
            let mut cold = [false; 2];
            let mut last = [[0; 4]; 3];
            for _ in 0..12 {
                last = draw(&mut engine, i, false, false)?
                    .metrics
                    .gpu_stream
                    .resampling;
                i += 1;
                for (seen, [fresh, t, s, used]) in cold.iter_mut().zip(&last[1..]) {
                    *seen |= *fresh > 0 && t + s + used == 0;
                }
            }
            eprintln!("neon-floor independent streams {mode:?}, fresh-only {cold:?}");
            for (k, (was, on)) in [
                (before.indirect, mode.indirect),
                (before.reflection, mode.reflection),
            ]
            .into_iter()
            .enumerate()
            {
                if on {
                    assert_eq!(cold[k], !was, "unrelated history reset or stale stream {k}");
                    assert!(last[k + 1][1] > 0 && last[k + 1][3] > 0);
                } else {
                    assert_eq!(last[k + 1], [0; 4]);
                }
            }
        }
        // Include the delayed GPU statistics. The last frames must only
        // report active streams. A camera cut forces a frame of fresh RIS.
        for (mode, active) in [
            (ResamplingOptions::default(), [false, false, false]),
            (
                ResamplingOptions {
                    indirect: true,
                    ..Default::default()
                },
                [false, true, false],
            ),
            (
                ResamplingOptions {
                    reflection: true,
                    ..Default::default()
                },
                [false, false, true],
            ),
            (enabled, [false, true, true]),
        ] {
            engine.render_config.options.restir = mode;
            engine.render_config.options.denoise = DenoiseMode::Off;
            engine.render_config.options.reflections = SurfaceMode::Screen;
            let mut last = [[0; 4]; 3];
            let mut reset = [false; 3];
            for j in 0..16 {
                last = draw(&mut engine, i, j == 6, false)?
                    .metrics
                    .gpu_stream
                    .resampling;
                if j >= 6 {
                    for (seen, [fresh, t, s, reused]) in reset.iter_mut().zip(last) {
                        *seen |= fresh > 0 && t + s + reused == 0;
                    }
                }
                i += 1;
            }
            eprintln!("neon-floor switch {mode:?} {last:?} cut {reset:?}");
            for ((on, seen), [fresh, t, s, reused]) in active.into_iter().zip(reset).zip(last) {
                if on {
                    assert!(seen && fresh > 0 && t + s > 0 && reused > 0);
                } else {
                    assert_eq!([fresh, t, s, reused], [0; 4]);
                }
            }
        }
        engine.flush_gpu()?;
    } else {
        assert_eq!(totals, [[0; 4]; 3]);
    }
    Ok(())
}
