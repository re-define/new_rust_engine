use anyhow::{Context, Result, bail, ensure};
use engine_render_core::{
    CloudMode, DirectMode, FogMode, GeometryTuning, IndirectMode, LightGuideMode, LightSamples,
    LocalShadows, ParticleMode, PcgMode, RadianceMode, ReflectionCache, RenderOptions,
    SecondaryRays, ShadowMode, SurfaceMode,
};
use engine_runtime::GpuProfileMode;
use std::{path::PathBuf, str::FromStr};

pub(super) const HELP: &str =
    "citadel-studio [--scene <name|folder|scene.json>] [--assets <dir>] [--npcs <count>]
  [--camera <path.json>]                   replace the camera track for this run
  [--width <pixels>] [--height <pixels>]    default 1280x720
  [--clouds scene|clear|overcast] [--fog scene|off]
  [--exposure auto|fixed <gain-ev>|physical <f-number> <seconds> <iso>]
  [--hour <0..24>]                       lock the sky clock in runtime modes
  [--shadows auto|mega|vsm|off] [--local-shadows auto|mega|contact|off] [--rays auto|mega|hardware|screen]
  [--direct mega|mega-full|clustered] [--light-samples 1|2|4] [--light-guide screen|world|off] [--gi gi12|irradiance|ibl] [--denoise temporal|off|rr]
  [--aa taa|dlaa|dlss] [--dlss-quality quality|balanced|performance|ultra-performance] [--ray-wind near|static] [--radiance-cache auto|world|directional|off] [--reflection-cache shared|request|off] [--reflections hybrid|screen|off] [--transmission hybrid|screen|off]
  [--restir off|di|gi|reflection|all]      comma-separated independent reuse paths
  [--particles fireflies|snow|off] [--pcg scatter|grid|off]
  [--validate-resources] [--resource-report <json>]   lifetime checks, optional inventory
  [--trace <trace.json> [--trace-stride <n>]]    CPU, IO and GPU (queue-relative)
  --list-scenes
  --cook-cells <new directory>             export a binary scene package
  --bake-dags                              all scenes unless --scene is set
  --benchmark <frames> [--gpu-profile <csv> [--gpu-overlap]] [--shadow-job-limit <count>]
    [--stream-report <csv>]               track changes in the view, adds CPU work
    [--gpu-memory-report <csv>] [--gpu-budget-mib <MiB>]  diagnostic only
    [--dag-hiz all|none|instance|node|cluster] [--dag-flat] [--dag-expand <0..32768>]
    [--sw-triangle-px <0..28>] [--sw-brick-px <0..14>]
  --system-graphs <dir> [--graph-frame <n>]    World, render, GPU and RHI, default frame 12
  --shots <dir> [--at <0..1>]...                       warm up and save PNG stills
  --flicker-audit <dir>
  --record-video <out.mp4> [--keyframes-dir <dir>] [--fps <rate>] [--seconds <duration>]
    [--stream-report <csv>]               match zero-based video frames to coverage and brightness
Without a mode the interactive studio opens.";

pub(super) enum Mode {
    Interactive,
    Help,
    List,
    Bake,
    CookCells(PathBuf),
    Benchmark(u32),
    Audit(PathBuf),
    Shots(PathBuf),
    Graphs(PathBuf),
    Record(PathBuf),
}
pub(super) struct Timing {
    pub fps: u32,
    pub seconds: f32,
}
pub(super) struct BenchmarkOptions {
    pub profile: Option<PathBuf>,
    pub profile_mode: GpuProfileMode,
    pub shadow_limit: u32,
    pub geometry: GeometryTuning,
    pub memory_report: Option<PathBuf>,
    pub gpu_budget_bytes: u64,
}

