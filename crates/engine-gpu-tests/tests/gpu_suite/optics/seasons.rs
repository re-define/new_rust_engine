//! Camera marks in a tour do not advance the season clock. Hold one view and
//! drive the actual scene systems through a complete loop, including recovery.
use super::{
    FrameInput, Result, finish_fixture, jitter, make_camera, packages, readback_pixels, settle_view,
};
use engine_assets::GpuWorldSurfaceParams;

const SIZE: [u32; 2] = [640, 360];
const FPS: u32 = 24;

// Foreground grass and footpath below the bell. Exclude the sky, canopy and signs.
fn ground_rgb(rgba: &[u8]) -> [f32; 3] {
    let [width, height] = SIZE.map(|v| v as usize);
    let mut rgb = [0u32; 3];
    let mut count = 0;
    for row in rgba
        .as_chunks::<4>()
        .0
        .chunks_exact(width)
        .skip(height * 4 / 5)
    {
        for pixel in &row[width / 4..3 * width / 4] {
            for (sum, &value) in rgb.iter_mut().zip(pixel) {
                *sum += u32::from(value);
            }
            count += 1;
        }
    }
    rgb.map(|sum| sum as f32 / count as f32)
}

#[test]
#[ignore = "requires Vulkan and Meadow assets"]
fn meadow_ground_follows_seasons_and_returns_to_summer() -> Result<()> {
    let scene = packages::meadow()?;
    let run = packages::StudioRun {
        size: SIZE,
        npcs: scene.default_npcs(),
        hour: Some(13.5),
        validation: engine_runtime::ResourceValidation::capture(),
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    let view = scene.sample_camera(0.06);
    let (_, converged, warm) = settle_view(&mut engine, &mut clock, &scene, view, SIZE, true)?;
    assert!(converged && warm.time.game_end_s == 0.);
    let input = FrameInput::offline(FPS)?;
    let frames = [FPS, 146, 8 * FPS, 12 * FPS, 14 * FPS, 19 * FPS];
    let mut stages = [([0.; 2], [0.; 3]); 6];
    let mut ramps = [0; 2];
    for tick in 1..=19 * FPS {
        let cel = clock.publish_daylight(&mut engine.world, run.hour, false, input);
        let cam = make_camera(
            scene.camera(),
            view,
            SIZE,
            SIZE,
            &cel,
            jitter(tick - 1, SIZE[0], SIZE[1]),
        );
        let sample = frames.iter().position(|&frame| frame == tick);
        let out = engine.step_frame(cam, input, sample.is_some(), None, cel.phase)?;
        let surface = engine
            .world
            .resource::<GpuWorldSurfaceParams>()
            .expect("Meadow surface");
        let weights = [surface.palette_weight, surface.coat_altitude[2]];
        for (n, weight) in ramps.iter_mut().zip(weights) {
            if weight > 0. && weight < 1. {
                *n += 1;
            }
        }
        if let Some(index) = sample {
            assert!((out.time.game_end_s - f64::from(tick) / f64::from(FPS)).abs() < 1e-6);
            assert_eq!(out.rendered_view, view);
            let color = ground_rgb(readback_pixels(&out, SIZE));
            stages[index] = (weights, color);
        }
    }
    finish_fixture(engine, run.validation)?;
    println!("Meadow ground: {stages:?}, intermediate samples {ramps:?}");
    assert!(
        ramps.iter().all(|&n| n >= 24),
        "missing seasonal transition {ramps:?}"
    );
    let [summer, turning, autumn, snowing, winter, again] = stages.map(|s| s.1);
    assert_eq!(stages[0].0, [0., 0.]);
    assert_eq!(stages[2].0, [1., 0.]);
    assert_eq!(stages[4].0, [1., 1.]);
    assert_eq!(stages[5].0, [0., 0.]);
    let warmth = |[r, g, _]: [f32; 3]| r - g;
    assert!(
        warmth(summer) < -12. && warmth(autumn) > 12.,
        "foliage colors {stages:?}"
    );
    assert!(
        warmth(turning) > warmth(summer) + 5. && warmth(turning) < warmth(autumn) - 5.,
        "abrupt autumn {stages:?}"
    );
    assert!(winter[2] > autumn[2] + 70., "missing snow {stages:?}");
    assert!(
        snowing[2] > autumn[2] + 5. && snowing[2] < winter[2] - 5.,
        "abrupt snowfall {stages:?}"
    );
    for (a, b) in summer.into_iter().zip(again) {
        assert!((a - b).abs() < 12., "summer did not recover {stages:?}");
    }
    Ok(())
}
