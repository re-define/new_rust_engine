//! Acceptance criteria for registered native-TAA reference tours. Dynamic shots
//! establish the authored scene state and remain separate from frozen controls.
use super::audit::DEPTH_ROUNDING_ULPS;
use super::flicker::{Case, Measurement, SAMPLE_FPS, SAMPLES, collect, validate_shots};
use anyhow::{Context, Result, ensure};
use engine_render_api::TAA_JITTER_PHASES;
use engine_runtime::{
    EngineRuntime,
    scene::{AuditShot, SceneClock, ScenePackage},
    telemetry::DebugViewId,
};
use serde_json::{Value, json};
use std::{fs::File, io::Write, path::Path};

#[cfg(test)]
mod tests;

const SIZE: [u32; 2] = [1280, 720];
const MOVING_MEAN: [f64; 2] = [10., 245.];
const MOVING_CONTRAST: [f64; 2] = [15., 128.];
const MIN_GEOMETRY: f64 = 0.10;
const DEPTH_CHANGE_BOUNDARY: f64 = 0.01;
const MIN_MOTION_DELTA: f64 = 0.25;
const MIN_MOTION_TO_JITTER: f64 = 2.;
const MAX_JITTER_CHANGES: usize = 4;

/// Supplied by the application, independently of the authored camera track.
/// Keep the shot sequence pinned so changing a tour cannot silently redefine its baseline.
#[derive(Clone, Copy)]
pub struct QualityProfile {
    pub builder: &'static str,
    pub shots: &'static [AuditShot],
    pub mean: [f64; 2],
    pub contrast: [f64; 2],
}

impl QualityProfile {
    fn for_tour(profiles: &[Self], builder: &str, shots: &[AuditShot]) -> Result<Self> {
        let mut options = profiles.iter().filter(|p| p.builder == builder);
        let profile = options
            .next()
            .with_context(|| format!("no quality reference for {builder}"))?;
        ensure!(
            options.next().is_none(),
            "duplicate quality reference for {builder}"
        );
        ensure!(
            profile.shots == shots,
            "unexpected audit tour for {builder}: {shots:?}"
        );
        validate_shots(shots)?;
        for [min, max] in [profile.mean, profile.contrast] {
            ensure!(
                min.is_finite() && max.is_finite() && 0. <= min && min < max && max <= 255.,
                "invalid quality limits for {builder}"
            );
        }
        Ok(*profile)
    }

    fn check(&self, m: &Measurement) -> Result<()> {
        let case = m.case;
        ensure!(
            m.frames.len() == SAMPLES as usize,
            "expected {SAMPLES} readbacks, got {}",
            m.frames.len()
        );
        let [first, last] = m.sample_game_s;
        let elapsed = if case.held() {
            0.
        } else {
            f64::from(SAMPLES - 1) / f64::from(SAMPLE_FPS)
        };
        ensure!(
            first >= 0. && (last - first - elapsed).abs() < 1e-6,
            "unexpected game clock {first}..{last} s across samples, expected {elapsed} s"
        );
        let fixed = case == Case::HeldNoJitter;
        let steady = matches!(case, Case::SteadyJitter | Case::SteadyMotion);
        let expected_warm = if steady { 32 } else { 0 };
        let expected_phases = if fixed { 0 } else { TAA_JITTER_PHASES as usize };
        ensure!(
            m.warmup_jittered == expected_warm && m.phases == expected_phases,
            "expected {expected_warm} jittered warmup frames and {expected_phases} distinct sample offsets, got {} and {}",
            m.warmup_jittered,
            m.phases
        );
        // Dynamic shots include dark interiors, bright sky and weather.
        // Only the frozen controls share the reference exposure and contrast.
        let [low, high] = if case.held() { self.mean } else { MOVING_MEAN };
        let [min, max] = if case.held() {
            self.contrast
        } else {
            MOVING_CONTRAST
        };
        for (f, stats) in m.frames.iter().enumerate() {
            ensure!(
                (low..=high).contains(&stats.mean),
                "sample {f} mean luma {:.2} outside [{low}, {high}]",
                stats.mean
            );
            ensure!(
                (min..=max).contains(&stats.contrast),
                "sample {f} luma standard deviation {:.2} outside [{min}, {max}]",
                stats.contrast
            );
            ensure!(
                stats.geometry_fraction >= MIN_GEOMETRY,
                "sample {f} geometry fraction {:.4} below {MIN_GEOMETRY}",
                stats.geometry_fraction
            );
            // A rotating CPU sequence alone cannot prove the projection changed.
            // Check actual reverse-Z readbacks without using transient draw IDs.
            if case.held() && f > 0 {
                ensure!(
                    (stats.depth_change_fraction < DEPTH_CHANGE_BOUNDARY) == fixed,
                    "sample {f} changed reverse-Z fraction {:.4}, expected {} {DEPTH_CHANGE_BOUNDARY} for this projection",
                    stats.depth_change_fraction,
                    if fixed { "<" } else { ">=" }
                );
                ensure!(
                    fixed || stats.mean_delta > 0.,
                    "sample {f} repeated the previous color frame despite jitter"
                );
            }
        }
        if case.held() {
            let max_changes = if fixed { 0 } else { MAX_JITTER_CHANGES };
            let flicker = &m.flicker;
            ensure!(
                flicker.severe == 0 && flicker.changes <= max_changes,
                "{} pixels >8 (limit {max_changes}), {} >22 (limit 0), peak {:.2}/255 at {:?} ending at sample {}",
                flicker.changes,
                flicker.severe,
                flicker.peak,
                flicker.peak_pixel,
                flicker.peak_end
            );
        }
        Ok(())
    }
}

