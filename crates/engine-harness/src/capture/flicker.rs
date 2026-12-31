//! Both the diagnostic command and the regression gate run this exact sequence.
//! Authored shots advance simulation before the four controls at the first view.
use super::audit::{Audit, Flicker, FrameStats};
use anyhow::{Context, Result, ensure};
use engine_runtime::camera::{jitter, make_camera, prime_view};
use engine_runtime::{
    EngineRuntime, FrameInput,
    scene::{AuditShot, SceneClock, ScenePackage},
};
use std::{collections::HashSet, path::Path};

pub(super) const SAMPLES: u32 = 16;
pub(super) const SAMPLE_FPS: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Case {
    Authored(&'static str),
    HeldNoJitter,
    HeldJitter,
    SteadyJitter,
    SteadyMotion,
}

impl Case {
    pub const CONTROLS: [Self; 4] = [
        Self::HeldNoJitter,
        Self::HeldJitter,
        Self::SteadyJitter,
        Self::SteadyMotion,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Authored(name) => name,
            Self::HeldNoJitter => "held_no_jitter",
            Self::HeldJitter => "held_jitter",
            Self::SteadyJitter => "steady_jitter",
            Self::SteadyMotion => "steady_motion",
        }
    }

    pub fn held(self) -> bool {
        matches!(
            self,
            Self::HeldNoJitter | Self::HeldJitter | Self::SteadyJitter
        )
    }

    pub fn warmup(self) -> u32 {
        if matches!(self, Self::Authored(_)) {
            8
        } else {
            32
        }
    }

    pub(super) fn offset(self, step: u32, [width, height]: [u32; 2]) -> [f32; 2] {
        if let Some(f) = step.checked_sub(self.warmup()) {
            if self != Self::HeldNoJitter {
                return jitter(f, width, height);
            }
        } else if matches!(self, Self::SteadyJitter | Self::SteadyMotion) {
            return jitter(step, width, height);
        }
        [0.; 2]
    }
}

pub(super) struct Measurement {
    pub case: Case,
    pub progress: f32,
    pub first_frame: u64,
    /// Actual simulation end time at the first and last sampled frames, not camera progress.
    pub sample_game_s: [f64; 2],
    pub warmup_jittered: u32,
    pub phases: usize,
    pub frames: Vec<FrameStats>,
    pub flicker: Flicker,
}

/// Each label is both a JSON key and part of four file names. Reject
/// collisions before any artifact can replace evidence from another case.
pub(super) fn validate_shots(shots: &[AuditShot]) -> Result<()> {
    ensure!(!shots.is_empty(), "empty audit tour");
    let mut labels = HashSet::from(Case::CONTROLS.map(|case| case.label().to_owned()));
    for &(name, progress, _) in shots {
        ensure!(
            !name.trim().is_empty()
                && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
                && !name.contains(char::is_control)
                && labels.insert(name.to_lowercase()),
            "invalid or duplicate audit label {name:?}"
        );
        ensure!(
            (0.0..=1.0).contains(&progress),
            "audit shot {name} is outside the tour at {progress}"
        );
    }
    Ok(())
}

/// Save the diagnostic artifacts for arbitrary scenes and render settings.
/// Only capture and I/O failures propagate. No quality thresholds are applied.
pub fn run_flicker_audit(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    size: [u32; 2],
    out_dir: &Path,
) -> Result<()> {
    validate_shots(clock.audit_shots)?;
    collect(engine, clock, scene, size, out_dir, &mut Vec::new())
}

pub(super) fn collect(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    size: [u32; 2],
    out_dir: &Path,
    measurements: &mut Vec<Measurement>,
) -> Result<()> {
    std::fs::create_dir_all(out_dir)?;
    let saved_cycle_seconds = clock.cycle_seconds;
    let saved_sync_streaming = engine.synchronous_streaming;
    let saved_capture_visibility = engine.render_config.capture_visibility;
    let saved_day_cycle = engine.studio.day_cycle_enabled;
    engine.synchronous_streaming = true;
    engine.render_config.capture_visibility = true;
    clock.cycle_seconds = 323.0;
    let shots = clock.audit_shots;
    let controls = shots
        .first()
        .into_iter()
        .flat_map(|&(_, progress, _)| Case::CONTROLS.map(|case| (case, progress, false)));
    let result = shots
        .iter()
        .map(|&(name, t, moving)| (Case::Authored(name), t, moving))
        .chain(controls)
        .try_for_each(|(case, progress, moving_sun)| -> Result<()> {
            engine.studio.day_cycle_enabled = moving_sun;
            let measurement = measure(engine, clock, scene, size, out_dir, case, progress)
                .with_context(|| format!("capturing {} at t={progress}", case.label()))?;
            measurements.push(measurement);
            Ok(())
        });
    clock.cycle_seconds = saved_cycle_seconds;
    engine.synchronous_streaming = saved_sync_streaming;
    engine.render_config.capture_visibility = saved_capture_visibility;
    engine.studio.day_cycle_enabled = saved_day_cycle;
    result
}

