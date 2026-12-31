mod outputs;
mod parse;
mod render;
#[cfg(test)]
mod tests;
mod validate;

use engine_harness::benchmark::BenchmarkOptions;
use engine_harness::capture::VideoTiming;
use engine_render_api::reconstruction::ReconstructionQuality;
use engine_render_api::{RdgDebugConfig, RenderOptions};
use engine_runtime::telemetry::DebugViewId;
use std::path::{Path, PathBuf};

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
    pub timing: VideoTiming,
}

impl Options {
    /// The quality gate always reads the fixed built-in tour. Other modes
    /// accept local directories, direct manifests and the combat alias.
    pub(crate) fn scene_location(&self, root: &Path) -> (&str, PathBuf) {
        let name = self.scene.as_deref().unwrap_or("afterlight");
        let location = if matches!(self.mode, Mode::QualityGate(_)) {
            root.join(name)
        } else {
            crate::packages::resolve_scene(root, name)
        };
        (name, location)
    }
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
    scaling: Option<ReconstructionQuality>,
    rr: bool,
    video_flags: bool,
    shadow_limit_set: bool,
    benchmark_flags: bool,
}
