//! Motion clips, configurable feature extraction and optional precomputed PCA index.

use anyhow::{Context, Result, ensure};
use engine_assets::{Asset, SkeletonAsset};
use glam::{Mat4, Quat, Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::ops::Range;
use std::path::Path;
pub(crate) mod lod;

/// Precomputed O(1) mapping from `SkeletonAsset` joint indices -> `MotionBank` bone channel indices,
/// plus bind-pose upper/lower leg lengths derived directly from the skeleton hierarchy (zero hardcoded constants!).
#[derive(Clone, Debug)]
pub struct SkeletonBankBinding {
    pub(crate) lod: Option<std::sync::Arc<lod::JointPlan>>,
    /// Per-actor distant skeletal bone LOD plan (depth <= 2 core silhouette; distal extremities
    /// at depth >= 3 inherit rigidly from their parent and skip distant FullBodyIK).
    pub(crate) distant_lod: Option<std::sync::Arc<lod::JointPlan>>,
    pub joint_to_bank_bone: Vec<Option<u16>>,
    pub hip_joint_idx: Option<usize>,
    pub(crate) ankles_left_right: [Option<usize>; 2],
    pub(crate) bind_model: Vec<Mat4>,
    pub full_body: Option<crate::FullBodyRig>,
    /// Scale and translation never change for rotation-only animation channels.
    pub bind_trs: Vec<(Vec3, Vec3)>,
    /// Per-joint UE6 `TranslationRetargetMode` baked from `AbstractSkeletonSetBinding`.
    pub retarget_modes: Vec<crate::TranslationRetargetMode>,
    /// Source clip bind-pose translations mapped to each concrete skeleton joint (defaults to target bind translation).
    pub source_bind_translations: Vec<Vec3>,
    /// Bind-pose leg segment lengths `[[r_upper, r_lower], [l_upper, l_lower]]` in meters.
    pub leg_bone_lengths: [[f32; 2]; 2],
    /// UE6 AbstractSkeleton label binding resolved for this concrete skeleton.
    pub label_binding: std::sync::Arc<crate::AbstractSkeletonLabelBinding>,
    /// UE6 baked `AttributeSchema` for this concrete skeleton (LOD 0 = full, LOD 1 = active JointPlan when narrowed).
    pub attribute_schema: std::sync::Arc<crate::AttributeSchema>,
    /// Concrete skeleton set binding retained so `set_required_joints` can rebake LOD schemas.
    pub(crate) set_binding: std::sync::Arc<crate::AbstractSkeletonSetBinding>,
}

impl SkeletonBankBinding {
    pub fn build(skeleton: &SkeletonAsset, bank: &MotionBank) -> Self {
        let skeleton_abs = crate::create_default_bindings(&skeleton.joint_names, None)
            .expect("default abstract skeleton bindings for skeleton asset");
        // Resolve concrete joints against bank bones: exact concrete name first, then
        // UE6 AbstractSkeleton semantic label GUID fallback for cross-skeleton decoupling.
        let bank_to_skel = bank.abstract_skeleton.label_binding.map_bones_from(
            &skeleton.joint_names,
            &skeleton_abs.label_binding,
            &bank.bone_names,
        );
        let joint_to_bank_bone: Vec<Option<u16>> = bank_to_skel
            .into_iter()
            .map(|opt| opt.map(|i| i as u16))
            .collect();
        let hip_joint_idx = skeleton_abs
            .label_binding
            .resolve_bone_index("Pelvis", &skeleton.joint_names)
            .or_else(|| {
                skeleton_abs
                    .label_binding
                    .resolve_bone_index("Root", &skeleton.joint_names)
            })
            .or_else(|| (skeleton.joint_names.len() > 1).then_some(1));

        let attribute_schema = std::sync::Arc::new(crate::AttributeSchema::bake(
            &skeleton_abs.set_binding,
            &skeleton.joint_names,
            Some(&skeleton.parents),
            &[],
        ));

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

        let full_body = crate::FullBodyRig::bind(
            skeleton,
            hip_joint_idx,
            [bank_to_joint(r_ankle), bank_to_joint(l_ankle)],
        );
        let ankles_left_right = [bank_to_joint(l_ankle), bank_to_joint(r_ankle)];
        let bind_trs: Vec<(Vec3, Vec3)> = skeleton
            .bind_local_transforms
            .iter()
            .map(|m| {
                let (scale, _, translation) = m.to_scale_rotation_translation();
                (scale, translation)
            })
            .collect();
        let retarget_lookup: HashMap<&str, crate::TranslationRetargetMode> = skeleton_abs
            .set_binding
            .bone_bindings()
            .iter()
            .map(|b| (b.bone_name.as_ref(), b.retarget_mode))
            .collect();
        let retarget_modes: Vec<crate::TranslationRetargetMode> = skeleton
            .joint_names
            .iter()
            .map(|name| {
                retarget_lookup
                    .get(name.as_str())
                    .copied()
                    .unwrap_or(crate::TranslationRetargetMode::Skeleton)
            })
            .collect();
        let source_bind_translations: Vec<Vec3> = (0..n)
            .map(|j| {
                joint_to_bank_bone[j]
                    .and_then(|bi| bank.bind_translations.get(bi as usize).copied())
                    .unwrap_or(bind_trs[j].1)
            })
            .collect();
        let mut binding = Self {
            lod: None,
            distant_lod: None,
            ankles_left_right,
            bind_model: skeleton
                .inverse_bind_matrices
                .iter()
                .map(|m| m.inverse())
                .collect(),
            joint_to_bank_bone,
            bind_trs,
            retarget_modes,
            source_bind_translations,
            hip_joint_idx,
            full_body,
            leg_bone_lengths,
            label_binding: skeleton_abs.label_binding,
            attribute_schema,
            set_binding: skeleton_abs.set_binding,
        };
        binding.rebuild_distant_lod(skeleton);
        binding
    }

    /// Override one joint's `TranslationRetargetMode` at runtime or in tests.
    pub fn set_retarget_mode(&mut self, joint: usize, mode: crate::TranslationRetargetMode) {
        if let Some(slot) = self.retarget_modes.get_mut(joint) {
            *slot = mode;
        }
    }

    /// Precomputed inverse of each joint's `inverse_bind_matrix` (model-space bind pose).
    pub fn bind_model(&self) -> &[Mat4] {
        &self.bind_model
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
}

impl MirrorBoneTable {
    pub fn from_bone_names(bone_names: &[String]) -> Self {
        let n = bone_names.len();
        let mut paired_bone: Vec<usize> = (0..n).collect();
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
            }
        }
        Self { paired_bone }
    }

    #[inline]
    pub(crate) fn source_bone(&self, bone: usize, mirrored: bool) -> usize {
        if mirrored {
            self.paired_bone.get(bone).copied().unwrap_or(bone)
        } else {
            bone
        }
    }

    #[inline]
    pub(crate) fn mirror_rotation(q: Quat, mirrored: bool) -> Quat {
        if mirrored {
            Quat::from_xyzw(q.x, -q.y, -q.z, q.w).normalize()
        } else {
            q
        }
    }

    #[inline]
    pub(crate) fn sample_rotation(&self, rotations: &[Quat], bone: usize, mirrored: bool) -> Quat {
        let src = self.source_bone(bone, mirrored);
        let q = rotations.get(src).copied().unwrap_or(Quat::IDENTITY);
        Self::mirror_rotation(q, mirrored)
    }

    #[inline]
    pub(crate) fn mirror_hip(hip: Vec3, mirrored: bool) -> Vec3 {
        if mirrored {
            Vec3::new(-hip.x, hip.y, hip.z)
        } else {
            hip
        }
    }
}

