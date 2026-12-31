//! Pure output plans shared by CLI preflight, file writers and evidence reports.
use super::{
    VideoTiming,
    flicker::{Case, validate_shots},
};
use anyhow::Result;
use engine_runtime::scene::AuditShot;
use std::path::{Path, PathBuf};

/// Still files in the same order as the selected tour positions.
pub fn shot_paths(dir: &Path, count: usize) -> impl Iterator<Item = PathBuf> + '_ {
    (0..count).map(move |index| dir.join(format!("shot_{index:02}.png")))
}

impl VideoTiming {
    pub(super) fn frame_count(&self) -> u32 {
        ((self.seconds * self.fps as f32).round() as u32).max(1)
    }
}

/// Step directly between representative frames. Include the final frame exactly once.
pub(super) fn keyframes<'a>(
    dir: &'a Path,
    timing: &VideoTiming,
) -> impl Iterator<Item = (u32, PathBuf)> + 'a {
    let total = timing.frame_count();
    let stride = (total / 6).max(1);
    let last = total - 1;
    (0..total)
        .step_by(stride as usize)
        .chain((!last.is_multiple_of(stride)).then_some(last))
        .map(move |frame| (frame, dir.join(format!("shot_{frame:04}.png"))))
}

pub fn keyframe_paths<'a>(
    dir: &'a Path,
    timing: &VideoTiming,
) -> impl Iterator<Item = PathBuf> + 'a {
    keyframes(dir, timing).map(|(_, path)| path)
}

pub(super) const REPORT: &str = "quality.json";

pub(super) struct Evidence {
    pub samples: [(u32, String); 2],
    pub heatmap: String,
    pub visibility: String,
}

impl Evidence {
    pub fn new(label: &str) -> Self {
        Self {
            samples: [8, 9].map(|f| (f, format!("frame{f}_{label}.png"))),
            heatmap: format!("heatmap_{label}.png"),
            visibility: format!("visibility_{label}.csv"),
        }
    }

    pub fn names(self) -> [String; 4] {
        let [(_, a), (_, b)] = self.samples;
        [a, b, self.heatmap, self.visibility]
    }
}

/// Include the four reference cases and, for a quality gate, the pass/fail report.
pub fn audit_paths(dir: &Path, shots: &[AuditShot], quality: bool) -> Result<Vec<PathBuf>> {
    validate_shots(shots)?;
    Ok(shots
        .iter()
        .map(|s| Case::Authored(s.0))
        .chain(Case::CONTROLS)
        .flat_map(|case| Evidence::new(case.label()).names())
        .map(|name| dir.join(name))
        .chain(quality.then(|| dir.join(REPORT)))
        .collect())
}