// At the market, jitter alone can exceed 0.25. Compare matching phases in
// the same run so one flash cannot stand in for sustained motion either.
fn check_motion(steady: &Measurement, motion: &Measurement) -> Result<()> {
    for (f, (held, moving)) in steady.frames.iter().zip(&motion.frames).enumerate().skip(1) {
        let minimum = MIN_MOTION_DELTA.max(MIN_MOTION_TO_JITTER * held.mean_delta);
        ensure!(
            moving.mean_delta >= minimum,
            "sample {f} appears frozen, mean absolute change {:.3} < {minimum:.3} (jitter alone {:.3})",
            moving.mean_delta,
            held.mean_delta
        );
    }
    Ok(())
}

fn mean_delta(m: &Measurement) -> f64 {
    m.frames.iter().skip(1).map(|s| s.mean_delta).sum::<f64>()
        / m.frames.len().saturating_sub(1).max(1) as f64
}

fn evidence(m: &Measurement) -> Value {
    let label = m.case.label();
    let flicker = &m.flicker;
    let frames: Vec<_> = m
        .frames
        .iter()
        .enumerate()
        .map(|(f, stats)| {
            json!({
                "sample": f,
                "mean_luma": stats.mean,
                "luma_stddev": stats.contrast,
                "geometry_fraction": stats.geometry_fraction,
                "depth_bit_change_fraction": stats.depth_bit_change_fraction,
                "depth_change_fraction": stats.depth_change_fraction,
                "mean_abs_delta": stats.mean_delta,
            })
        })
        .collect();
    json!({
        "progress": m.progress,
        "frozen": m.case.held(),
        "warmup": m.case.warmup(),
        "warmup_jittered": m.warmup_jittered,
        "jitter_phases": m.phases,
        "first_frame_id": m.first_frame,
        "sample_game_s": m.sample_game_s,
        "frames": frames.len(),
        "per_frame": frames,
        "mean_abs_delta": mean_delta(m),
        "peak": flicker.peak,
        "peak_pixel": (flicker.peak > 0.).then_some(flicker.peak_pixel),
        "peak_end_sample": (flicker.peak > 0.).then_some(flicker.peak_end),
        "over_8": flicker.changes,
        "over_22": flicker.severe,
        "over_22_geometry_changes": flicker.crossed,
        "evidence": super::outputs::Evidence::new(label).names(),
    })
}

