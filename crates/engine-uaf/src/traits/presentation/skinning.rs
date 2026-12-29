//! Pure forward-kinematics, 5-mode translation retargeting, shortest-arc display nlerp,
//! and skin-matrix palette generation.

use super::CompactPose;
use crate::SkeletonBankBinding;
use crate::motion_bank::lod::JointPlan;
use engine_assets::SkeletonAsset;
use glam::{Mat4, Quat, Vec3};

/// Bake a pose without contact constraints, reusing the caller's model-space scratch.
pub fn bake_skin_matrices_bound(
    skeleton: &SkeletonAsset,
    binding: &SkeletonBankBinding,
    pose: &CompactPose,
    global_scratch: &mut [Mat4],
    out: &mut [Mat4],
) {
    let n = skeleton
        .joint_names
        .len()
        .min(out.len())
        .min(global_scratch.len());
    let model = &mut global_scratch[..n];
    let lod = binding
        .lod
        .as_deref()
        .filter(|_| n == skeleton.joint_names.len());
    forward_kinematics(skeleton, binding, pose, model, lod);
    skin_palette(skeleton, model, out, lod);
}

/// Shortest-arc normalized linear interpolation between two unit quaternions (`nlerp`).
/// Aligns hemisphere (`dot < 0`) and normalizes so `Mat4::from_scale_rotation_translation`
/// never receives a shrunken non-unit quaternion on throttled interpolation frames.
#[inline]
fn nlerp_shortest(a: Quat, b: Quat, alpha: f32) -> Quat {
    let target = if a.dot(b) < 0.0 { -b } else { b };
    let q = a.lerp(target, alpha);
    if q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        a.normalize()
    }
}

#[inline]
pub(super) fn local_matrix(
    skeleton: &SkeletonAsset,
    binding: &SkeletonBankBinding,
    pose: &CompactPose,
    j: usize,
) -> Mat4 {
    let hip_j = binding.hip_joint_idx;
    let bind_local = skeleton.bind_local_transforms[j];
    if let Some(b_idx) = binding.joint_to_bank_bone.get(j).copied().flatten()
        && let Some(&anim_q) = pose.rotations.get(b_idx as usize)
    {
        let (mut s, target_bind_t) = binding.bind_trs[j];
        let source_bind_t = binding
            .source_bind_translations
            .get(j)
            .copied()
            .unwrap_or(target_bind_t);
        let mode = binding
            .retarget_modes
            .get(j)
            .copied()
            .unwrap_or(crate::TranslationRetargetMode::Skeleton);
        let mut authored_t = source_bind_t;
        let mut additive_offset = Vec3::ZERO;
        if let Some((offset, scale)) = pose.values.transform(b_idx as usize) {
            s *= scale;
            additive_offset = offset;
            authored_t += offset;
        }
        let mut hip_delta = Vec3::ZERO;
        if hip_j == Some(j) {
            // Use the rig's own hip height for long vertical offsets (slides and climbs).
            // A constant 25 cm limit left low poses visibly floating above the ground.
            let limit = source_bind_t.length().max(target_bind_t.length()).max(0.35);
            hip_delta = pose.hip.clamp_length_max(limit);
            authored_t += hip_delta;
        }
        let t = match mode {
            crate::TranslationRetargetMode::Skeleton => {
                // Keep target skeleton bind proportions while preserving explicit hip / additive channels.
                target_bind_t + additive_offset + hip_delta
            }
            crate::TranslationRetargetMode::AnimationScaled
            | crate::TranslationRetargetMode::OrientAndScale
                if source_bind_t.length_squared() <= 1e-10 =>
            {
                target_bind_t + (authored_t - source_bind_t)
            }
            other => other.apply(authored_t, source_bind_t, target_bind_t),
        };
        Mat4::from_scale_rotation_translation(s, anim_q, t)
    } else {
        bind_local
    }
}

pub(super) fn forward_kinematics(
    skeleton: &SkeletonAsset,
    binding: &SkeletonBankBinding,
    pose: &CompactPose,
    global_scratch: &mut [Mat4],
    lod: Option<&JointPlan>,
) {
    let count = global_scratch.len();
    let mut solve = |j: usize| {
        let local = local_matrix(skeleton, binding, pose, j);
        global_scratch[j] = match skeleton.parents[j] {
            Some(p) if (p as usize) < j => global_scratch[p as usize] * local,
            _ => local,
        };
    };
    if let Some(lod) = lod {
        for &j in &lod.joints {
            solve(j);
        }
    } else {
        (0..count).for_each(solve);
    }
}

pub(super) fn skin_palette(
    skeleton: &SkeletonAsset,
    model: &[Mat4],
    out: &mut [Mat4],
    lod: Option<&JointPlan>,
) {
    if let Some(plan) = lod {
        for &j in &plan.joints {
            out[j] = model[j] * skeleton.inverse_bind_matrices[j];
        }
        // Bind-relative motion of an omitted chain is exactly the skin
        // transform of its retained ancestor. Never expose worker scratch.
        for &(j, parent) in &plan.inherited {
            out[j] = out[parent];
        }
        return;
    }
    for ((matrix, global), inverse) in out
        .iter_mut()
        .zip(model)
        .zip(&skeleton.inverse_bind_matrices)
    {
        *matrix = *global * *inverse;
    }
}

pub(super) fn display_pose<'a>(
    blended: &'a mut CompactPose,
    previous: &'a CompactPose,
    current: &'a CompactPose,
    alpha: f32,
    lod: Option<&JointPlan>,
) -> &'a CompactPose {
    if alpha >= 1.0 {
        current
    } else {
        blended.hip = previous.hip.lerp(current.hip, alpha);
        blended.values.clone_from(&current.values);
        blended
            .values
            .interpolate(&previous.values, |_| alpha, false);
        if let Some(plan) = lod {
            let from = &previous.rotations;
            let to = &current.rotations;
            blended.rotations.resize(to.len(), Quat::IDENTITY);
            for &channel in &plan.channels {
                blended.rotations[channel] = nlerp_shortest(from[channel], to[channel], alpha);
            }
        } else {
            blended.rotations.clear();
            blended.rotations.extend(
                previous
                    .rotations
                    .iter()
                    .zip(&current.rotations)
                    .map(|(from, to)| nlerp_shortest(*from, *to, alpha)),
            );
        }
        &*blended
    }
}
