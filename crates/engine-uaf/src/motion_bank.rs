//! Kimodo-SOMA 30 Hz Motion Bank + 24-D Feature / 6-D Orthonormal PCA KD-Tree Motion Matching Index.

use anyhow::{Context, Result, ensure};
use engine_assets::{Asset, SkeletonAsset};
use glam::{Mat4, Quat, Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::ops::Range;
use std::path::Path;

/// Precomputed O(1) mapping from `SkeletonAsset` joint indices -> `MotionBank` bone channel indices,
/// plus bind-pose upper/lower leg lengths derived directly from the skeleton hierarchy (zero hardcoded constants!).
#[derive(Clone, Debug)]
pub struct SkeletonBankBinding {
    pub joint_to_bank_bone: Vec<Option<u16>>,
    pub hip_joint_idx: Option<usize>,
    pub wrist_joints: Vec<usize>,
    /// Scale and translation never change for rotation-only animation channels.
    pub bind_trs: Vec<(Vec3, Vec3)>,
    /// Bind-pose leg segment lengths `[[r_upper, r_lower], [l_upper, l_lower]]` in meters.
    pub leg_bone_lengths: [[f32; 2]; 2],
}

impl SkeletonBankBinding {
    pub fn build(skeleton: &SkeletonAsset, bank: &MotionBank) -> Self {
        let bank_bone_names = &bank.bone_names;
        let mut name_to_idx: HashMap<&str, u16> = HashMap::with_capacity(bank_bone_names.len());
        for (i, bname) in bank_bone_names.iter().enumerate() {
            name_to_idx.insert(bname.as_str(), i as u16);
        }
        let joint_to_bank_bone: Vec<Option<u16>> = skeleton
            .joint_names
            .iter()
            .map(|jn| name_to_idx.get(jn.as_str()).copied())
            .collect();
        let hip_joint_idx = skeleton
            .joint_names
            .iter()
            .position(|jn| {
                let l = jn.to_ascii_lowercase();
                l.contains("hips") || l.contains("pelvis") || l.contains("root")
            })
            .or_else(|| (skeleton.joint_names.len() > 1).then_some(1));

        // Compute global bind-pose joint positions to derive exact 2-Bone IK thigh/shin lengths!
        let n = skeleton.joint_names.len();
        let mut global_bind = vec![Mat4::IDENTITY; n];
        for j in 0..n {
            let local = skeleton.bind_local_transforms[j];
            global_bind[j] = match skeleton.parents[j] {
                Some(p) if (p as usize) < j => global_bind[p as usize] * local,
                _ => local,
            };
        }
        let bank_to_joint = |b: Option<usize>| -> Option<usize> {
            let bi = b? as u16;
            joint_to_bank_bone.iter().position(|&opt| opt == Some(bi))
        };
        let seg_len = |a: Option<usize>, b: Option<usize>| -> f32 {
            if let (Some(ja), Some(jb)) = (bank_to_joint(a), bank_to_joint(b)) {
                let pa = global_bind[ja].w_axis.truncate();
                let pb = global_bind[jb].w_axis.truncate();
                let d = (pb - pa).length();
                if d > 0.08 && d < 2.5 {
                    return d;
                }
            }
            0.42
        };
        let [r_thigh, r_knee, l_thigh, l_knee] = bank.leg_ik_bones;
        let [r_ankle, l_ankle] = bank.leg_ankle_bones;
        let leg_bone_lengths = [
            [seg_len(r_thigh, r_knee), seg_len(r_knee, r_ankle)],
            [seg_len(l_thigh, l_knee), seg_len(l_knee, l_ankle)],
        ];

        Self {
            joint_to_bank_bone,
            bind_trs: skeleton
                .bind_local_transforms
                .iter()
                .map(|m| {
                    let (scale, _, translation) = m.to_scale_rotation_translation();
                    (scale, translation)
                })
                .collect(),
            hip_joint_idx,
            wrist_joints: skeleton
                .joint_names
                .iter()
                .enumerate()
                .filter_map(|(i, name)| {
                    let name = name.to_ascii_lowercase();
                    (name.contains("wrist") || name == "hand_l" || name == "hand_r").then_some(i)
                })
                .collect(),
            leg_bone_lengths,
        }
    }
}

/// Data-driven per-bone blend weight mask resolved once by semantic bone names (replaces hardcoded indices).
#[derive(Clone, Debug)]
pub struct BoneMask {
    pub weights: Vec<f32>,
}

impl BoneMask {
    pub fn from_substrings(bone_names: &[String], weighted_substrings: &[(&str, f32)]) -> Self {
        let weights = bone_names
            .iter()
            .map(|name| {
                let lower = name.to_ascii_lowercase();
                let mut best = 0.0f32;
                for &(sub, w) in weighted_substrings {
                    if lower.contains(sub) {
                        best = best.max(w);
                    }
                }
                best
            })
            .collect();
        Self { weights }
    }
}

/// Left/Right symmetric mirror lookup table built automatically from `MotionBank::bone_names`.
#[derive(Clone, Debug)]
pub struct MirrorBoneTable {
    pub paired_bone: Vec<usize>,
    pub is_swapped: Vec<bool>,
}

impl MirrorBoneTable {
    pub fn from_bone_names(bone_names: &[String]) -> Self {
        let n = bone_names.len();
        let mut paired_bone: Vec<usize> = (0..n).collect();
        let mut is_swapped = vec![false; n];
        let lower_names: Vec<String> = bone_names.iter().map(|s| s.to_ascii_lowercase()).collect();

        let mut indices = HashMap::with_capacity(n);
        for (idx, name) in lower_names.iter().enumerate() {
            indices.entry(name.as_str()).or_insert(idx);
        }
        for (i, name) in lower_names.iter().enumerate() {
            let candidate = if name.contains("left") {
                Some(name.replacen("left", "right", 1))
            } else if name.contains("right") {
                Some(name.replacen("right", "left", 1))
            } else if let Some(base) = name.strip_suffix("_l") {
                Some(format!("{base}_r"))
            } else if let Some(base) = name.strip_suffix("_r") {
                Some(format!("{base}_l"))
            } else if let Some(base) = name.strip_prefix("l_") {
                Some(format!("r_{base}"))
            } else {
                name.strip_prefix("r_").map(|base| format!("l_{base}"))
            };
            if let Some(cand) = candidate
                && let Some(&j) = indices.get(cand.as_str())
                && j != i
            {
                paired_bone[i] = j;
                is_swapped[i] = true;
            }
        }
        Self {
            paired_bone,
            is_swapped,
        }
    }

    /// Mirror a pose across the YZ plane (flipping X translation & Y/Z quaternion twist while swapping L/R bones).
    pub fn mirror_rotations(&self, src: &[Quat], dst: &mut [Quat]) {
        let n = src.len().min(dst.len()).min(self.paired_bone.len());
        for i in 0..n {
            let q = src[self.paired_bone[i]];
            // Reflection across X=0 plane negates y and z imaginary components
            dst[i] = Quat::from_xyzw(q.x, -q.y, -q.z, q.w).normalize();
        }
    }
}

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
        for (i, &component) in p.iter().enumerate() {
            let d = (self.low[i] - component)
                .max(component - self.high[i])
                .max(0.0);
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
        let mut best_cost =
            (self.weighted_dist_sq(query, &samples[best_idx]) - continuing_bias).max(0.0);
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

    /// Tag/Range-filtered branch-and-bound 6-D PCA KD-Tree search with `PoseReselectHistory` penalty
    /// and clip-end forward runway guard (eliminates linear style-range scanning!).
    #[allow(clippy::too_many_arguments)]
    pub fn query_filtered(
        &self,
        query: &Feature24,
        samples: &[Feature24],
        current_sample: usize,
        continuing_bias: f32,
        allowed_range: Option<&Range<usize>>,
        valid_runway: &[bool],
        reselect_history: &[usize],
        exclude_near: Option<usize>,
    ) -> SearchHit {
        if self.nodes.is_empty() || samples.is_empty() {
            return SearchHit {
                sample_index: current_sample.min(samples.len().saturating_sub(1)),
                cost: 0.0,
                evaluated: 0,
            };
        }
        let q6 = self.project(query);
        let in_allowed = |idx: usize| -> bool {
            if idx >= samples.len() {
                return false;
            }
            if let Some(r) = allowed_range
                && !r.contains(&idx)
            {
                return false;
            }
            if let Some(ex) = exclude_near
                && idx.abs_diff(ex) <= 28
            {
                return false;
            }
            valid_runway.get(idx).copied().unwrap_or(true)
        };

        let mut best_idx = if in_allowed(current_sample) {
            current_sample
        } else {
            allowed_range
                .map(|r| r.start.min(samples.len() - 1))
                .unwrap_or(0)
        };
        let mut best_cost = if in_allowed(current_sample) {
            (self.weighted_dist_sq(query, &samples[best_idx]) - continuing_bias).max(0.0)
        } else {
            f32::MAX
        };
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
                    if !in_allowed(sample_idx) {
                        continue;
                    }
                    let mut c = self.weighted_dist_sq(query, &samples[sample_idx]);
                    if sample_idx == current_sample {
                        c = (c - continuing_bias).max(0.0);
                    } else if reselect_history
                        .iter()
                        .any(|&h| h != usize::MAX && sample_idx.abs_diff(h) <= 10)
                    {
                        // UE5 PoseReselectHistory penalty: prevent rapid A<->B ping-pong jumps!
                        c += 1.5;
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
    pub graph: crate::AnimationGraph,
    pub fps: f32,
    pub bone_names: Vec<String>,
    clips: Vec<(Range<usize>, String)>,
    clip_by_sample: Vec<usize>,
    style_ranges: HashMap<String, Range<usize>>,
    pub poses: Vec<MotionPose>,
    pub features: Vec<Feature24>,
    /// Precomputed per-sample cumulative local XZ root travel within each clip (for exact SkewWarp!).
    pub cumulative_root_xz: Vec<Vec2>,
    /// Per-sample safe forward runway flag (`true` if >= 36 frames remain before owning clip's end).
    pub valid_runway: Vec<bool>,
    /// Automatic Left/Right bone mirror mapping.
    pub mirror_table: MirrorBoneTable,
    /// Data-driven upper-body bone mask resolved by semantic bone names.
    pub upper_body_mask: BoneMask,
    /// Semantic leg bone indices `[right_thigh, right_knee, left_thigh, left_knee]` resolved by name for 2-Bone IK.
    pub leg_ik_bones: [Option<usize>; 4],
    /// Semantic ankle/foot bone indices `[right_ankle, left_ankle]` resolved by name for bind-pose length derivation.
    pub leg_ankle_bones: [Option<usize>; 2],
    pub kd_tree: Option<PcaKdTree>,
    pub profile: Option<CharacterProfile>,
}

impl Asset for MotionBank {
    const TYPE_NAME: &'static str = "MotionBank";
}

impl MotionBank {
    /// Validate an authored evaluation graph against this bank before replacing
    /// the current one. On failure all existing playback state remains usable.
    pub fn set_evaluation_graph(&mut self, json: &[u8]) -> Result<()> {
        self.graph.evaluation = crate::EvaluationGraph::compile(json, &self.clips)?;
        Ok(())
    }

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

        let fps = manifest.fps as f32;
        let inv_fps = 1.0 / fps.max(1.0);
        let mut cumulative_root_xz = vec![Vec2::ZERO; poses.len()];
        let mut valid_runway = vec![false; poses.len()];
        for (r, _) in &clips {
            let mut acc = Vec2::ZERO;
            let safe_end = r.end.saturating_sub(36).max(r.start + 1);
            for idx in r.clone() {
                cumulative_root_xz[idx] = acc;
                acc += poses[idx].ground_velocity * inv_fps;
                valid_runway[idx] = idx < safe_end;
            }
        }
        let mirror_table = MirrorBoneTable::from_bone_names(&manifest.bones);
        let upper_body_mask = BoneMask::from_substrings(
            &manifest.bones,
            &[
                ("spine", 0.35),
                ("chest", 0.45),
                ("shoulder", 0.85),
                ("upperarm", 1.0),
                ("arm", 0.90),
                ("neck", 0.25),
            ],
        );
        let find_bone = |needles: &[&str], side: &str, exclude: Option<usize>| -> Option<usize> {
            manifest.bones.iter().enumerate().position(|(idx, b)| {
                if exclude == Some(idx) {
                    return false;
                }
                let l = b.to_ascii_lowercase();
                let side_ok = if side == "r" {
                    l.contains("right") || l.ends_with("_r") || l.starts_with("r_")
                } else {
                    l.contains("left") || l.ends_with("_l") || l.starts_with("l_")
                };
                side_ok && needles.iter().any(|k| l.contains(k))
            })
        };
        let resolve_leg_chain = |side: &str| -> (Option<usize>, Option<usize>, Option<usize>) {
            // Works uniformly across Kimodo-SOMA (`Right leg`/`Right knee`/`Right ankle`),
            // Mixamo (`RightUpLeg`/`RightLeg`/`RightFoot`), and UE Mannequin (`thigh_r`/`calf_r`/`foot_r`).
            let explicit_knee = find_bone(&["knee", "shin", "calf", "lowerleg"], side, None);
            let thigh = find_bone(&["thigh", "upleg", "upperleg"], side, explicit_knee)
                .or_else(|| find_bone(&["leg"], side, explicit_knee));
            let knee = explicit_knee.or_else(|| find_bone(&["leg"], side, thigh));
            let ankle = find_bone(&["ankle", "foot"], side, None);
            (thigh, knee, ankle)
        };
        let (r_thigh, r_knee, r_ankle) = resolve_leg_chain("r");
        let (l_thigh, l_knee, l_ankle) = resolve_leg_chain("l");
        let leg_ik_bones = [r_thigh, r_knee, l_thigh, l_knee];
        let leg_ankle_bones = [r_ankle, l_ankle];

        let graph = crate::AnimationGraph::load(dir, &manifest.bones, profile.as_ref(), &clips)?;
        let mut bank = Self {
            graph,
            clip_by_sample: vec![0; poses.len()],
            style_ranges: HashMap::new(),
            fps,
            bone_names: manifest.bones,
            clips,
            poses,
            features,
            cumulative_root_xz,
            valid_runway,
            mirror_table,
            upper_body_mask,
            leg_ik_bones,
            leg_ankle_bones,
            kd_tree,
            profile,
        };
        // Compile the same prefix policy once, including low-motion fallback.
        let mut healthy = HashMap::new();
        for (index, (range, name)) in bank.clips.iter().enumerate() {
            bank.clip_by_sample[range.clone()].fill(index);
            let valid = bank.clip_has_active_leg_motion(range.clone());
            for end in name
                .match_indices('_')
                .map(|(i, _)| i)
                .chain(std::iter::once(name.len()))
            {
                let key = &name[..end];
                let append = |m: &mut HashMap<String, Range<usize>>| {
                    let r = m.entry(key.to_owned()).or_insert_with(|| range.clone());
                    r.end = range.end;
                };
                append(&mut bank.style_ranges);
                if valid || key == "idle" {
                    append(&mut healthy);
                }
            }
        }
        bank.style_ranges.extend(healthy);
        Ok(bank)
    }

    /// Exact remaining authored root translation over `remaining_s` from `sample_idx` using
    /// the precomputed `cumulative_root_xz` table (for UE5 `ToRootSyncSpace` SkewWarp!).
    pub fn remaining_authored_travel(
        &self,
        sample_idx: usize,
        remaining_s: f32,
        world_rot: Quat,
    ) -> Vec3 {
        if self.cumulative_root_xz.is_empty() {
            return Vec3::ZERO;
        }
        let range = self.clip_range_of(sample_idx);
        let s = sample_idx.clamp(range.start, range.end.saturating_sub(1));
        let steps = (remaining_s.max(0.0) * self.fps).round() as usize;
        let e = (s + steps).min(range.end.saturating_sub(1));
        let delta_xz = self.cumulative_root_xz[e] - self.cumulative_root_xz[s];
        world_rot * Vec3::new(delta_xz.x, 0.0, delta_xz.y)
    }

    /// Find clip range owning `sample_idx`.
    pub fn clip_range_of(&self, sample_idx: usize) -> Range<usize> {
        self.clip_by_sample
            .get(sample_idx)
            .map(|&i| self.clips[i].0.clone())
            .unwrap_or(0..self.poses.len())
    }

    pub fn clips(&self) -> &[(Range<usize>, String)] {
        &self.clips
    }

    /// Return the combined contiguous sample range of healthy clips matching `prefix`
    /// (e.g. `"run"`, `"strafe-left"`, `"jog-right"`, `"backward"`, `"idle"`, `"slow-walk"`, `"walk"`, `"start"`, `"stop"`).
    /// Automatically skips degenerate low-motion locomotion clips (such as `run_41`, whose knee swing is < 15 deg).
    pub fn sample_range_by_prefix(&self, prefix: &str) -> Option<Range<usize>> {
        self.style_ranges
            .get(prefix)
            .filter(|r| !r.is_empty())
            .cloned()
    }

    /// Check that a locomotion clip actually bends its knees dynamically across the cycle
    /// using semantically resolved knee channels (`leg_ik_bones[1]` and `leg_ik_bones[3]`).
    fn clip_has_active_leg_motion(&self, range: Range<usize>) -> bool {
        let (Some(rk_idx), Some(lk_idx)) = (self.leg_ik_bones[1], self.leg_ik_bones[3]) else {
            return true;
        };
        let mut rk_min = f32::MAX;
        let mut rk_max = 0.0f32;
        let mut lk_min = f32::MAX;
        let mut lk_max = 0.0f32;
        for p in &self.poses[range.start.min(self.poses.len())..range.end.min(self.poses.len())] {
            if let Some(&q) = p.rotations.get(rk_idx) {
                let deg = (2.0 * q.w.abs().clamp(0.0, 1.0).acos()).to_degrees();
                rk_min = rk_min.min(deg);
                rk_max = rk_max.max(deg);
            }
            if let Some(&q) = p.rotations.get(lk_idx) {
                let deg = (2.0 * q.w.abs().clamp(0.0, 1.0).acos()).to_degrees();
                lk_min = lk_min.min(deg);
                lk_max = lk_max.max(deg);
            }
        }
        (rk_max - rk_min) >= 20.0 && (lk_max - lk_min) >= 20.0
    }
}
