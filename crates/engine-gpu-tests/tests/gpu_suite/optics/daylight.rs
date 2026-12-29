//! Verify the final directional shadow on authored receivers. Queue and page
//! counters alone cannot detect a disconnected resolve or lighting consumer.
use super::{RenderOptions, Result, ShadowMode, packages, settle_view};
use anyhow::Context;
use engine_harness::capture::luma;
use engine_render_api::{CloudMode, LocalShadows};
use std::ops::Range;

const EXTENT: [u32; 2] = [1280, 720];

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_daylight_vsm_shades_the_market_and_recovers() -> Result<()> {
    let scene = packages::afterlight()?;
    let view = scene.sample_camera(0.);
    let run = packages::StudioRun {
        size: EXTENT,
        npcs: scene.default_npcs(),
        hour: Some(13.5),
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            // ShadowMode::Off also disables point/spot shadows. Isolate the
            // directional light by excluding those in both configurations.
            local_shadows: LocalShadows::Off,
            ..Default::default()
        },
        validation: engine_runtime::ResourceValidation::capture(),
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    // Afterlight installs its own clouds during scene construction.
    engine.render_config.options.clouds = CloudMode::Clear;
    let mut draw = |mode| -> Result<Vec<u8>> {
        engine.render_config.options.shadow = mode;
        let (frames, converged, out) =
            settle_view(&mut engine, &mut clock, &scene, view, EXTENT, true)?;
        assert!(converged, "{mode:?} failed to settle after {frames} frames");
        assert_eq!(out.rendered_view, view);
        assert_eq!(out.time.frame_id, out.metrics.frame_id);
        assert_eq!(out.time.game_end_s, 0.);
        if mode == ShadowMode::Vsm {
            let stats = out.metrics.gpu_stream;
            assert!(stats.vsm_cache_hits > 0, "no VSM page reuse after settling");
            assert_eq!(stats.shadow_jobs_dropped, [0; 4]);
        }
        let rgba = out.rgba8.context("missing Afterlight market readback")?;
        assert_eq!(rgba.len(), (EXTENT[0] * EXTENT[1] * 4) as usize);
        Ok(rgba)
    };
    let before = draw(ShadowMode::Vsm)?;
    let off = draw(ShadowMode::Off)?;
    let after = draw(ShadowMode::Vsm)?;
    engine.flush_gpu()?;
    drop(engine);
    run.validation.finish()?;

    let images = [before.as_slice(), off.as_slice(), after.as_slice()];
    let palm = compare(images, "right palm canopy", 1088..1280, 0..192);
    let curb = compare(images, "right curb and pavement", 1024..1280, 480..640);
    let road = compare(images, "sunlit foreground", 384..896, 608..720);
    assert!(palm.coverage > 0.60, "missing palm shadows: {palm:?}");
    assert!(curb.coverage > 0.30, "missing curb shadows: {curb:?}");
    // A global darkening could also satisfy both coverage tests.
    assert!(road.change < 3., "unshadowed road changed: {road:?}");
    Ok(())
}

#[derive(Debug)]
struct Difference {
    coverage: f64,
    change: f64,
}

fn compare(images: [&[u8]; 3], name: &str, xs: Range<usize>, ys: Range<usize>) -> Difference {
    let count = (xs.len() * ys.len()) as f64;
    let mut means = [0.; 3];
    let mut covered = 0usize;
    let mut change = 0.;
    let mut recovery = 0.;
    for y in ys {
        for x in xs.clone() {
            let i = (y * EXTENT[0] as usize + x) * 4;
            let levels = images.map(|rgba| luma(&rgba[i..]));
            for (sum, level) in means.iter_mut().zip(levels) {
                *sum += level / count;
            }
            let [before, off, after] = levels;
            // Both VSM images must shade the same pixels. Use signed change
            // so a brighter, noisy or shifted patch cannot count as a shadow.
            covered += usize::from(off - before.max(after) > 16.);
            change += (off - before).abs().max((off - after).abs());
            recovery += (before - after).abs();
        }
    }
    let result = Difference {
        coverage: covered as f64 / count,
        change: change / count,
    };
    let recovery = recovery / count;
    eprintln!("{name}: VSM/off/VSM luma {means:.2?}, restored MAE {recovery:.2}, {result:?}");
    assert!(
        means.iter().all(|v| (10.0..245.0).contains(v)),
        "{name} blank: {means:?}"
    );
    assert!(recovery < 3., "{name} failed to recover: MAE {recovery}");
    result
}
