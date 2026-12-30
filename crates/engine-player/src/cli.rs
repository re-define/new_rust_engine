use crate::Profile;
use anyhow::{Context, Result, bail, ensure};
use engine_render_api::RayAccelBackend;
use std::{collections::BTreeSet, ffi::OsString, path::PathBuf};

#[derive(Default)]
pub(crate) struct Args {
    pub project: Option<PathBuf>,
    pub assets: Option<PathBuf>,
    pub cache: Option<PathBuf>,
    pub no_cache: bool,
    pub export: Option<PathBuf>,
    pub verify: bool,
    pub report: Option<PathBuf>,
    pub frames: Option<u64>,
    pub fixed_hz: Option<u32>,
    pub replay: Option<PathBuf>,
    pub profile: Option<Profile>,
    pub backend: RayAccelBackend,
    pub validate: bool,
    pub gpu_stride: u32,
    pub captures: BTreeSet<u64>,
}

impl Args {
    pub fn read(mut items: impl Iterator<Item = OsString>) -> Result<Self> {
        let mut args = Self::default();
        let mut seen = BTreeSet::new();
        while let Some(item) = items.next() {
            let key = item.to_str().context("invalid argument name")?;
            ensure!(seen.insert(item.clone()), "duplicate {key}");
            let mut next = || {
                items
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))
                    .with_context(|| format!("missing value for {key}"))
            };
            match key {
                "--project" => args.project = Some(next()?.into()),
                "--assets" => args.assets = Some(next()?.into()),
                "--cache" => args.cache = Some(next()?.into()),
                "--no-cache" => args.no_cache = true,
                "--export" => args.export = Some(next()?.into()),
                "--verify" => args.verify = true,
                "--replay" => args.replay = Some(next()?.into()),
                "--validate" => args.validate = true,
                "--report" => args.report = Some(next()?.into()),
                "--frames" => args.frames = Some(next()?.to_string_lossy().parse()?),
                "--fixed-hz" => args.fixed_hz = Some(next()?.to_string_lossy().parse()?),
                "--profile" => {
                    args.profile = Some(serde_json::from_value(serde_json::Value::String(
                        next()?.to_string_lossy().into_owned(),
                    ))?);
                }
                "--ray-backend" => {
                    args.backend = match next()?.to_string_lossy().as_ref() {
                        "auto" => RayAccelBackend::Auto,
                        "khr" => RayAccelBackend::StandardKhr,
                        "khr-tlas" => RayAccelBackend::KhrTlas,
                        _ => bail!("expected auto, khr or khr-tlas"),
                    }
                }
                "--gpu-stride" => {
                    args.gpu_stride = next()?.to_string_lossy().parse()?;
                    ensure!(
                        args.gpu_stride != 0,
                        "GPU sampling interval must be positive"
                    );
                }
                "--capture" => {
                    for s in next()?.to_string_lossy().split(',') {
                        let id = s.parse()?;
                        ensure!(
                            id > 0 && args.captures.insert(id),
                            "expected unique frame numbers starting at 1"
                        );
                    }
                }
                _ => bail!("unknown option {key}"),
            }
        }
        ensure!(
            args.project.is_some() || (args.assets.is_none() && args.export.is_none()),
            "--assets and --export require --project"
        );
        ensure!(
            !args.verify || args.export.is_none(),
            "use one of --export or --verify"
        );
        ensure!(
            args.report.is_some() || (args.gpu_stride == 0 && args.captures.is_empty()),
            "--capture and --gpu-stride require --report"
        );
        ensure!(
            args.frames
                .is_none_or(|n| n > 0 && args.captures.last().is_none_or(|&f| f <= n)),
            "invalid frame limit"
        );
        ensure!(
            args.fixed_hz.is_none_or(|f| (10..=480).contains(&f)),
            "--fixed-hz must be 10..=480"
        );
        ensure!(
            args.replay.is_none() || (args.fixed_hz.is_none() && args.frames.is_none()),
            "replay owns its frame rate and duration"
        );
        if args.verify || args.export.is_some() {
            ensure!(
                seen.iter().all(|key| matches!(
                    key.to_str(),
                    Some("--project" | "--assets" | "--verify" | "--export")
                )),
                "runtime options cannot be used with --export or --verify"
            );
        }
        ensure!(
            !args.no_cache || args.cache.is_none(),
            "--cache and --no-cache are mutually exclusive"
        );
        Ok(args)
    }
}
