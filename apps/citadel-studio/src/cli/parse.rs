use super::{AntiAliasing, Mode, Options, ParseFlags};
use anyhow::{Context, Result, bail, ensure};
use engine_harness::benchmark::{BenchmarkOptions, QueueCheck};
use engine_harness::capture::VideoTiming;
use engine_render_api::reconstruction::ReconstructionQuality as Quality;
use engine_render_api::{
    CameraExposure, CloudMode, DenoiseMode, DirectMode, GeometryTuning, IndirectMode, LightSamples,
    LocalShadows, ParticleMode, PcgMode, RadianceMode, RayAccelBackend, RayWind, RdgDebugConfig,
    ReflectionCache, SecondaryRays, ShadowMode, SurfaceMode,
};
use engine_runtime::{GpuProfileMode, telemetry::DebugViewId};
use std::str::FromStr;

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

impl Options {
    pub(crate) fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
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
            timing: VideoTiming {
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
        if self.parse_render_flag(flag, args, flags)?
            || self.parse_benchmark_flag(flag, args, flags)?
        {
            return Ok(());
        }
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

    fn parse_render_flag(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
        flags: &mut ParseFlags,
    ) -> Result<bool> {
        let r = &mut self.render;
        match flag {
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
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn parse_benchmark_flag(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
        flags: &mut ParseFlags,
    ) -> Result<bool> {
        match flag {
            "--gpu-profile" => {
                self.benchmark.profile = Some(value(args, flag)?);
                return Ok(true);
            }
            "--gpu-overlap" => {
                self.benchmark.profile_mode = GpuProfileMode::Overlap;
                return Ok(true);
            }
            "--gpu-memory-report" => self.benchmark.memory_report = Some(value(args, flag)?),
            "--gpu-budget-mib" => {
                self.benchmark.gpu_budget_bytes = value::<u64>(args, flag)?
                    .checked_mul(1024 * 1024)
                    .filter(|&n| n != 0)
                    .context(
                        "--gpu-budget-mib requires a positive MiB size that fits in u64 bytes",
                    )?;
            }
            "--check-queues" => {
                self.benchmark.check_queues = Some(enum_arg(
                    args,
                    flag,
                    &[("standard", QueueCheck::Standard), ("vsm", QueueCheck::Vsm)],
                )?);
            }
            "--shadow-job-limit" => {
                flags.shadow_limit_set = true;
                self.benchmark.shadow_limit = value(args, flag)?;
            }
            "--dag-hiz" => {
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
            "--dag-flat" => self.benchmark.geometry.instance_hierarchy = false,
            "--dag-expand" => {
                self.benchmark.geometry.expansion_groups = value(args, flag)?;
                ensure!(
                    self.benchmark.geometry.expansion_groups
                        <= GeometryTuning::MAX_EXPANSION_GROUPS,
                    "--dag-expand expects 0..{}",
                    GeometryTuning::MAX_EXPANSION_GROUPS
                );
            }
            "--raster-audit" => self.benchmark.geometry.raster_audit = true,
            "--sw-triangle-px" | "--sw-brick-px" => {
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
            _ => return Ok(false),
        }
        flags.benchmark_flags = true;
        Ok(true)
    }
}
