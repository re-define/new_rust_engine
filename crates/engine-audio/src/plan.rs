//! The manifest names files relative to the scene. Validate syntax during
//! discovery. Resolve real paths only when loading or exporting the package.
use super::{AudioEvent, check_gain, timestamp};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::File,
    path::{Path, PathBuf},
};

pub(crate) const MAX_PENDING: usize = 4096;
const MAX_CLIPS: usize = 256;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioPlan {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<AudioClip>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<AudioCue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioClip {
    pub id: String,
    pub file: String,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub looped: bool,
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default)]
    pub pan: f32,
    #[serde(default = "normal_rate")]
    pub rate: f64,
}

fn normal_rate() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioCue {
    pub at_s: f64,
    pub event: AudioEvent,
}

impl AudioPlan {
    pub fn is_empty(&self) -> bool {
        self.clips.is_empty() && self.cues.is_empty()
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.clips.len() <= MAX_CLIPS,
            "more than {MAX_CLIPS} audio clips"
        );
        ensure!(
            self.cues.len() <= MAX_PENDING,
            "more than {MAX_PENDING} audio cues"
        );
        let mut ids = HashSet::new();
        for clip in &self.clips {
            ensure!(
                (1..=64).contains(&clip.id.len())
                    && clip.id.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || matches!(b, b'_' | b'-'))
                    && ids.insert(clip.id.as_str()),
                "invalid or duplicate audio clip id {:?}",
                clip.id
            );
            check_path(&clip.file)?;
            check_gain(clip.gain_db)?;
            ensure!((-1.0..=1.0).contains(&clip.pan), "pan outside -1..=1");
            ensure!((0.25..=4.0).contains(&clip.rate), "rate outside 0.25..=4");
        }
        for cue in &self.cues {
            timestamp(cue.at_s)?;
            cue.event.validate(|id| ids.contains(id))?;
        }
        Ok(())
    }

    /// Copy every referenced file once. The caller publishes the manifest last.
    pub fn copy_files(&self, scene: &Path, destination: &Path) -> Result<()> {
        self.validate()?;
        let mut copied = HashSet::new();
        for clip in &self.clips {
            if !copied.insert(&clip.file) {
                continue;
            }
            let source = clip.resolve(scene)?;
            let target = destination.join(&clip.file);
            let dir = target.parent().context("audio file needs a parent")?;
            std::fs::create_dir_all(dir)?;
            ensure!(
                dir.canonicalize()?.starts_with(destination.canonicalize()?),
                "audio output escaped the new scene"
            );
            let mut input =
                File::open(&source).with_context(|| format!("open audio {}", source.display()))?;
            let mut output = File::create_new(&target)
                .with_context(|| format!("create audio {}", target.display()))?;
            std::io::copy(&mut input, &mut output)
                .with_context(|| format!("copy audio to {}", target.display()))?;
        }
        Ok(())
    }
}

impl AudioClip {
    pub(crate) fn resolve(&self, scene: &Path) -> Result<PathBuf> {
        let file = scene.join(&self.file);
        let path = file
            .canonicalize()
            .with_context(|| format!("resolve clip {:?} at {}", self.id, file.display()))?;
        ensure!(
            path.starts_with(scene.canonicalize()?) && path.is_file(),
            "clip {:?} must be a file inside its scene",
            self.id
        );
        Ok(path)
    }
}

fn check_path(file: &str) -> Result<()> {
    ensure!(
        !file.contains(['\\', ':', '\0'])
            && file
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != ".." && !s.ends_with(['.', ' ']))
            && matches!(
                file.rsplit_once('.')
                    .map(|(_, ext)| ext.to_ascii_lowercase())
                    .as_deref(),
                Some("wav" | "ogg" | "mp3" | "flac")
            ),
        "expected a scene-relative WAV/OGG/MP3/FLAC file, got {file:?}"
    );
    Ok(())
}
