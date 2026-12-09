//! Kimodo-SOMA 30 Hz Motion Bank + 24-D Feature / 6-D Orthonormal PCA KD-Tree Motion Matching Index.

use anyhow::{Context, Result, ensure};
use engine_assets::Asset;
use glam::{Quat, Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::ops::Range;
use std::path::Path;

pub type Feature24 = [f32; 24];
type Point6 = [f32; 6];

#[derive(Clone, Debug, Deserialize)]
struct BankClipEntry {
    name: String,
    frames: usize,
}

#[derive(Clone, Debug, Deserialize)]
struct BankManifest {
    version: u32,
    fps: u32,
    bones: Vec<String>,
    clips: Vec<BankClipEntry>,
}

#[derive(Clone, Debug, Deserialize)]
struct KdNode {
    low: Point6,
    high: Point6,
    first: usize,
    count: usize,
}

impl KdNode {
    #[inline]
    fn lower_bound_sq(&self, p: &Point6) -> f32 {
        let mut s = 0.0f32;
        for i in 0..6 {
            let d = (self.low[i] - p[i]).max(p[i] - self.high[i]).max(0.0);
            s += d * d;
        }
        s
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct PcaKdTree {
    pub mean: Feature24,
    pub gain: Feature24,
    pub axes: [Feature24; 6],
    nodes: Vec<KdNode>,
    order: Vec<usize>,
}

#[derive(Deserialize)]
struct SearchJsonFile {
    tree: PcaKdTree,
}

#[derive(Clone, Copy, Debug)]
pub struct SearchHit {
    pub sample_index: usize,
    pub cost: f32,
    pub evaluated: usize,
}

impl PcaKdTree {
    pub fn project(&self, f: &Feature24) -> Point6 {
        let mut p = [0.0f32; 6];
        for (axis_idx, axis) in self.axes.iter().enumerate() {
            let mut dot = 0.0f32;
            for i in 0..24 {
                dot += (f[i] - self.mean[i]) * self.gain[i] * axis[i];
            }
            p[axis_idx] = dot;
        }
        p
    }

    /// Branch-and-bound 6-D PCA KD-Tree search with 24-D exact feature scoring
    /// and continuing-pose cost bias to eliminate high-frequency clip thrashing.
    pub fn query(
        &self,
        query: &Feature24,
        samples: &[Feature24],
        current_sample: usize,
        continuing_bias: f32,
    ) -> SearchHit {
        if self.nodes.is_empty() || samples.is_empty() {
            return SearchHit {
                sample_index: current_sample.min(samples.len().saturating_sub(1)),
                cost: 0.0,
                evaluated: 0,
            };
        }
        let q6 = self.project(query);
        let mut best_idx = current_sample.min(samples.len() - 1);
        let mut best_cost = (self.weighted_dist_sq(query, &samples[best_idx]) - continuing_bias).max(0.0);
        let mut evaluated = 1usize;

        let mut stack = [0usize; 64];
        let mut sp = 1usize;
        stack[0] = 0;

        while sp > 0 {
            sp -= 1;
            let nidx = stack[sp];
            let node = &self.nodes[nidx];
            if node.lower_bound_sq(&q6) >= best_cost {
                continue;
            }
            if node.count > 0 {
                let end = (node.first + node.count).min(self.order.len());
                for &sample_idx in &self.order[node.first..end] {
                    if sample_idx >= samples.len() {
                        continue;
                    }
                    let mut c = self.weighted_dist_sq(query, &samples[sample_idx]);
                    if sample_idx == current_sample {
                        c = (c - continuing_bias).max(0.0);
                    }
                    evaluated += 1;
                    if c < best_cost {
                        best_cost = c;
                        best_idx = sample_idx;
                    }
                }
            } else {
                let left = node.first;
                let right = node.first + 1;
                if right < self.nodes.len() {
                    let dl = self.nodes[left].lower_bound_sq(&q6);
                    let dr = self.nodes[right].lower_bound_sq(&q6);
                    // Visit closer child first for tighter pruning
                    if dl < dr {
                        if dr < best_cost && sp < stack.len() {
                            stack[sp] = right;
                            sp += 1;
                        }
                        if dl < best_cost && sp < stack.len() {
                            stack[sp] = left;
                            sp += 1;
                        }
                    } else {
                        if dl < best_cost && sp < stack.len() {
                            stack[sp] = left;
                            sp += 1;
                        }
                        if dr < best_cost && sp < stack.len() {
                            stack[sp] = right;
                            sp += 1;
                        }
                    }
                }
            }
        }

        SearchHit {
            sample_index: best_idx,
            cost: best_cost,
            evaluated,
        }
    }

    #[inline]
    fn weighted_dist_sq(&self, a: &Feature24, b: &Feature24) -> f32 {
        let mut sum = 0.0f32;
        for i in 0..24 {
            let d = (a[i] - b[i]) * self.gain[i];
            sum += d * d;
        }
        sum
    }
}

#[derive(Clone, Debug)]
pub struct MotionPose {
    pub features: Feature24,
    pub feet: [f32; 12],
    pub planted: [bool; 2],
    pub heading: f32,
    pub hip: Vec3,
    pub rotations: Vec<Quat>,
    pub ground_velocity: Vec2,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FlightActionWindow {
    pub takeoff: f32,
    pub landing: f32,
    pub impulse_scale: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize, Default)]
pub struct ActionSpec {
    pub flight: Option<FlightActionWindow>,
    pub palm: Option<[f32; 4]>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CharacterProfile {
    pub clips: HashMap<String, String>,
    pub actions: HashMap<String, ActionSpec>,
}

/// Complete 30 Hz Motion Bank loaded from `assets/motion/{bank.json, poses.bin, search.json, character-profile.json}`.
pub struct MotionBank {
    pub fps: f32,
    pub bone_names: Vec<String>,
    pub clips: Vec<(Range<usize>, String)>,
    pub poses: Vec<MotionPose>,
    pub features: Vec<Feature24>,
    pub kd_tree: Option<PcaKdTree>,
    pub profile: Option<CharacterProfile>,
}

impl Asset for MotionBank {
    const TYPE_NAME: &'static str = "MotionBank";
}

impl MotionBank {
    pub fn load_from_dir(dir: &Path) -> Result<Self> {
        let bank_str = fs::read_to_string(dir.join("bank.json"))
            .with_context(|| format!("read {}/bank.json", dir.display()))?;
        let manifest: BankManifest = serde_json::from_str(&bank_str)?;
        ensure!(
            manifest.version == 1 && !manifest.bones.is_empty(),
            "unsupported motion bank version {}",
            manifest.version
        );

        let data = fs::read(dir.join("poses.bin"))
            .with_context(|| format!("read {}/poses.bin", dir.display()))?;
        let width = 28 + 4 * manifest.bones.len();
        let mut clips = Vec::with_capacity(manifest.clips.len());
        let mut offset = 0usize;
        for c in &manifest.clips {
            let end = offset + c.frames;
            clips.push((offset..end, c.name.clone()));
            offset = end;
        }
        ensure!(
            data.len() == offset * width * 4,
            "poses.bin size mismatch: got {}, expected {}",
            data.len(),
            offset * width * 4
        );

        let mut poses = Vec::with_capacity(offset);
        let mut features = Vec::with_capacity(offset);
        for chunk in data.chunks_exact(width * 4) {
            let mut f = Vec::with_capacity(width);
            for w in chunk.chunks_exact(4) {
                f.push(f32::from_le_bytes(w.try_into().unwrap()));
            }
            let feat: Feature24 = f[..24].try_into().unwrap();
            let feet: [f32; 12] = f[12..24].try_into().unwrap();
            let heading = f[24];
            let hip = Vec3::new(f[25], f[26], f[27]);
            let rotations: Vec<Quat> = f[28..]
                .chunks_exact(4)
                .map(|q| Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize())
                .collect();
            let ground_velocity = Vec2::new(f[0], f[1]) / 0.2;
            let left_planted = feet[1] < 0.085
                && (Vec2::new(feet[6], feet[8]) + ground_velocity).length_squared() < 0.32 * 0.32;
            let right_planted = feet[4] < 0.085
                && (Vec2::new(feet[9], feet[11]) + ground_velocity).length_squared() < 0.32 * 0.32;
            features.push(feat);
            poses.push(MotionPose {
                features: feat,
                feet,
                planted: [right_planted, left_planted],
                heading,
                hip,
                rotations,
                ground_velocity,
            });
        }

        let kd_tree = fs::read_to_string(dir.join("search.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<SearchJsonFile>(&s).ok())
            .map(|sf| sf.tree);

        let profile = fs::read_to_string(dir.join("character-profile.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<CharacterProfile>(&s).ok());

        Ok(Self {
            fps: manifest.fps as f32,
            bone_names: manifest.bones,
            clips,
            poses,
            features,
            kd_tree,
            profile,
        })
    }

    /// Find clip range owning `sample_idx`.
    pub fn clip_range_of(&self, sample_idx: usize) -> Range<usize> {
        for (r, _) in &self.clips {
            if r.contains(&sample_idx) {
                return r.clone();
            }
        }
        0..self.poses.len()
    }

    /// Return the combined contiguous sample range of healthy clips matching `prefix`
    /// (e.g. `"run"`, `"strafe-left"`, `"jog-right"`, `"backward"`, `"idle"`, `"slow-walk"`, `"walk"`, `"start"`, `"stop"`).
    /// Automatically skips degenerate low-motion locomotion clips (such as `run_41`, whose knee swing is < 15 deg).
    pub fn sample_range_by_prefix(&self, prefix: &str) -> Option<Range<usize>> {
        let is_idle = prefix == "idle";
        let mut start = usize::MAX;
        let mut end = 0usize;
        for (r, name) in &self.clips {
            if name.starts_with(prefix)
                && (name.len() == prefix.len() || name.as_bytes()[prefix.len()] == b'_')
            {
                if !is_idle && !self.clip_has_active_leg_motion(r.clone()) {
                    continue;
                }
                start = start.min(r.start);
                end = end.max(r.end);
            }
        }
        if start < end {
            return Some(start..end);
        }
        // Fallback if all matching clips were low-motion
        for (r, name) in &self.clips {
            if name.starts_with(prefix)
                && (name.len() == prefix.len() || name.as_bytes()[prefix.len()] == b'_')
            {
                start = start.min(r.start);
                end = end.max(r.end);
            }
        }
        (start < end).then_some(start..end)
    }

    /// Check that a locomotion clip actually bends its knees dynamically across the cycle
    /// (filters out degenerate skating clips like `run_41` while keeping `run_42`/`run_43`, `walk_*`, etc.).
    fn clip_has_active_leg_motion(&self, range: Range<usize>) -> bool {
        // SOMA/Silver-Wolf bank channels 14 = Right knee_0127, 18 = Left knee_0132
        let mut rk_min = f32::MAX;
        let mut rk_max = 0.0f32;
        let mut lk_min = f32::MAX;
        let mut lk_max = 0.0f32;
        for p in &self.poses[range.start.min(self.poses.len())..range.end.min(self.poses.len())] {
            if let Some(&q) = p.rotations.get(14) {
                let deg = (2.0 * q.w.abs().clamp(0.0, 1.0).acos()).to_degrees();
                rk_min = rk_min.min(deg);
                rk_max = rk_max.max(deg);
            }
            if let Some(&q) = p.rotations.get(18) {
                let deg = (2.0 * q.w.abs().clamp(0.0, 1.0).acos()).to_degrees();
                lk_min = lk_min.min(deg);
                lk_max = lk_max.max(deg);
            }
        }
        (rk_max - rk_min) >= 20.0 && (lk_max - lk_min) >= 20.0
    }
}
