use anyhow::{Context, Result, bail, ensure};
use engine_render_api::reconstruction::{
    ReconstructionMode as Resolve, ReconstructionQuality as Quality,
};
use engine_render_api::{
    CloudMode, DenoiseMode, DirectMode, GeometryTuning, IndirectMode, LightSamples, LocalShadows,
    ParticleMode, PcgMode, RadianceMode, RayAccelBackend, RayWind, RdgDebugConfig, ReflectionCache,
    RenderOptions, SecondaryRays, ShadowMode, SurfaceMode,
};
use engine_runtime::{GpuProfileMode, telemetry::DebugViewId};
use std::{path::PathBuf, str::FromStr};

pub(super) const HELP: &str =
    "citadel-studio [--scene <name|folder|scene.json>] [--assets <dir>] [--npcs <count>]
  [--camera <path.json>]                   replace the camera track for this run
  [--width <pixels>] [--height <pixels>]    default 1280x720
  [--clouds scene|clear|overcast]
  [--exposure auto|fixed <gain-ev>|physical <f-number> <seconds> <iso>]
  [--hour <0..24>]                       lock the sky clock in runtime modes
  [--shadows auto|mega|vsm|off] [--local-shadows auto|mega|contact|off] [--rays auto|mega|hardware|screen]
  [--direct mega|mega-full|clustered] [--light-samples 1|2|4] [--gi gi12|irradiance|ibl] [--denoise temporal|off|rr]
  [--aa taa|dlaa|dlss] [--dlss-quality quality|balanced|performance|ultra-performance] [--ray-wind near|static] [--ray-backend auto|khr-tlas|khr] [--radiance-cache auto|world|directional|off] [--reflection-cache shared|request|off] [--reflections hybrid|screen|off] [--transmission hybrid|screen|off]
  [--reflection-resampling on|off]        experimental specular path reuse
  [--particles fireflies|snow|off] [--pcg scatter|grid|off]
  [--hud] [--debug-view lit|clusters|clod|voxels|visbuf|normals|roughness|motion]
  [--validate-resources] [--resource-report <json>]   lifetime checks, optional inventory
  [--rdg-clobber] [--rdg-extend-lifetimes] [--rdg-no-async] [--rdg-no-parallel] [--rdg-no-transfer] [--rdg-no-merge]
  [--trace <trace.json> [--trace-stride <n>]]    CPU, IO and GPU (queue-relative)
  --list-scenes
  --cook-cells <new directory>             export a binary scene package
  --bake-dags                              all scenes unless --scene is set
  --benchmark <frames> [--gpu-profile <csv> [--gpu-overlap]] [--shadow-job-limit <count>]
    [--check-queues standard|vsm]           fail on overflow, dropped work or missing VSM coverage
    [--stream-report <csv>]               track changes in the view, adds CPU work
    [--gpu-memory-report <csv>] [--gpu-budget-mib <MiB>]  diagnostic only
    [--dag-hiz all|none|instance|node|cluster] [--dag-flat] [--dag-expand <0..32768>]
    [--sw-triangle-px <0..64>] [--sw-brick-px <0..14>] [--raster-audit]
  --system-graphs <dir> [--graph-frame <n>]    World, render, GPU and RHI, default frame 12
  --shots <dir> [--at <0..1>]...                       warm up and save PNG stills
  --flicker-audit <dir>
  --quality-gate <dir>                     fixed afterlight or meadow tour, includes resource validation
  --record-video <out.mp4> [--keyframes-dir <dir>] [--fps <rate>] [--seconds <duration>]
    [--stream-report <csv>]               match zero-based video frames to coverage and brightness
  [--ui-frames <n>] [--ui-tab assets|chunks|controls|environment|gpu|timeline]
Without a mode the viewport and console open. Enter help for panels and controls.";

pub(super) enum Mode {
    Interactive,
    Help,
    List,
    Bake,
    CookCells(PathBuf),
    Benchmark(u32),
    Audit(PathBuf),
    QualityGate(PathBuf),
    Shots(PathBuf),
    Graphs(PathBuf),
    Record(PathBuf),
}
pub(super) use engine_harness::benchmark::{BenchmarkOptions, QueueCheck};
pub(super) use engine_harness::capture::VideoTiming as Timing;

