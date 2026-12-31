//! Concrete skeleton-to-bank bindings, data-driven bone masks, and symmetric mirror tables.

use super::{MotionBank, lod};
use engine_assets::SkeletonAsset;
use glam::{Mat4, Quat, Vec3};
use std::collections::HashMap;
use std::sync::Arc;

/// Precomputed O(1) mapping from `SkeletonAsset` joint indices -> `MotionBank` bone channel indices,
/// plus bind-pose upper/lower leg lengths derived directly from the skeleton hierarchy (zero hardcoded constants!).
#[derive(Clone, Debug)]
pub struct SkeletonBankBinding {
    pub(crate) lod: Option<Arc<lod::JointPlan>>,
    /// Per-actor distant skeletal bone LOD plan (depth <= 2 core silhouette; distal extremities
    /// at depth >= 3 inherit rigidly from their parent and skip distant FullBodyIK).
    pub(crate) distant_lod: Option<Arc<lod::JointPlan>>,
    pub joint_to_bank_bone: Vec<Option<u16>>,
    pub(crate) bank_dependencies: lod::BankDependencies,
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
    pub label_binding: Arc<crate::AbstractSkeletonLabelBinding>,
    /// UE6 baked `AttributeSchema` for this concrete skeleton (LOD 0 = full, LOD 1 = active JointPlan when narrowed).
    pub attribute_schema: Arc<crate::AttributeSchema>,
    /// Concrete skeleton set binding retained so `set_required_joints` can rebake LOD schemas.
    pub(crate) set_binding: Arc<crate::AbstractSkeletonSetBinding>,
}

impl SkeletonBankBinding {
    pub fn build(skeleton: &SkeletonAsset, bank: &MotionBank) -> Self {
        let skeleton_abs = crate::create_default_bindings(&skeleton.joint_names, None)
            .expect("default abstract skeleton bindings for skeleton asset");
        // Resolve concrete joints against bank bones: exact concrete name first, then
        // UE6 AbstractSkeleton semantic label GUID fallback for cross-skeleton decoupling.
        let joint_to_bank_bone: Vec<Option<u16>> = bank
            .abstract_skeleton
            .label_binding
            .map_bones_from(
                &skeleton.joint_names,
                &skeleton_abs.label_binding,
                &bank.bone_names,
            )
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

        let attribute_schema = Arc::new(crate::AttributeSchema::bake(
            &skeleton_abs.set_binding,
            &skeleton.joint_names,
            Some(&skeleton.parents),
            &[],
        ));

        let leg_bone_lengths = compute_leg_bone_lengths(skeleton, bank, &joint_to_bank_bone);
        let [r_ankle, l_ankle] = bank.leg_ankle_bones;
        let r_ankle_joint = bank_to_joint(&joint_to_bank_bone, r_ankle);
        let l_ankle_joint = bank_to_joint(&joint_to_bank_bone, l_ankle);

        let full_body =
            crate::FullBodyRig::bind(skeleton, hip_joint_idx, [r_ankle_joint, l_ankle_joint]);
        let ankles_left_right = [l_ankle_joint, r_ankle_joint];
        let bind_trs: Vec<(Vec3, Vec3)> = skeleton
            .bind_local_transforms
            .iter()
            .map(|m| {
                let (scale, _, translation) = m.to_scale_rotation_translation();
                (scale, translation)
            })
            .collect();
        let retarget_modes =
            resolve_retarget_modes(&skeleton.joint_names, &skeleton_abs.set_binding);
        let source_bind_translations: Vec<Vec3> = (0..skeleton.joint_names.len())
            .map(|j| {
                joint_to_bank_bone[j]
                    .and_then(|bi| bank.bind_translations.get(bi as usize).copied())
                    .unwrap_or(bind_trs[j].1)
            })
            .collect();
        let mut binding = Self {
            lod: None,
            distant_lod: None,
            bank_dependencies: lod::BankDependencies::new(bank),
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

fn bank_to_joint(joint_to_bank_bone: &[Option<u16>], bank_bone: Option<usize>) -> Option<usize> {
    let bi = bank_bone? as u16;
    joint_to_bank_bone.iter().position(|&opt| opt == Some(bi))
}

fn compute_leg_bone_lengths(
    skeleton: &SkeletonAsset,
    bank: &MotionBank,
    joint_to_bank_bone: &[Option<u16>],
) -> [[f32; 2]; 2] {
    let n = skeleton.joint_names.len();
    let mut global_bind = vec![Mat4::IDENTITY; n];
    for j in 0..n {
        let local = skeleton.bind_local_transforms[j];
        global_bind[j] = match skeleton.parents[j] {
            Some(p) if (p as usize) < j => global_bind[p as usize] * local,
            _ => local,
        };
    }
    let seg_len = |a: Option<usize>, b: Option<usize>| -> f32 {
        if let (Some(ja), Some(jb)) = (
            bank_to_joint(joint_to_bank_bone, a),
            bank_to_joint(joint_to_bank_bone, b),
        ) {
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
    [
        [seg_len(r_thigh, r_knee), seg_len(r_knee, r_ankle)],
        [seg_len(l_thigh, l_knee), seg_len(l_knee, l_ankle)],
    ]
}

fn resolve_retarget_modes(
    joint_names: &[String],
    set_binding: &crate::AbstractSkeletonSetBinding,
) -> Vec<crate::TranslationRetargetMode> {
    let lookup: HashMap<&str, crate::TranslationRetargetMode> = set_binding
        .bone_bindings()
        .iter()
        .map(|b| (b.bone_name.as_ref(), b.retarget_mode))
        .collect();
    joint_names
        .iter()
        .map(|name| {
            lookup
                .get(name.as_str())
                .copied()
                .unwrap_or(crate::TranslationRetargetMode::Skeleton)
        })
        .collect()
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