pub(super) struct Options {
    pub mode: Mode,
    pub scene: Option<String>,
    pub assets: Option<PathBuf>,
    pub camera: Option<PathBuf>,
    pub render: RenderOptions,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum AntiAliasing {
    Taa,
    Dlaa,
    Dlss,
}

impl Options {
    pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        use engine_render_core::reconstruction::{
            ReconstructionMode as Resolve, ReconstructionQuality as Quality,
        };
        let mut aa = None;
        let mut scaling = None;
        let mut rr = false;
        let mut mode = None;
        let mut opts = Self {
            mode: Mode::Interactive,
            scene: None,
            assets: None,
            camera: None,
            render: Default::default(),
            npcs: None,
            size: [1280, 720],
            validation: false,
            stream_report: None,
            resource_report: None,
            trace: None,
            trace_stride: None,
            graph_frame: None,
            benchmark: BenchmarkOptions {
                profile: None,
                profile_mode: GpuProfileMode::Isolated,
                shadow_limit: u32::MAX,
                geometry: GeometryTuning::default(),
                memory_report: None,
                gpu_budget_bytes: 0,
            },
            keyframes: None,
            positions: Vec::new(),
            hour: None,
            timing: Timing {
                fps: 30,
                seconds: 30.0,
            },
        };
        let mut video_flags = false;
        let mut shadow_limit_set = false;
        let mut benchmark_flags = false;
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
                "--record-video" => Mode::Record(value(&mut args, &flag)?),
                _ => {
                    match flag.as_str() {
                        "--clouds" => {
                            opts.render.clouds = match value::<String>(&mut args, &flag)?.as_str() {
                                "scene" => CloudMode::Scene,
                                "clear" => CloudMode::Clear,
                                "overcast" => CloudMode::Overcast,
                                _ => bail!("--clouds expects scene|clear|overcast"),
                            };
                        }
                        "--fog" => {
                            opts.render.fog = match value::<String>(&mut args, &flag)?.as_str() {
                                "scene" => FogMode::Scene,
                                "off" => FogMode::Off,
                                _ => bail!("--fog expects scene|off"),
                            };
                        }
                        "--exposure" => {
                            use engine_render_core::CameraExposure;
                            opts.render.exposure = match value::<String>(&mut args, &flag)?.as_str()
                            {
                                "auto" => CameraExposure::Auto,
                                "fixed" => CameraExposure::Fixed {
                                    gain_ev: value(&mut args, &flag)?,
                                },
                                "physical" => CameraExposure::Physical {
                                    aperture: value(&mut args, &flag)?,
                                    shutter_s: value(&mut args, &flag)?,
                                    iso: value(&mut args, &flag)?,
                                },
                                _ => bail!(
                                    "--exposure expects auto, fixed <gain-ev> or physical <f-number> <seconds> <iso>"
                                ),
                            };
                            opts.render.exposure.gain_ev(0.)?;
                        }
                        "--rays" => {
                            opts.render.rays = match value::<String>(&mut args, &flag)?.as_str() {
                                "auto" => SecondaryRays::Auto,
                                "screen" => SecondaryRays::Screen,
                                "mega" => SecondaryRays::Mega,
                                "hardware" => SecondaryRays::Hardware,
                                _ => bail!("--rays expects auto|mega|hardware|screen"),
                            }
                        }
                        "--local-shadows" => {
                            opts.render.local_shadows =
                                match value::<String>(&mut args, &flag)?.as_str() {
                                    "auto" => LocalShadows::Auto,
                                    "mega" => LocalShadows::Mega,
                                    "contact" => LocalShadows::Contact,
                                    "off" => LocalShadows::Off,
                                    _ => bail!("--local-shadows expects auto|mega|contact|off"),
                                }
                        }
                        "--shadows" => {
                            opts.render.shadow = match value::<String>(&mut args, &flag)?.as_str() {
                                "auto" => ShadowMode::Auto,
                                "mega" => ShadowMode::Mega,
                                "vsm" => ShadowMode::Vsm,
                                "off" => ShadowMode::Off,
                                _ => bail!("--shadows expects auto|mega|vsm|off"),
                            }
                        }
                        "--light-samples" => {
                            opts.render.light_samples = match value::<u32>(&mut args, &flag)? {
                                1 => LightSamples::One,
                                2 => LightSamples::Two,
                                4 => LightSamples::Four,
                                _ => bail!("--light-samples expects 1|2|4"),
                            }
                        }
                        "--light-guide" => {
                            opts.render.light_guide =
                                match value::<String>(&mut args, &flag)?.as_str() {
                                    "screen" => LightGuideMode::Screen,
                                    "world" => LightGuideMode::World,
                                    "off" => LightGuideMode::Off,
                                    _ => bail!("--light-guide expects screen|world|off"),
                                }
                        }
                        "--restir" => {
                            let channels = value::<String>(&mut args, &flag)?;
                            let mut mode = engine_render_core::ResamplingOptions::default();
                            match channels.as_str() {
                                "off" => {}
                                "all" => {
                                    mode = engine_render_core::ResamplingOptions {
                                        direct: true,
                                        indirect: true,
                                        reflection: true,
                                    }
                                }
                                _ => {
                                    for channel in channels.split(',') {
                                        match channel {
                                            "di" => mode.direct = true,
                                            "gi" => mode.indirect = true,
                                            "reflection" => mode.reflection = true,
                                            _ => bail!(
                                                "--restir expects off, all, or a list of di,gi,reflection"
                                            ),
                                        }
                                    }
                                }
                            }
                            opts.render.restir = mode;
                        }
                        "--direct" => {
                            opts.render.direct = match value::<String>(&mut args, &flag)?.as_str() {
                                "mega" => DirectMode::Mega,
                                "mega-full" => DirectMode::MegaFull,
                                "clustered" => DirectMode::Clustered,
                                _ => bail!("--direct expects mega|mega-full|clustered"),
                            }
                        }
                        "--gi" => {
                            opts.render.indirect = match value::<String>(&mut args, &flag)?.as_str()
                            {
                                "gi12" => IndirectMode::Gi12,
                                "irradiance" => IndirectMode::Irradiance,
                                "ibl" => IndirectMode::Ibl,
                                _ => bail!("--gi expects gi12|irradiance|ibl"),
                            }
                        }
                        "--ray-wind" => {
                            use engine_render_core::RayWind;
                            opts.render.ray_wind = match value::<String>(&mut args, &flag)?.as_str()
                            {
                                "near" => RayWind::Near,
                                "static" => RayWind::Static,
                                _ => bail!("--ray-wind expects near|static"),
                            }
                        }
                        "--aa" => {
                            aa = Some(match value::<String>(&mut args, &flag)?.as_str() {
                                "taa" => AntiAliasing::Taa,
                                "dlaa" => AntiAliasing::Dlaa,
                                "dlss" => AntiAliasing::Dlss,
                                _ => bail!("--aa expects taa|dlaa|dlss"),
                            });
                        }
                        "--dlss-quality" => {
                            scaling = Some(match value::<String>(&mut args, &flag)?.as_str() {
                                "quality" => Quality::Quality,
                                "balanced" => Quality::Balanced,
                                "performance" => Quality::Performance,
                                "ultra-performance" => Quality::UltraPerformance,
                                _ => bail!(
                                    "--dlss-quality expects quality|balanced|performance|ultra-performance"
                                ),
                            })
                        }
                        "--denoise" => {
                            use engine_render_core::DenoiseMode;
                            rr = false;
                            opts.render.denoise = match value::<String>(&mut args, &flag)?.as_str()
                            {
                                "temporal" => DenoiseMode::RelaxAtrous,
                                "off" => DenoiseMode::Off,
                                "rr" => {
                                    rr = true;
                                    DenoiseMode::RelaxAtrous
                                }
                                _ => bail!("--denoise expects temporal|off|rr"),
                            }
                        }
                        "--radiance-cache" => {
                            opts.render.radiance_cache = match value::<String>(&mut args, &flag)?
                                .as_str()
                            {
                                "auto" => RadianceMode::Auto,
                                "world" => RadianceMode::World,
                                "directional" => RadianceMode::Directional,
                                "off" => RadianceMode::Off,
                                _ => bail!("--radiance-cache expects auto|world|directional|off"),
                            }
                        }
                        "--reflection-cache" => {
                            opts.render.reflection_cache =
                                match value::<String>(&mut args, &flag)?.as_str() {
                                    "shared" => ReflectionCache::Shared,
                                    "request" => ReflectionCache::Request,
                                    "off" => ReflectionCache::Off,
                                    _ => bail!("--reflection-cache expects shared|request|off"),
                                }
                        }
                        "--reflections" | "--transmission" => {
                            let source = match value::<String>(&mut args, &flag)?.as_str() {
                                "hybrid" => SurfaceMode::Hybrid,
                                "screen" => SurfaceMode::Screen,
                                "off" => SurfaceMode::Off,
                                _ => bail!("{flag} expects hybrid|screen|off"),
                            };
                            if flag == "--reflections" {
                                opts.render.reflections = source;
                            } else {
                                opts.render.transmission = source;
                            }
                        }
                        "--particles" => {
                            opts.render.particles =
                                match value::<String>(&mut args, &flag)?.as_str() {
                                    "fireflies" => ParticleMode::Fireflies,
                                    "snow" => ParticleMode::Snow,
                                    "off" => ParticleMode::Off,
                                    _ => bail!("--particles expects fireflies|snow|off"),
                                }
                        }
                        "--pcg" => {
                            opts.render.pcg = match value::<String>(&mut args, &flag)?.as_str() {
                                "scatter" => PcgMode::Scatter,
                                "grid" => PcgMode::Grid,
                                "off" => PcgMode::Off,
                                _ => bail!("--pcg expects scatter|grid|off"),
                            }
                        }
                        "--scene" => opts.scene = Some(value(&mut args, &flag)?),
                        "--assets" => opts.assets = Some(value(&mut args, &flag)?),
                        "--camera" => opts.camera = Some(value(&mut args, &flag)?),
                        "--width" => opts.size[0] = value(&mut args, &flag)?,
                        "--height" => opts.size[1] = value(&mut args, &flag)?,
                        "--npcs" => opts.npcs = Some(value(&mut args, &flag)?),
                        "--validate-resources" => opts.validation = true,
                        "--resource-report" => {
                            opts.validation = true;
                            opts.resource_report = Some(value(&mut args, &flag)?);
                        }
                        "--trace" => opts.trace = Some(value(&mut args, &flag)?),
                        "--trace-stride" => opts.trace_stride = Some(value(&mut args, &flag)?),
                        "--graph-frame" => opts.graph_frame = Some(value(&mut args, &flag)?),
                        "--stream-report" => opts.stream_report = Some(value(&mut args, &flag)?),
                        "--gpu-memory-report" => {
                            benchmark_flags = true;
                            opts.benchmark.memory_report = Some(value(&mut args, &flag)?);
                        }
                        "--gpu-budget-mib" => {
                            benchmark_flags = true;
                            opts.benchmark.gpu_budget_bytes = value::<u64>(&mut args, &flag)?
                                .checked_mul(1024 * 1024).filter(|&n| n != 0)
                                .context("--gpu-budget-mib requires a positive MiB size that fits in u64 bytes")?;
                        }
                        "--gpu-profile" => opts.benchmark.profile = Some(value(&mut args, &flag)?),
                        "--gpu-overlap" => opts.benchmark.profile_mode = GpuProfileMode::Overlap,
                        "--shadow-job-limit" => {
                            benchmark_flags = true;
                            shadow_limit_set = true;
                            opts.benchmark.shadow_limit = value(&mut args, &flag)?;
                        }
                        "--dag-hiz" => {
                            benchmark_flags = true;
                            let g = &mut opts.benchmark.geometry;
                            (g.instance_hiz, g.node_hiz, g.cluster_hiz) =
                                match value::<String>(&mut args, &flag)?.as_str() {
                                    "all" => (true, true, true),
                                    "none" => (false, false, false),
                                    "instance" => (true, false, false),
                                    "node" => (false, true, false),
                                    "cluster" => (false, false, true),
                                    _ => bail!("--dag-hiz expects all|none|instance|node|cluster"),
                                };
                        }
                        "--dag-flat" => {
                            benchmark_flags = true;
                            opts.benchmark.geometry.instance_hierarchy = false;
                        }
                        "--dag-expand" => {
                            benchmark_flags = true;
                            opts.benchmark.geometry.expansion_groups = value(&mut args, &flag)?;
                            ensure!(
                                opts.benchmark.geometry.expansion_groups
                                    <= GeometryTuning::MAX_EXPANSION_GROUPS,
                                "--dag-expand expects 0..{}",
                                GeometryTuning::MAX_EXPANSION_GROUPS
                            );
                        }
                        "--sw-triangle-px" | "--sw-brick-px" => {
                            benchmark_flags = true;
                            let (limit, dst) = if flag == "--sw-triangle-px" {
                                (
                                    GeometryTuning::MAX_TRIANGLE_PX,
                                    &mut opts.benchmark.geometry.software_triangle_px,
                                )
                            } else {
                                (
                                    GeometryTuning::MAX_BRICK_PX,
                                    &mut opts.benchmark.geometry.software_brick_px,
                                )
                            };
                            *dst = value(&mut args, &flag)?;
                            ensure!((0.0..=limit).contains(dst), "{flag} expects 0..{limit}");
                        }
                        "--at" => opts.positions.push(value(&mut args, &flag)?),
                        "--hour" => opts.hour = Some(value(&mut args, &flag)?),
                        "--keyframes-dir" => opts.keyframes = Some(value(&mut args, &flag)?),
                        "--fps" => {
                            video_flags = true;
                            opts.timing.fps = value(&mut args, &flag)?;
                        }
                        "--seconds" => {
                            video_flags = true;
                            opts.timing.seconds = value(&mut args, &flag)?;
                        }
                        _ => bail!("unknown option {flag}, see --help"),
                    }
                    continue;
                }
            };
            ensure!(mode.replace(next).is_none(), "choose one mode, see --help");
        }
        opts.mode = mode.unwrap_or(Mode::Interactive);
        ensure!(
            !(shadow_limit_set && opts.render.shadow == ShadowMode::Mega),
            "--shadow-job-limit only applies to VSM"
        );

        ensure!(
            opts.trace_stride
                .is_none_or(|stride| stride > 0 && opts.trace.is_some()),
            "--trace-stride requires --trace and a positive stride"
        );
        ensure!(
            opts.trace.is_none()
                || !matches!(opts.mode, Mode::CookCells(_) | Mode::Bake | Mode::List),
            "--trace requires a runtime mode"
        );
        ensure!(
            !opts.validation || !matches!(opts.mode, Mode::CookCells(_) | Mode::Bake | Mode::List),
            "resource validation requires a runtime mode"
        );
        ensure!(
            opts.positions.is_empty() || matches!(opts.mode, Mode::Shots(_)),
            "--at requires --shots"
        );
        ensure!(
            (opts.hour.is_none() && opts.camera.is_none())
                || !matches!(opts.mode, Mode::CookCells(_) | Mode::Bake | Mode::List),
            "--hour and --camera require a runtime mode"
        );
        ensure!(
            opts.positions.iter().all(|t| (0.0..=1.0).contains(t))
                && opts.hour.is_none_or(|h| (0.0..=24.0).contains(&h)),
            "shot outside tour or clock range"
        );
        let mut outputs = std::collections::HashSet::new();
        let video = if let Mode::Record(path) = &opts.mode {
            Some(path)
        } else {
            None
        };
        for path in [
            opts.benchmark.profile.as_ref(),
            opts.benchmark.memory_report.as_ref(),
            opts.stream_report.as_ref(),
            opts.trace.as_ref(),
            opts.resource_report.as_ref(),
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
        let [w, h] = opts.size;
        ensure!(
            w >= 16 && h >= 16 && w.checked_mul(h).and_then(|p| p.checked_mul(4)).is_some(),
            "invalid viewport size {w}x{h} (minimum 16x16)"
        );
        if let Some(n) = opts.graph_frame {
            ensure!(
                n > 0 && matches!(opts.mode, Mode::Graphs(_)),
                "--graph-frame needs a positive frame number and --system-graphs"
            );
        }
        ensure!(
            !matches!(opts.mode, Mode::Benchmark(0)),
            "benchmark frame count must be positive"
        );
        ensure!(
            opts.stream_report.is_none()
                || matches!(opts.mode, Mode::Benchmark(_) | Mode::Record(_)),
            "--stream-report requires --benchmark or --record-video"
        );
        ensure!(
            !(benchmark_flags || opts.benchmark.profile.is_some())
                || matches!(opts.mode, Mode::Benchmark(_)),
            "profiling, queue limits and geometry tuning require --benchmark"
        );
        ensure!(
            opts.benchmark.profile_mode == GpuProfileMode::Isolated
                || opts.benchmark.profile.is_some(),
            "--gpu-overlap requires --gpu-profile"
        );
        ensure!(
            !(video_flags || opts.keyframes.is_some()) || matches!(opts.mode, Mode::Record(_)),
            "video options require --record-video"
        );
        if matches!(opts.mode, Mode::Record(_)) {
            let Timing { fps, seconds } = opts.timing;
            crate::video::validate_format(w, h, fps)?;
            ensure!(
                seconds > 0.0 && (seconds as f64 * fps as f64) <= u32::MAX as f64,
                "invalid video duration"
            );
        }
        ensure!(
            !(aa == Some(AntiAliasing::Taa) && (rr || scaling.is_some())),
            "explicit TAA cannot be combined with ray reconstruction or DLSS quality"
        );
        ensure!(
            !(aa == Some(AntiAliasing::Dlaa) && scaling.is_some()),
            "DLAA uses native resolution, omit --dlss-quality"
        );
        let r = &mut opts.render.reconstruction;
        let upscale = aa == Some(AntiAliasing::Dlss) || scaling.is_some();
        r.quality = if upscale {
            scaling.unwrap_or(Quality::Quality)
        } else {
            Quality::Native
        };
        r.mode = if rr {
            Resolve::RayReconstruction
        } else if upscale || aa == Some(AntiAliasing::Dlaa) {
            Resolve::SuperResolution
        } else {
            Resolve::Native
        };
        Ok(opts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(line: &str) -> Result<Options> {
        Options::parse(line.split_whitespace().map(String::from))
    }
    #[test]
    fn rejects_invalid_arguments_before_loading_a_scene() {
        for line in [
            "--scene",
            "--benchmark --width 1",
            "--benchmark 0",
            "--camera",
            "--camera route.json --bake-dags",
            "--camera route.json --list-scenes",
            "--dag-flat",
            "--benchmark 3 --sw-triangle-px 29",
            "--benchmark 3 --sw-brick-px NaN",
            "--benchmark 3 --dag-expand 32769",
            "--benchmark 3 --dag-hiz maybe",
            "--system-graphs",
            "--system-graphs out --graph-frame 0",
            "--system-graphs out --benchmark 3",
            "--graph-frame 2",
            "--height 0",
            "--width 15",
            "--width 4294967295",
            "--unknown",
            "--particles dust",
            "--shadows mega --benchmark 1 --shadow-job-limit 1",
            "--gi invalid",
            "--aa unknown",
            "--aa taa --denoise rr",
            "--dlss-quality quality --aa taa",
            "--aa dlaa --dlss-quality quality",
            "--dlss-quality native",
            "--denoise unknown",
            "--exposure fixed NaN",
            "--exposure fixed 1000",
            "--exposure physical 2 0 200",
            "--exposure physical 2 0.05 -1",
            "--exposure physical 2",
            "--exposure brightness",
            "--clouds fog",
            "--fog rain",
            "--transmission full",
            "--pcg invalid",
            "--direct invalid",
            "--list-scenes --bake-dags",
            "--gpu-overlap",
            "--gpu-profile out.csv",
            "--gpu-memory-report out.csv",
            "--gpu-budget-mib 128",
            "--benchmark 3 --gpu-budget-mib 0",
            "--benchmark 3 --gpu-budget-mib 18446744073709551615",
            "--benchmark 3 --gpu-profile out.csv --gpu-memory-report ./out.csv",
            "--stream-report view.csv",
            "--record-video out.mp4 --stream-report ./out.mp4",
            "--record-video out.mp4 --stream-report data.csv --gpu-profile gpu.csv",
            "--shots out --stream-report data.csv",
            "--benchmark 3 --stream-report ./a.csv --trace a.csv",
            "--record-video a --fps 0",
            "--record-video a --seconds NaN",
            "--record-video a --width 319",
            "--keyframes-dir test",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }
    #[test]
    fn trace_is_optional_and_paths_are_distinct() -> Result<()> {
        let opts = parse("--trace t.json --trace-stride 4 --benchmark 16 --gpu-profile cpu.csv")?;
        assert_eq!(opts.trace_stride, Some(4));
        let video = parse("--record-video a.mp4 --hour 13 --stream-report frames.csv")?;
        assert_eq!(video.hour, Some(13.));
        assert_eq!(video.stream_report, Some(PathBuf::from("frames.csv")));
        assert_eq!(parse("--benchmark 120 --hour 0")?.hour, Some(0.));
        assert!(parse("--benchmark 120 --at 0.5").is_err());
        assert!(parse("--list-scenes --hour 12").is_err());
        assert!(parse("--hour NaN").is_err());
        assert!(parse("--hour 24.01").is_err());
        assert!(parse("--resource-report gpu.json")?.validation);
        assert!(parse("--resource-report log --trace ./log").is_err());
        assert!(parse("--validate-resources --list-scenes").is_err());
        for args in [
            "--trace-stride 2",
            "--trace t --trace-stride 0",
            "--trace t --benchmark 1 --gpu-memory-report ./t",
            "--trace t --bake-dags",
            "--trace t --record-video t",
        ] {
            assert!(parse(args).is_err(), "{args}");
        }
        Ok(())
    }
    #[test]
    fn reconstruction_options_are_order_independent() -> Result<()> {
        use engine_render_core::reconstruction::{
            ReconstructionMode::*, ReconstructionQuality as Q, ReconstructionRequest,
        };
        for (flags, mode, quality) in [
            ("", Native, Q::Native),
            ("--aa taa", Native, Q::Native),
            ("--aa dlaa", SuperResolution, Q::Native),
            ("--aa dlss", SuperResolution, Q::Quality),
            ("--dlss-quality balanced", SuperResolution, Q::Balanced),
            (
                "--aa dlss --dlss-quality performance",
                SuperResolution,
                Q::Performance,
            ),
            ("--denoise rr", RayReconstruction, Q::Native),
            ("--denoise rr --aa dlaa", RayReconstruction, Q::Native),
            ("--aa dlss --denoise rr", RayReconstruction, Q::Quality),
            (
                "--denoise rr --dlss-quality ultra-performance --aa dlss",
                RayReconstruction,
                Q::UltraPerformance,
            ),
            (
                "--denoise rr --denoise temporal --aa dlss",
                SuperResolution,
                Q::Quality,
            ),
        ] {
            let opts = parse(flags)?;
            assert_eq!(
                opts.render.reconstruction,
                ReconstructionRequest { mode, quality },
                "{flags}"
            );
        }
        Ok(())
    }

    #[test]
    fn importance_reuse_is_opt_in_per_signal() -> Result<()> {
        let default = parse("")?.render;
        assert_eq!(default.restir, Default::default());
        let pair = parse("--restir di,reflection")?.render;
        assert!(pair.restir.direct && pair.restir.reflection && !pair.restir.indirect);
        assert_eq!(pair.denoise, default.denoise);
        assert_eq!(
            parse("--restir all")?.render.restir,
            parse("--restir di,gi,reflection")?.render.restir
        );
        assert!(parse("--restir gi,bogus").is_err());
        Ok(())
    }
    #[test]
    fn selects_backends_independently() -> Result<()> {
        let defaults = parse("")?.render;
        assert_eq!(defaults.direct, DirectMode::Mega);
        assert_eq!(
            parse("--direct mega-full")?.render.direct,
            DirectMode::MegaFull
        );
        assert_eq!(defaults.indirect, IndirectMode::Gi12);
        assert_eq!(
            parse("--gi irradiance")?.render.indirect,
            IndirectMode::Irradiance
        );
        assert_eq!(
            parse("--rays hardware")?.render.rays,
            SecondaryRays::Hardware
        );
        assert_eq!(defaults.reflections, SurfaceMode::Hybrid);
        assert_eq!(defaults.transmission, SurfaceMode::Hybrid);
        assert_eq!(defaults.clouds, CloudMode::Clear);
        assert_eq!(defaults.fog, FogMode::Off);
        assert_eq!(defaults.radiance_cache, RadianceMode::Auto);
        assert_eq!(defaults.light_samples, LightSamples::Four);
        assert_eq!(
            parse("--light-samples 1")?.render.light_samples,
            LightSamples::One
        );
        assert_eq!(
            parse("--light-samples 2")?.render.light_samples,
            LightSamples::Two
        );
        assert!(parse("--light-samples 3").is_err());
        assert_eq!(defaults.light_guide, LightGuideMode::Screen);
        assert_eq!(
            parse("--light-guide world")?.render.light_guide,
            LightGuideMode::World
        );
        assert_eq!(
            parse("--light-guide off")?.render.light_guide,
            LightGuideMode::Off
        );
        assert!(parse("--light-guide hidden").is_err());
        assert_eq!(
            parse("--radiance-cache world")?.render.radiance_cache,
            RadianceMode::World
        );
        assert_eq!(
            parse("--radiance-cache off")?.render.radiance_cache,
            RadianceMode::Off
        );
        let separated = parse("--radiance-cache directional --reflection-cache request")?.render;
        assert_eq!(separated.radiance_cache, RadianceMode::Directional);
        assert_eq!(separated.reflection_cache, ReflectionCache::Request);
        assert_eq!(defaults.reflection_cache, ReflectionCache::Shared);
        assert!(parse("--reflection-cache auto").is_err());
        assert!(parse("--radiance-cache local").is_err());
        assert_eq!(
            parse("--reflections off")?.render.reflections,
            SurfaceMode::Off
        );
        let opts = parse(
            "--direct clustered --gi ibl --particles snow --pcg off --shadows vsm --reflections screen --transmission off --clouds scene --fog scene",
        )?;
        assert_eq!(
            opts.render,
            RenderOptions {
                shadow: ShadowMode::Vsm,
                direct: DirectMode::Clustered,
                indirect: IndirectMode::Ibl,
                pcg: PcgMode::Off,
                particles: ParticleMode::Snow,
                reflections: SurfaceMode::Screen,
                transmission: SurfaceMode::Off,
                clouds: CloudMode::Scene,
                fog: FogMode::Scene,
                ..Default::default()
            }
        );
        Ok(())
    }
    #[test]
    fn geometry_controls_are_independent_of_the_shadow_provider() -> Result<()> {
        let opt = parse(
            "--shadows mega --benchmark 2 --dag-hiz cluster --dag-flat --dag-expand 0 --sw-triangle-px 0 --sw-brick-px 9",
        )?;
        let g = opt.benchmark.geometry;
        assert!(g.cluster_hiz && !g.node_hiz && !g.instance_hiz && !g.instance_hierarchy);
        assert_eq!(
            (
                g.expansion_groups,
                g.software_triangle_px,
                g.software_brick_px
            ),
            (0, 0., 9.)
        );
        Ok(())
    }
    #[test]
    fn memory_report_does_not_require_gpu_queries() -> Result<()> {
        let opts = parse("--gpu-budget-mib 512 --gpu-memory-report memory.csv --benchmark 1")?;
        assert_eq!(opts.benchmark.gpu_budget_bytes, 512 * 1024 * 1024);
        assert!(opts.benchmark.profile.is_none());
        assert_eq!(
            opts.benchmark.memory_report,
            Some(PathBuf::from("memory.csv"))
        );
        Ok(())
    }
    #[test]
    fn accepts_profile_options_in_any_order() -> Result<()> {
        let opts = parse("--gpu-overlap --npcs 0 --benchmark 7 --gpu-profile out.csv")?;
        assert!(matches!(opts.mode, Mode::Benchmark(7)));
        assert_eq!(opts.npcs, Some(0));
        assert_eq!(opts.benchmark.profile_mode, GpuProfileMode::Overlap);
        Ok(())
    }
}