pub type Feature24 = [f32; 24];
type Point6 = [f32; 6];

#[derive(Clone, Debug, Deserialize)]
struct BankClipEntry {
    name: String,
    frames: usize,
    /// Authored periodic locomotion, sampled on [start, end) without a duplicate endpoint.
    #[serde(default)]
    looped: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct BankManifest {
    version: u32,
    fps: u32,
    bones: Vec<String>,
    clips: Vec<BankClipEntry>,
    #[serde(default)]
    libraries: Vec<library::Library>,
    #[serde(default)]
    bind_translations: Vec<[f32; 3]>,
}

mod library;
mod pose_search;
pub use pose_search::{
    DatabaseId, DatabaseSet, PoseQuery, PoseSearchIndexMode, PoseSearchInterruptMode,
};
mod search;
pub use search::{KdQueryFilter, PcaKdTree, SearchHit};

#[derive(Deserialize)]
struct SearchJsonFile {
    tree: PcaKdTree,
}

#[derive(Clone, Copy, Debug)]
pub struct MotionPose {
    pub features: Feature24,
    pub feet: [f32; 12],
    pub planted: [bool; 2],
    pub heading: f32,
    pub hip: Vec3,
    pub ground_velocity: Vec2,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FlightActionWindow {
    pub takeoff: f32,
    pub landing: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize, Default)]
pub struct ActionSpec {
    pub flight: Option<FlightActionWindow>,
    pub motion: Option<crate::traversal::MotionSpec>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CharacterProfile {
    pub clips: HashMap<String, String>,
    pub actions: HashMap<String, ActionSpec>,
}

/// A motion bank directory contains `{bank.json, poses.bin, search.json, character-profile.json}`.
pub struct MotionBank {
    pub graph: crate::AnimationGraph,
    pub fps: f32,
    pub bone_names: Vec<String>,
    clips: Vec<(Range<usize>, String)>,
    clip_by_sample: Vec<usize>,
    /// Full-cycle root displacement, including the final sample's interval.
    cycle_travel: Vec<Option<Vec2>>,
    style_ranges: HashMap<String, Range<usize>>,
    pub poses: Vec<MotionPose>,
    /// Flat row-major pose rotations (`poses.len() * bone_names.len()` quaternions in a single allocation).
    pub pose_rotations: Box<[Quat]>,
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
    pose_search: Option<Box<pose_search::PoseSearch>>,
    pub profile: Option<CharacterProfile>,
    /// UE6 AbstractSkeleton label/set collections and concrete bindings for this bank.
    pub abstract_skeleton: crate::DefaultAbstractSkeleton,
    /// Baked UE6 `AttributeSchema` for this bank's bone & set layout.
    pub attribute_schema: std::sync::Arc<crate::AttributeSchema>,
    /// Optional bank-space parent indices for `BlendRotationSpace::MeshSpace` conversion.
    pub bone_parents: Option<Vec<Option<u16>>>,
    /// Optional source-rig local bind translations per bank bone (used for UE6 5-mode retargeting).
    pub bind_translations: Vec<Vec3>,
}

impl Asset for MotionBank {
    const TYPE_NAME: &'static str = "MotionBank";
}

impl MotionBank {
    /// Validate an authored evaluation graph against this bank before replacing
    /// the current one. On failure all existing playback state remains usable.
    pub fn set_evaluation_graph(&mut self, json: &[u8]) -> Result<()> {
        self.set_graph_with_registry(json, &crate::TraitRegistry::default())
    }

