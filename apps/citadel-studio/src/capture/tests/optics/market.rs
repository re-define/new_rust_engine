//! Fixed receiver, live animation. Do not use WARMUP for measured frames.
//! A camera-only still misses invalidations caused by actors outside the crop.
use super::*;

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
    let mut regions = [
        region(|x, y| (x - 784).abs() <= 38 && (y - 416).abs() <= 31),
        strip(731, 334, 709, 517, 14),
        strip(1161, 214, 1056, 356, 13),
        region(|x, y| (x - 815).abs() <= 15 && (y - 483).abs() <= 12),
    ];
    const PRE: u32 = 48;
    let step = FrameInput::offline(60)?;
    for i in 0..PRE + FRAMES {
        let input = if i == 0 { step.with_camera_cut() } else { step };
        let cel = clock.publish_daylight(&mut engine.world, engine.hour_override, false, input);
        let cam = make_camera(
            scene.camera(),
            view,
            EXTENT,
            EXTENT,
            &cel,
            jitter(i, EXTENT[0], EXTENT[1]),
        );
        let frame = engine.step_frame(cam, input, i >= PRE, None, cel.phase)?;
        if i >= PRE {
            let rgba = frame.rgba8.expect("requested a frame readback");
            for p in regions.iter_mut().flatten() {
                p.record(&rgba, i - PRE);
            }
        }
    }
    engine.flush_gpu()?;
    let background = check("tile", &regions[0]);
    assert!(background > 38., "indirect lighting lost");
    assert!(check("left", &regions[1]) > background + 20.);
    assert!(check("right", &regions[2]) > background + 20.);
    assert!(check("spot", &regions[3]) > background + 10.);
    Ok(())
}