fn validate_run(engine: &EngineRuntime, size: [u32; 2]) -> Result<()> {
    ensure!(
        size == SIZE && engine.reconstruction.input == SIZE && engine.reconstruction.output == SIZE,
        "quality gate requires native 1280x720, got {size:?}, reconstruction {:?} -> {:?}",
        engine.reconstruction.input,
        engine.reconstruction.output
    );
    ensure!(
        engine.render_config.enable_taa
            && engine.reconstruction.name().is_none()
            && engine.render_config.debug_view == DebugViewId::LIT
            && !engine.studio.hud.visible
            && !engine.studio.use_scene_camera
            && engine.studio.hour_override.is_none()
            && engine.frame_time().frame_id == 0,
        "quality gate requires a fresh scene, authored clock and camera, native TAA, lit view and no HUD"
    );
    Ok(())
}

fn check_sequence(
    profile: &QualityProfile,
    measurements: &[Measurement],
    failures: &mut Vec<String>,
) {
    let shots = profile.shots;
    let expected = shots
        .iter()
        .map(|s| (Case::Authored(s.0), s.1))
        .chain(Case::CONTROLS.map(|case| (case, shots[0].1)));
    if !measurements
        .iter()
        .map(|m| (m.case, m.progress))
        .eq(expected)
    {
        failures
            .push("incomplete audit sequence or unexpected case, order or camera position".into());
    }
    for m in measurements {
        if let Err(err) = profile.check(m) {
            failures.push(format!("{}: {err}", m.case.label()));
        }
    }
    if let [.., steady, motion] = measurements
        && (steady.case, motion.case) == (Case::SteadyJitter, Case::SteadyMotion)
        && let Err(err) = check_motion(steady, motion)
    {
        failures.push(format!("{}: {err}", motion.case.label()));
    }
}

/// Run the same route as [super::run_flicker_audit] and fail on missing
/// evidence or a quality regression. Finish writing evidence before returning
/// threshold failures so the local report can explain a rejected push.
pub fn run_quality_gate(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    size: [u32; 2],
    out_dir: &Path,
    profiles: &[QualityProfile],
) -> Result<()> {
    std::fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    let path = out_dir.join(super::outputs::REPORT);
    // An interrupted rerun must not leave the previous run's passing report.
    let mut file = File::create(&path).with_context(|| format!("creating {}", path.display()))?;
    let builder = scene.builder_name();
    let mut measurements = Vec::new();
    let mut failures = Vec::new();
    let mut limits = Value::Null;
    match QualityProfile::for_tour(profiles, builder, clock.audit_shots) {
        Ok(profile) => {
            limits = json!({
                "samples": SAMPLES, "jitter_phases": TAA_JITTER_PHASES,
                "frozen_mean_luma": profile.mean, "frozen_luma_stddev": profile.contrast,
                "moving_mean_luma": MOVING_MEAN, "moving_luma_stddev": MOVING_CONTRAST,
                "fixed_max_over_8": 0, "jitter_max_over_8": MAX_JITTER_CHANGES,
                "frozen_max_over_22": 0, "min_geometry_fraction": MIN_GEOMETRY,
                "depth_rounding_ulps": DEPTH_ROUNDING_ULPS,
                "depth_change_boundary": DEPTH_CHANGE_BOUNDARY,
                "min_motion_mean_abs_delta": MIN_MOTION_DELTA,
                "min_motion_to_jitter_ratio": MIN_MOTION_TO_JITTER,
            });
            let result = validate_run(engine, size)
                .and_then(|()| collect(engine, clock, scene, size, out_dir, &mut measurements))
                .and_then(|()| engine.flush_gpu());
            if let Err(err) = result {
                failures.push(format!("{err:#}"));
            }
            check_sequence(&profile, &measurements, &mut failures);
        }
        Err(err) => failures.push(format!("{err:#}")),
    }
    let cases: serde_json::Map<_, _> = measurements
        .iter()
        .map(|m| (m.case.label().to_owned(), evidence(m)))
        .collect();
    let report = json!({
        "passed": failures.is_empty(),
        "scene": builder,
        "device": engine.render_thread.device_name,
        "size": size,
        "limits": limits,
        "cases": cases,
        "failures": failures,
    });
    file.write_all(&serde_json::to_vec_pretty(&report)?)
        .with_context(|| format!("writing {}", path.display()))?;
    ensure!(
        failures.is_empty(),
        "{builder} quality gate FAILED ({}): {}",
        path.display(),
        failures.join(" | ")
    );
    println!("{builder} quality gate PASSED ({})", path.display());
    Ok(())
}
