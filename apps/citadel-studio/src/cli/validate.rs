use super::{AntiAliasing, Mode, Options, ParseFlags};
use anyhow::{Result, ensure};
use engine_harness::benchmark::QueueCheck;
use engine_harness::capture::VideoTiming;
use engine_render_api::ShadowMode;
use engine_render_api::reconstruction::{
    ReconstructionMode as Resolve, ReconstructionQuality as Quality,
};
use engine_runtime::GpuProfileMode;
use std::collections::HashSet;
use std::path::PathBuf;

impl Options {
    pub(super) fn validate_and_finalize(&mut self, flags: ParseFlags) -> Result<()> {
        let non_runtime = matches!(self.mode, Mode::CookCells(_) | Mode::Bake | Mode::List);
        ensure!(
            self.benchmark.check_queues != Some(QueueCheck::Vsm)
                || self.render.shadow == ShadowMode::Vsm,
            "--check-queues vsm requires --shadows vsm"
        );
        ensure!(
            !(flags.shadow_limit_set && self.render.shadow == ShadowMode::Mega),
            "--shadow-job-limit only applies to VSM"
        );
        ensure!(
            self.trace_stride
                .is_none_or(|stride| stride > 0 && self.trace.is_some()),
            "--trace-stride requires --trace and a positive stride"
        );
        ensure!(
            self.trace.is_none() || !non_runtime,
            "--trace requires a runtime mode"
        );
        ensure!(
            !self.validation || !non_runtime,
            "resource validation requires a runtime mode"
        );
        ensure!(
            self.positions.is_empty() || matches!(self.mode, Mode::Shots(_)),
            "--at requires --shots"
        );
        ensure!(
            (self.hour.is_none() && self.camera.is_none()) || !non_runtime,
            "--hour and --camera require a runtime mode"
        );
        ensure!(
            self.positions.iter().all(|t| (0.0..=1.0).contains(t))
                && self.hour.is_none_or(|h| (0.0..=24.0).contains(&h)),
            "shot outside tour or clock range"
        );
        self.validate_distinct_outputs()?;
        let [w, h] = self.size;
        ensure!(
            w >= 16 && h >= 16 && w.checked_mul(h).and_then(|p| p.checked_mul(4)).is_some(),
            "invalid viewport size {w}x{h} (minimum 16x16)"
        );
        if let Some(n) = self.graph_frame {
            ensure!(
                n > 0 && matches!(self.mode, Mode::Graphs(_)),
                "--graph-frame needs a positive frame number and --system-graphs"
            );
        }
        ensure!(
            !matches!(self.mode, Mode::Benchmark(0)),
            "benchmark frame count must be positive"
        );
        ensure!(
            self.stream_report.is_none()
                || matches!(self.mode, Mode::Benchmark(_) | Mode::Record(_)),
            "--stream-report requires --benchmark or --record-video"
        );
        ensure!(
            !(flags.benchmark_flags || self.benchmark.profile.is_some())
                || matches!(self.mode, Mode::Benchmark(_)),
            "profiling, queue limits and geometry tuning require --benchmark"
        );
        ensure!(
            self.benchmark.profile_mode == GpuProfileMode::Isolated
                || self.benchmark.profile.is_some(),
            "--gpu-overlap requires --gpu-profile"
        );
        ensure!(
            !(flags.video_flags || self.keyframes.is_some())
                || matches!(self.mode, Mode::Record(_)),
            "video options require --record-video"
        );
        ensure!(
            (self.ui.auto_close_after_frames.is_none() && self.ui.initial_tab.is_none())
                || matches!(self.mode, Mode::Interactive),
            "--ui-frames and --ui-tab require interactive mode"
        );
        if matches!(self.mode, Mode::Record(_)) {
            let VideoTiming { fps, seconds } = self.timing;
            engine_harness::video::validate_format(w, h, fps)?;
            ensure!(
                seconds > 0.0 && (seconds as f64 * fps as f64) <= u32::MAX as f64,
                "invalid video duration"
            );
        }
        self.finalize_reconstruction(flags)
    }

    fn validate_distinct_outputs(&self) -> Result<()> {
        let mut outputs = HashSet::new();
        let video = if let Mode::Record(path) = &self.mode {
            Some(path)
        } else {
            None
        };
        for path in [
            self.benchmark.profile.as_ref(),
            self.benchmark.memory_report.as_ref(),
            self.stream_report.as_ref(),
            self.trace.as_ref(),
            self.resource_report.as_ref(),
            video,
        ]
        .into_iter()
        .flatten()
        {
            let path = path.canonicalize().or_else(|_| std::path::absolute(path))?;
            let path = if cfg!(windows) {
                PathBuf::from(path.as_os_str().to_ascii_lowercase())
            } else {
                path
            };
            ensure!(
                outputs.insert(path),
                "diagnostic and video files require separate output paths"
            );
        }
        Ok(())
    }

    fn finalize_reconstruction(&mut self, flags: ParseFlags) -> Result<()> {
        ensure!(
            !(flags.aa == Some(AntiAliasing::Taa) && (flags.rr || flags.scaling.is_some())),
            "explicit TAA cannot be combined with ray reconstruction or DLSS quality"
        );
        ensure!(
            !(flags.aa == Some(AntiAliasing::Dlaa) && flags.scaling.is_some()),
            "DLAA uses native resolution, omit --dlss-quality"
        );
        let r = &mut self.render.reconstruction;
        let upscale = flags.aa == Some(AntiAliasing::Dlss) || flags.scaling.is_some();
        r.quality = if upscale {
            flags.scaling.unwrap_or(Quality::Quality)
        } else {
            Quality::Native
        };
        r.mode = if flags.rr {
            Resolve::RayReconstruction
        } else if upscale || flags.aa == Some(AntiAliasing::Dlaa) {
            Resolve::SuperResolution
        } else {
            Resolve::Native
        };
        Ok(())
    }
}