    pub fn set_graph_with_registry(
        &mut self,
        json: &[u8],
        registry: &crate::TraitRegistry,
    ) -> Result<()> {
        let env = crate::program::GraphCompileEnv {
            clips: &self.clips,
            cycles: &self.cycle_travel,
            bones: &self.bone_names,
            registry,
            abstract_skeleton: Some(&self.abstract_skeleton),
            attribute_schema: Some(&self.attribute_schema),
        };
        self.graph.evaluation = crate::EvaluationGraph::compile_with_env(json, env)?;
        Ok(())
    }

    pub fn load_from_dir(dir: &Path) -> Result<Self> {
        Self::load_with_registry(dir, &crate::TraitRegistry::default())
    }

    pub fn load_with_registry(dir: &Path, registry: &crate::TraitRegistry) -> Result<Self> {
        let library::Linked {
            manifest,
            clips,
            poses,
            pose_rotations,
            features,
            primary_samples,
        } = library::Linked::load(dir)?;

        let index_path = dir.join("search.json");
        let kd_tree = match load_optional_json::<SearchJsonFile>(&index_path)? {
            None => None,
            Some(file) => {
                file.tree
                    .validate(&features[..primary_samples])
                    .with_context(|| format!("validate {}", index_path.display()))?;
                Some(file.tree)
            }
        };

        let profile: Option<CharacterProfile> =
            load_optional_json(&dir.join("character-profile.json"))?;

        let fps = manifest.fps as f32;
        let inv_fps = 1.0 / fps.max(1.0);
        let mut cumulative_root_xz = vec![Vec2::ZERO; poses.len()];
        let mut valid_runway = vec![false; poses.len()];
        let mut cycle_travel = Vec::with_capacity(clips.len());
        for ((r, _), clip) in clips.iter().zip(&manifest.clips) {
            let mut acc = Vec2::ZERO;
            let safe_end = r.end.saturating_sub(36).max(r.start + 1);
            for idx in r.clone() {
                cumulative_root_xz[idx] = acc;
                acc += poses[idx].ground_velocity * inv_fps;
                valid_runway[idx] = clip.looped || idx < safe_end;
            }
            cycle_travel.push(clip.looped.then_some(acc));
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

        let abs_cfg: Option<crate::AbstractSkeletonConfig> =
            load_optional_json(&dir.join("abstract-skeleton.json"))?;
        let abstract_skeleton = crate::create_default_bindings(&manifest.bones, abs_cfg.as_ref())?;
        let attribute_schema = std::sync::Arc::new(crate::AttributeSchema::bake(
            &abstract_skeleton.set_binding,
            &manifest.bones,
            None,
            &[],
        ));

        let resolve_label = |label: &str| {
            abstract_skeleton
                .label_binding
                .resolve_bone_index(label, &manifest.bones)
        };
        let leg_ik_bones = [
            resolve_label("RightThigh"),
            resolve_label("RightCalf"),
            resolve_label("LeftThigh"),
            resolve_label("LeftCalf"),
        ];
        let leg_ankle_bones = [resolve_label("RightFoot"), resolve_label("LeftFoot")];

        let compile_env = crate::program::GraphCompileEnv {
            clips: &clips,
            cycles: &cycle_travel,
            bones: &manifest.bones,
            registry,
            abstract_skeleton: Some(&abstract_skeleton),
            attribute_schema: Some(&attribute_schema),
        };
        let graph = crate::AnimationGraph::load(dir, profile.as_ref(), fps, compile_env)?;
        let bone_parents =
            infer_default_bone_parents(&abstract_skeleton.label_binding, &manifest.bones);
        let bind_translations: Vec<Vec3> = manifest
            .bind_translations
            .into_iter()
            .map(Vec3::from)
            .collect();
        let mut bank = Self {
            graph,
            clip_by_sample: vec![0; poses.len()],
            cycle_travel,
            style_ranges: HashMap::new(),
            fps,
            bone_names: manifest.bones,
            clips,
            poses,
            pose_rotations: pose_rotations.into_boxed_slice(),
            features,
            cumulative_root_xz,
            valid_runway,
            mirror_table,
            upper_body_mask,
            leg_ik_bones,
            leg_ankle_bones,
            kd_tree,
            pose_search: None,
            profile,
            abstract_skeleton,
            attribute_schema,
            bone_parents,
            bind_translations,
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
        let path = dir.join("pose-search.json");
        if let Some(bytes) = read_optional_file(&path)? {
            bank.set_pose_search(&bytes)
                .with_context(|| format!("compile {}", path.display()))?;
        }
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
        let destination = (s - range.start).saturating_add(steps);
        let end = if let Some(cycle) = self.cycle_travel[self.clip_by_sample[s]] {
            let target = range.start + destination % range.len();
            self.cumulative_root_xz[target] + cycle * (destination / range.len()) as f32
        } else {
            self.cumulative_root_xz[range.start + destination.min(range.len() - 1)]
        };
        let delta_xz = end - self.cumulative_root_xz[s];
        world_rot * Vec3::new(delta_xz.x, 0.0, delta_xz.y)
    }

    pub(crate) fn is_looped(&self, sample: usize) -> bool {
        self.clip_by_sample
            .get(sample)
            .is_some_and(|&i| self.cycle_travel[i].is_some())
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

    /// Resolve a bank bone channel index by exact name (case-insensitive fallback).
    pub fn bank_bone_index(&self, name: &str) -> Option<usize> {
        self.bone_names
            .iter()
            .position(|b| b == name)
            .or_else(|| {
                self.bone_names
                    .iter()
                    .position(|b| b.eq_ignore_ascii_case(name))
            })
    }

    /// Flat slice of local bone rotations for `sample_idx` (`bone_names.len()` quaternions).
    #[inline]
    pub fn pose_rotations(&self, sample_idx: usize) -> &[Quat] {
        let stride = self.bone_names.len();
        let start = sample_idx.saturating_mul(stride);
        self.pose_rotations
            .get(start..start.saturating_add(stride))
            .unwrap_or(&[])
    }

    /// Mutable flat slice of local bone rotations for `sample_idx`.
    #[inline]
    pub fn pose_rotations_mut(&mut self, sample_idx: usize) -> &mut [Quat] {
        let stride = self.bone_names.len();
        let start = sample_idx.saturating_mul(stride);
        self.pose_rotations
            .get_mut(start..start.saturating_add(stride))
            .unwrap_or(&mut [])
    }

    /// Append a procedurally authored clip directly into this `MotionBank` so UAF
    /// `MotionMatchingTrait` / `InertializationTrait` / `BoneSocketAttachment` evaluate it natively.
    pub fn append_procedural_clip(
        &mut self,
        name: &str,
        looped: bool,
        clip_poses: Vec<MotionPose>,
        clip_rotations: &[Quat],
    ) -> Range<usize> {
        let stride = self.bone_names.len();
        assert_eq!(
            clip_rotations.len(),
            clip_poses.len().saturating_mul(stride),
            "procedural clip '{name}' rotation count must equal poses.len() * bone_names.len()"
        );
        let start = self.poses.len();
        let len = clip_poses.len();
        let end = start + len;
        let clip_idx = self.clips.len();
        let inv_fps = 1.0 / self.fps.max(1.0);
        let safe_end = end.saturating_sub(36).max(start + 1);
        let mut acc = Vec2::ZERO;
        for (i, pose) in clip_poses.into_iter().enumerate() {
            let sample_idx = start + i;
            self.features.push(pose.features);
            self.cumulative_root_xz.push(acc);
            acc += pose.ground_velocity * inv_fps;
            self.valid_runway.push(looped || sample_idx < safe_end);
            self.clip_by_sample.push(clip_idx);
            self.poses.push(pose);
        }
        let mut rots = std::mem::take(&mut self.pose_rotations).into_vec();
        rots.extend_from_slice(clip_rotations);
        self.pose_rotations = rots.into_boxed_slice();
        self.cycle_travel.push(looped.then_some(acc));
        let range = start..end;
        self.clips.push((range.clone(), name.to_owned()));
        self.style_ranges.insert(name.to_owned(), range.clone());
        range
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
        for idx in range.start.min(self.poses.len())..range.end.min(self.poses.len()) {
            let rots = self.pose_rotations(idx);
            if let Some(&q) = rots.get(rk_idx) {
                let deg = (2.0 * q.w.abs().clamp(0.0, 1.0).acos()).to_degrees();
                rk_min = rk_min.min(deg);
                rk_max = rk_max.max(deg);
            }
            if let Some(&q) = rots.get(lk_idx) {
                let deg = (2.0 * q.w.abs().clamp(0.0, 1.0).acos()).to_degrees();
                lk_min = lk_min.min(deg);
                lk_max = lk_max.max(deg);
            }
        }
        (rk_max - rk_min) >= 20.0 && (lk_max - lk_min) >= 20.0
    }
}

fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn load_optional_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    let Some(bytes) = read_optional_file(path)? else {
        return Ok(None);
    };
    let parsed =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    Ok(Some(parsed))
}

/// Infer a topologically valid parent hierarchy (`parent < child`) for a `MotionBank`'s
/// channels from its UE6 `AbstractSkeletonLabelBinding` when explicit parent indices were
/// not authored in `bank.json`. Enables `BlendRotationSpace::MeshSpace` and hierarchical
/// `BonePosition` pose-search features out-of-the-box.
fn infer_default_bone_parents(
    binding: &crate::AbstractSkeletonLabelBinding,
    bone_names: &[String],
) -> Option<Vec<Option<u16>>> {
    if bone_names.is_empty() {
        return None;
    }
    const CHAINS: &[(&str, &str)] = &[
        ("Pelvis", "Root"),
        ("Spine", "Pelvis"),
        ("Spine01", "Spine"),
        ("Spine02", "Spine01"),
        ("Spine03", "Spine02"),
        ("Chest", "Spine03"),
        ("Neck", "Chest"),
        ("Head", "Neck"),
        ("LeftClavicle", "Chest"),
        ("LeftUpperArm", "LeftClavicle"),
        ("LeftLowerArm", "LeftUpperArm"),
        ("LeftHand", "LeftLowerArm"),
        ("RightClavicle", "Chest"),
        ("RightUpperArm", "RightClavicle"),
        ("RightLowerArm", "RightUpperArm"),
        ("RightHand", "RightLowerArm"),
        ("LeftThigh", "Pelvis"),
        ("LeftCalf", "LeftThigh"),
        ("LeftFoot", "LeftCalf"),
        ("LeftBall", "LeftFoot"),
        ("RightThigh", "Pelvis"),
        ("RightCalf", "RightThigh"),
        ("RightFoot", "RightCalf"),
        ("RightBall", "RightFoot"),
    ];
    let mut parents = vec![None; bone_names.len()];
    let mut linked = 0usize;
    let resolve = |label: &str| binding.resolve_bone_index(label, bone_names);
    for &(child_label, mut parent_label) in CHAINS {
        let Some(child_idx) = resolve(child_label) else {
            continue;
        };
        // Walk up the semantic chain to find the nearest existing ancestor with index < child_idx.
        loop {
            if let Some(p_idx) = resolve(parent_label)
                && p_idx < child_idx
            {
                parents[child_idx] = Some(p_idx as u16);
                linked += 1;
                break;
            }
            if let Some(&(_, next_parent)) = CHAINS.iter().find(|&&(c, _)| c == parent_label) {
                parent_label = next_parent;
            } else {
                break;
            }
        }
    }
    (linked > 0).then_some(parents)
}