pub(super) struct Options {
    pub mode: Mode,
    pub scene: Option<String>,
    pub assets: Option<PathBuf>,
    pub camera: Option<PathBuf>,
    pub render: RenderOptions,
    pub debug_view: DebugViewId,
    pub hud: bool,
    pub overrides: crate::packages::EffectOverrides,
    pub rdg: RdgDebugConfig,
    pub ui: crate::packages::UiLaunchConfig,
    pub npcs: Option<usize>,
    pub size: [u32; 2],
    pub validation: bool,
    pub stream_report: Option<PathBuf>,
    pub resource_report: Option<PathBuf>,
    pub trace: Option<PathBuf>,
    pub trace_stride: Option<u32>,
    pub graph_frame: Option<u32>,
    pub benchmark: BenchmarkOptions,
    pub keyframes: Option<PathBuf>,
    pub positions: Vec<f32>,
    pub hour: Option<f32>,
    pub timing: Timing,
}

fn value<T: FromStr>(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<T> {
    let raw = args
        .next()
        .filter(|s| !s.is_empty() && !s.starts_with("--"))
        .with_context(|| format!("missing value for {flag}"))?;
    raw.parse()
        .map_err(|_| anyhow::anyhow!("invalid value for {flag}: {raw}"))
}

fn enum_arg<T: Copy>(
    args: &mut impl Iterator<Item = String>,
    flag: &str,
    choices: &[(&str, T)],
) -> Result<T> {
    let raw = value::<String>(args, flag)?;
    if let Some(&(_, variant)) = choices.iter().find(|&&(name, _)| name == raw) {
        return Ok(variant);
    }
    let expected = choices
        .iter()
        .map(|&(name, _)| name)
        .collect::<Vec<_>>()
        .join("|");
    bail!("{flag} expects {expected}");
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AntiAliasing {
    Taa,
    Dlaa,
    Dlss,
}

#[derive(Default)]
struct ParseFlags {
    aa: Option<AntiAliasing>,
    scaling: Option<Quality>,
    rr: bool,
    video_flags: bool,
    shadow_limit_set: bool,
    benchmark_flags: bool,
}

impl Options {
    pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut flags = ParseFlags::default();
        let mut mode = None;
        let mut tour_override = None;
        let mut opts = Self {
            mode: Mode::Interactive,
            scene: None,
            assets: None,
            camera: None,
            render: Default::default(),
            debug_view: DebugViewId::LIT,
            hud: false,
            overrides: Default::default(),
            rdg: RdgDebugConfig::default(),
            ui: crate::packages::UiLaunchConfig::default(),
            npcs: None,
            size: [1280, 720],
            validation: false,
            stream_report: None,
            resource_report: None,
            trace: None,
            trace_stride: None,
            graph_frame: None,
            benchmark: BenchmarkOptions::default(),
            keyframes: None,
            positions: Vec::new(),
            hour: None,
            timing: Timing {
                fps: 30,
                seconds: 30.0,
            },
        };
        while let Some(flag) = args.next() {
            let next = match flag.as_str() {
                "--help" | "-h" => {
                    opts.mode = Mode::Help;
                    return Ok(opts);
                }
                "--list-scenes" => Mode::List,
                "--bake-dags" => Mode::Bake,
                "--cook-cells" => Mode::CookCells(value(&mut args, &flag)?),
                "--benchmark" => Mode::Benchmark(value(&mut args, &flag)?),
                "--system-graphs" => Mode::Graphs(value(&mut args, &flag)?),
                "--shots" => Mode::Shots(value(&mut args, &flag)?),
                "--flicker-audit" => Mode::Audit(value(&mut args, &flag)?),
                "--quality-gate" => Mode::QualityGate(value(&mut args, &flag)?),
                "--record-video" => Mode::Record(value(&mut args, &flag)?),
                _ => {
                    opts.parse_flag(&flag, &mut args, &mut flags)?;
                    if !matches!(flag.as_str(), "--scene" | "--validate-resources") {
                        tour_override.get_or_insert(flag);
                    }
                    continue;
                }
            };
            ensure!(mode.replace(next).is_none(), "choose one mode, see --help");
        }
        opts.mode = mode.unwrap_or(Mode::Interactive);
        if matches!(opts.mode, Mode::QualityGate(_)) {
            if let Some(flag) = tour_override {
                bail!(
                    "--quality-gate uses a fixed reference tour, remove {flag} or use --flicker-audit"
                );
            }
            ensure!(
                matches!(opts.scene.as_deref(), None | Some("afterlight" | "meadow")),
                "--quality-gate supports only --scene afterlight or --scene meadow"
            );
            opts.validation = true;
        }
        opts.validate_and_finalize(flags)?;
        Ok(opts)
    }

    fn parse_flag(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
        flags: &mut ParseFlags,
    ) -> Result<()> {
        let r = &mut self.render;
        match flag {
            "--clouds" => {
                r.clouds = enum_arg(
                    args,
                    flag,
                    &[
                        ("scene", CloudMode::Scene),
                        ("clear", CloudMode::Clear),
                        ("overcast", CloudMode::Overcast),
                    ],
                )?;
                self.overrides.clouds = Some(r.clouds);
            }
            "--exposure" => {
                use engine_render_api::CameraExposure;
                r.exposure = match value::<String>(args, flag)?.as_str() {
                    "auto" => CameraExposure::Auto,
                    "fixed" => CameraExposure::Fixed {
                        gain_ev: value(args, flag)?,
                    },
                    "physical" => CameraExposure::Physical {
                        aperture: value(args, flag)?,
                        shutter_s: value(args, flag)?,
                        iso: value(args, flag)?,
                    },
                    _ => bail!(
                        "--exposure expects auto, fixed <gain-ev> or physical <f-number> <seconds> <iso>"
                    ),
                };
                r.exposure.gain_ev(0.)?;
            }
            "--rays" => {
                r.rays = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", SecondaryRays::Auto),
                        ("mega", SecondaryRays::Mega),
                        ("hardware", SecondaryRays::Hardware),
                        ("screen", SecondaryRays::Screen),
                    ],
                )?;
            }
            "--local-shadows" => {
                r.local_shadows = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", LocalShadows::Auto),
                        ("mega", LocalShadows::Mega),
                        ("contact", LocalShadows::Contact),
                        ("off", LocalShadows::Off),
                    ],
                )?;
            }
            "--shadows" => {
                r.shadow = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", ShadowMode::Auto),
                        ("mega", ShadowMode::Mega),
                        ("vsm", ShadowMode::Vsm),
                        ("off", ShadowMode::Off),
                    ],
                )?;
            }
            "--light-samples" => {
                r.light_samples = enum_arg(
                    args,
                    flag,
                    &[
                        ("1", LightSamples::One),
                        ("2", LightSamples::Two),
                        ("4", LightSamples::Four),
                    ],
                )?;
            }
            "--reflection-resampling" => {
                r.reflection_resampling = enum_arg(args, flag, &[("on", true), ("off", false)])?;
            }
            "--direct" => {
                r.direct = enum_arg(
                    args,
                    flag,
                    &[
                        ("mega", DirectMode::Mega),
                        ("mega-full", DirectMode::MegaFull),
                        ("clustered", DirectMode::Clustered),
                    ],
                )?;
            }
            "--gi" => {
                r.indirect = enum_arg(
                    args,
                    flag,
                    &[
                        ("gi12", IndirectMode::Gi12),
                        ("irradiance", IndirectMode::Irradiance),
                        ("ibl", IndirectMode::Ibl),
                    ],
                )?;
            }
            "--ray-wind" => {
                r.ray_wind = enum_arg(
                    args,
                    flag,
                    &[("near", RayWind::Near), ("static", RayWind::Static)],
                )?;
            }
            "--ray-backend" => {
                r.ray_backend = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", RayAccelBackend::Auto),
                        ("khr-tlas", RayAccelBackend::KhrTlas),
                        ("khr", RayAccelBackend::StandardKhr),
                    ],
                )?;
            }
            "--aa" => {
                flags.aa = Some(enum_arg(
                    args,
                    flag,
                    &[
                        ("taa", AntiAliasing::Taa),
                        ("dlaa", AntiAliasing::Dlaa),
                        ("dlss", AntiAliasing::Dlss),
                    ],
                )?);
            }
            "--dlss-quality" => {
                flags.scaling = Some(enum_arg(
                    args,
                    flag,
                    &[
                        ("quality", Quality::Quality),
                        ("balanced", Quality::Balanced),
                        ("performance", Quality::Performance),
                        ("ultra-performance", Quality::UltraPerformance),
                    ],
                )?);
            }
            "--denoise" => {
                (r.denoise, flags.rr) = enum_arg(
                    args,
                    flag,
                    &[
                        ("temporal", (DenoiseMode::RelaxAtrous, false)),
                        ("off", (DenoiseMode::Off, false)),
                        ("rr", (DenoiseMode::RelaxAtrous, true)),
                    ],
                )?;
            }
            "--radiance-cache" => {
                r.radiance_cache = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", RadianceMode::Auto),
                        ("world", RadianceMode::World),
                        ("directional", RadianceMode::Directional),
                        ("off", RadianceMode::Off),
                    ],
                )?;
            }
            "--reflection-cache" => {
                r.reflection_cache = enum_arg(
                    args,
                    flag,
                    &[
                        ("shared", ReflectionCache::Shared),
                        ("request", ReflectionCache::Request),
                        ("off", ReflectionCache::Off),
                    ],
                )?;
            }
            "--reflections" | "--transmission" => {
                let source = enum_arg(
                    args,
                    flag,
                    &[
                        ("hybrid", SurfaceMode::Hybrid),
                        ("screen", SurfaceMode::Screen),
                        ("off", SurfaceMode::Off),
                    ],
                )?;
                if flag == "--reflections" {
                    r.reflections = source;
                } else {
                    r.transmission = source;
                }
            }
            "--particles" => {
                r.particles = enum_arg(
                    args,
                    flag,
                    &[
                        ("fireflies", ParticleMode::Fireflies),
                        ("snow", ParticleMode::Snow),
                        ("off", ParticleMode::Off),
                    ],
                )?;
                self.overrides.particles = Some(r.particles);
            }
            "--pcg" => {
                r.pcg = enum_arg(
                    args,
                    flag,
                    &[
                        ("scatter", PcgMode::Scatter),
                        ("grid", PcgMode::Grid),
                        ("off", PcgMode::Off),
                    ],
                )?;
                self.overrides.pcg = Some(r.pcg);
            }
            "--scene" => self.scene = Some(value(args, flag)?),
            "--assets" => self.assets = Some(value(args, flag)?),
            "--camera" => self.camera = Some(value(args, flag)?),
            "--width" => self.size[0] = value(args, flag)?,
            "--height" => self.size[1] = value(args, flag)?,
            "--npcs" => self.npcs = Some(value(args, flag)?),
            "--validate-resources" => self.validation = true,
            "--rdg-clobber" => self.rdg.clobber_resources = true,
            "--rdg-extend-lifetimes" => self.rdg.extend_lifetimes = true,
            "--rdg-no-async" => self.rdg.enable_async_compute = false,
            "--rdg-no-parallel" => self.rdg.enable_parallel_record = false,
            "--rdg-no-transfer" => self.rdg.enable_transfer_queue = false,
            "--rdg-no-merge" => self.rdg.enable_render_pass_merge = false,
            "--ui-frames" => {
                let n: u64 = value(args, flag)?;
                ensure!(n > 0, "--ui-frames requires a positive frame count");
                self.ui.auto_close_after_frames = Some(n);
            }
            "--ui-tab" => {
                self.ui.initial_tab = Some(enum_arg(
                    args,
                    flag,
                    &[
                        ("assets", "assets"),
                        ("scenes", "assets"),
                        ("chunks", "chunks"),
                        ("controls", "controls"),
                        ("environment", "environment"),
                        ("gpu", "gpu"),
                        ("timeline", "timeline"),
                    ],
                )?);
            }
            "--resource-report" => {
                self.validation = true;
                self.resource_report = Some(value(args, flag)?);
            }
            "--trace" => self.trace = Some(value(args, flag)?),
            "--trace-stride" => self.trace_stride = Some(value(args, flag)?),
            "--graph-frame" => self.graph_frame = Some(value(args, flag)?),
            "--stream-report" => self.stream_report = Some(value(args, flag)?),
            "--gpu-memory-report" => {
                flags.benchmark_flags = true;
                self.benchmark.memory_report = Some(value(args, flag)?);
            }
            "--gpu-budget-mib" => {
                flags.benchmark_flags = true;
                self.benchmark.gpu_budget_bytes = value::<u64>(args, flag)?
                    .checked_mul(1024 * 1024)
                    .filter(|&n| n != 0)
                    .context(
                        "--gpu-budget-mib requires a positive MiB size that fits in u64 bytes",
                    )?;
            }
            "--gpu-profile" => self.benchmark.profile = Some(value(args, flag)?),
            "--gpu-overlap" => self.benchmark.profile_mode = GpuProfileMode::Overlap,
            "--check-queues" => {
                flags.benchmark_flags = true;
                self.benchmark.check_queues = Some(enum_arg(
                    args,
                    flag,
                    &[("standard", QueueCheck::Standard), ("vsm", QueueCheck::Vsm)],
                )?);
            }
            "--shadow-job-limit" => {
                flags.benchmark_flags = true;
                flags.shadow_limit_set = true;
                self.benchmark.shadow_limit = value(args, flag)?;
            }
            "--dag-hiz" => {
                flags.benchmark_flags = true;
                let g = &mut self.benchmark.geometry;
                (g.instance_hiz, g.node_hiz, g.cluster_hiz) = enum_arg(
                    args,
                    flag,
                    &[
                        ("all", (true, true, true)),
                        ("none", (false, false, false)),
                        ("instance", (true, false, false)),
                        ("node", (false, true, false)),
                        ("cluster", (false, false, true)),
                    ],
                )?;
            }
            "--dag-flat" => {
                flags.benchmark_flags = true;
                self.benchmark.geometry.instance_hierarchy = false;
            }
            "--dag-expand" => {
                flags.benchmark_flags = true;
                self.benchmark.geometry.expansion_groups = value(args, flag)?;
                ensure!(
                    self.benchmark.geometry.expansion_groups
                        <= GeometryTuning::MAX_EXPANSION_GROUPS,
                    "--dag-expand expects 0..{}",
                    GeometryTuning::MAX_EXPANSION_GROUPS
                );
            }
            "--raster-audit" => {
                flags.benchmark_flags = true;
                self.benchmark.geometry.raster_audit = true;
            }
            "--sw-triangle-px" | "--sw-brick-px" => {
                flags.benchmark_flags = true;
                let (limit, dst) = if flag == "--sw-triangle-px" {
                    (
                        GeometryTuning::MAX_TRIANGLE_PX,
                        &mut self.benchmark.geometry.software_triangle_px,
                    )
                } else {
                    (
                        GeometryTuning::MAX_BRICK_PX,
                        &mut self.benchmark.geometry.software_brick_px,
                    )
                };
                *dst = value(args, flag)?;
                ensure!((0.0..=limit).contains(dst), "{flag} expects 0..{limit}");
            }
            "--at" => self.positions.push(value(args, flag)?),
            "--hud" => self.hud = true,
            "--debug-view" => {
                let raw = value::<String>(args, flag)?;
                self.debug_view = DebugViewId::parse_cli(&raw).ok_or_else(|| {
                    anyhow::anyhow!(
                        "--debug-view expects {}",
                        engine_runtime::telemetry::debug_view_registry().cli_names_joined()
                    )
                })?;
            }
            "--hour" => self.hour = Some(value(args, flag)?),
            "--keyframes-dir" => self.keyframes = Some(value(args, flag)?),
            "--fps" => {
                flags.video_flags = true;
                self.timing.fps = value(args, flag)?;
            }
            "--seconds" => {
                flags.video_flags = true;
                self.timing.seconds = value(args, flag)?;
            }
            _ => bail!("unknown option {flag}, see --help"),
        }
        Ok(())
    }

    fn validate_and_finalize(&mut self, flags: ParseFlags) -> Result<()> {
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
            let Timing { fps, seconds } = self.timing;
            crate::video::validate_format(w, h, fps)?;
            ensure!(
                seconds > 0.0 && (seconds as f64 * fps as f64) <= u32::MAX as f64,
                "invalid video duration"
            );
        }
        self.finalize_reconstruction(flags)
    }

    fn validate_distinct_outputs(&self) -> Result<()> {
        let mut outputs = std::collections::HashSet::new();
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

#[cfg(test)]
mod tests;