fn measure(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    size: [u32; 2],
    out_dir: &Path,
    case: Case,
    progress: f32,
) -> Result<Measurement> {
    let label = case.label();
    let files = super::outputs::Evidence::new(label);
    let view = scene.sample_camera(progress);
    prime_view(&mut engine.world, scene.camera(), view, size)?;
    let input = if case.held() {
        FrameInput::WARMUP
    } else {
        FrameInput::offline(SAMPLE_FPS)?
    };
    let mut audit = Audit::new(
        size,
        engine.reconstruction.input,
        scene.camera().near.max(0.05),
    )?;
    let mut frames = Vec::with_capacity(SAMPLES as usize);
    let mut sample_game_s = [0.; 2];
    let mut warmup_jittered = 0;
    let mut phases = Vec::new();
    let start = engine.frame_time().frame_id + 1;
    for step in 0..case.warmup() + SAMPLES {
        let input = if step == 0 {
            input.with_camera_cut()
        } else {
            input
        };
        let cel = clock.publish_daylight(
            &mut engine.sim.world,
            engine.studio.hour_override,
            engine.studio.day_cycle_enabled,
            input,
        );
        let cam = make_camera(
            scene.camera(),
            view,
            size,
            size,
            &cel,
            case.offset(step, size),
        );
        let phase = cam.jitter_ndc;
        let sample = step.checked_sub(case.warmup());
        let out = engine
            .step_frame(cam, input, sample.is_some(), None, cel.phase)
            .with_context(|| format!("step {step}"))?;
        let Some(f) = sample else {
            warmup_jittered += u32::from(phase != [0.; 2]);
            continue;
        };
        verify_sample_outcome(&out, start, step, f, view, input)?;
        if f == 0 {
            sample_game_s[0] = out.time.game_end_s;
        }
        sample_game_s[1] = out.time.game_end_s;
        if phase != [0.; 2] && !phases.contains(&phase) {
            phases.push(phase);
        }
        if matches!(f, 5 | 10 | 15) {
            print_sample_telemetry(label, f, cel.hour, &out.metrics.gpu_stream);
        }
        let pixels = out.rgba8.as_deref().context("missing audit image")?;
        let visibility = out
            .metrics
            .visibility
            .as_deref()
            .context("missing audit visibility")?;
        frames.push(
            audit
                .add(f, pixels, visibility)
                .with_context(|| format!("sample {f}"))?,
        );
        if let Some((_, name)) = files.samples.iter().find(|(sample, _)| *sample == f) {
            image::save_buffer(
                out_dir.join(name),
                pixels,
                size[0],
                size[1],
                image::ColorType::Rgba8,
            )?;
        }
    }
    Ok(Measurement {
        case,
        progress,
        first_frame: start + u64::from(case.warmup()),
        sample_game_s,
        warmup_jittered,
        phases: phases.len(),
        frames,
        flicker: audit.save(out_dir, label, &files)?,
    })
}

fn verify_sample_outcome(
    out: &engine_runtime::FrameOutcome,
    start: u64,
    step: u32,
    sample: u32,
    view: (glam::DVec3, glam::DVec3),
    input: FrameInput,
) -> Result<()> {
    ensure!(
        out.metrics.fresh_delivery
            && out.metrics.frame_id == start + u64::from(step)
            && out.metrics.frame_id == out.time.frame_id
            && out.time.history_epoch == start,
        "unexpected audit readback at sample {sample}: GPU {}, simulation {}, history {} (expected frame {}, history {start})",
        out.metrics.frame_id,
        out.time.frame_id,
        out.time.history_epoch,
        start + u64::from(step)
    );
    ensure!(
        out.rendered_view == view && out.time.input.game_s() == input.game_s(),
        "camera or simulation step changed at sample {sample}"
    );
    Ok(())
}

fn print_sample_telemetry(
    label: &str,
    sample: u32,
    hour: f32,
    gs: &engine_runtime::GpuStreamStats,
) {
    let cands_est = gs.tri_clusters_pass1 + gs.tri_clusters_hiz_culled + gs.voxel_clusters_visible;
    println!(
        "[{label}] f={sample:2} | hour={hour:.4} | VSM req={} hit={} dirty={} pool={} | BVH={} Grp={} Cand~={} SWBr={} HWBr={} ShBr={}",
        gs.vsm_pages_requested,
        gs.vsm_cache_hits,
        gs.vsm_dirty_updates,
        gs.vsm_pool_used,
        gs.bvh_nodes_visited,
        gs.dag_groups_selected,
        cands_est,
        gs.soft_bricks_rendered,
        gs.voxel_bricks_rendered,
        gs.shadow_bricks,
    );
}
