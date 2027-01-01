//! VM pose compositing, masked local/MeshSpace rotation blending, and dead-blend decay.

use crate::{BoneSpace, program::*};
use glam::Quat;

#[cfg(test)]
mod tests;

pub(super) struct BlendCtx<'a> {
    pub graph: &'a EvaluationGraph,
    pub bank: &'a crate::MotionBank,
    pub demand: crate::BoneDemand<'a>,
    pub blended: &'a mut usize,
    pub mesh_a: &'a mut Vec<glam::Quat>,
    pub mesh_b: &'a mut Vec<glam::Quat>,
}

pub(super) struct BlendSpec<'a> {
    pub map: WeightMap<'a>,
    pub mask: Mask,
    pub additive: bool,
    pub rotation_space: crate::BlendRotationSpace,
}

impl<'a> BlendSpec<'a> {
    fn full_local(map: WeightMap<'a>) -> Self {
        Self {
            map,
            mask: Mask::FullBody,
            additive: false,
            rotation_space: crate::BlendRotationSpace::Local,
        }
    }
}

pub(super) enum WeightMap<'a> {
    Uniform(f32),
    Profile(&'a blend::Profile, blend::Ramp),
}

#[inline]
pub(super) fn merge_sub_stats(stats: &mut EvaluationStats, sub: &EvaluationStats, depth: usize) {
    stats.task_count += sub.task_count + 1;
    stats.samples += sub.samples;
    stats.skipped_tasks += sub.skipped_tasks;
    stats.sampled_rotations += sub.sampled_rotations;
    stats.blended_rotations += sub.blended_rotations;
    stats.cache_hits += sub.cache_hits;
    stats.blend_depth = stats.blend_depth.max(depth + 1 + sub.blend_depth);
}

#[inline]
pub(super) fn apply_dead_blend(
    capture: &transition::Capture,
    elapsed: f32,
    duration: f32,
    pose: &mut CompactPose,
) {
    if duration > 1e-4 {
        let norm_t = (elapsed / duration).clamp(0.0, 1.0);
        let profile =
            blend::Profile::uniform_with_curve(BlendMethod::DeadBlend, BlendCurve::Smooth);
        capture.apply(&profile, norm_t, pose);
    }
}

pub(super) fn composite(
    ctx: &mut BlendCtx<'_>,
    entry: &mut dynamic::Playing,
    spec: &dynamic::Action,
    source: &CompactPose,
    target: &mut CompactPose,
    base: Option<&CompactPose>,
) {
    let profile = &spec.profile;
    let map = if profile.uniform() {
        WeightMap::Uniform(entry.weight)
    } else {
        WeightMap::Profile(profile, entry.ramp)
    };
    if entry.replacement.is_none() {
        combine(
            ctx,
            source,
            target,
            BlendSpec {
                map,
                mask: spec.mask,
                additive: spec.additive,
                rotation_space: spec.rotation_space,
            },
        );
        return;
    }
    let base = base.expect("replacement preserves the stack base");
    combine(
        ctx,
        base,
        target,
        BlendSpec {
            map: WeightMap::Uniform(1.),
            mask: spec.mask,
            additive: spec.additive,
            rotation_space: spec.rotation_space,
        },
    );
    match &mut entry.capture {
        Some(capture) if capture.ready() => {
            capture.apply(profile, entry.ramp.enter, target);
            if entry.ramp.leave > 0. {
                let leave = blend::Ramp {
                    enter: profile.longest,
                    ..entry.ramp
                };
                combine(
                    ctx,
                    base,
                    target,
                    BlendSpec::full_local(WeightMap::Profile(profile, leave)),
                );
            }
        }
        Some(capture) if !entry.suspended => {
            capture.record(profile, entry.ramp.enter, source, target);
        }
        _ => {
            combine(ctx, source, target, BlendSpec::full_local(map));
        }
    }
}

impl Mask {
    pub(super) fn weights<'a>(
        self,
        graph: &'a EvaluationGraph,
        bank: &'a crate::MotionBank,
    ) -> (f32, Option<&'a [f32]>) {
        match self {
            Self::FullBody => (1., None),
            Self::UpperBody => (0., Some(&bank.upper_body_mask().weights)),
            Self::Named(i) => (graph.masks[i].hip, Some(&graph.masks[i].weights)),
        }
    }
}

pub(super) fn combine(
    ctx: &mut BlendCtx<'_>,
    a: &CompactPose,
    b: &mut CompactPose,
    spec: BlendSpec<'_>,
) {
    let count = ctx.demand.count(b.rotations.len());
    *ctx.blended += count;
    let (hip, weights) = spec.mask.weights(ctx.graph, ctx.bank);
    let alpha = |bone: Option<usize>| {
        let factor = match spec.map {
            WeightMap::Uniform(w) => w,
            WeightMap::Profile(profile, time) => profile.channel(time, bone),
        };
        factor * bone.zip(weights).map_or(1., |(i, m)| m[i])
    };
    let w = match spec.map {
        WeightMap::Uniform(w) => w,
        WeightMap::Profile(profile, time) => profile.hip(time),
    };
    b.values.interpolate(&a.values, alpha, spec.additive);
    b.hip = if spec.additive {
        a.hip + b.hip * (w * hip)
    } else {
        a.hip.lerp(b.hip, w * hip)
    };
    // Value channels, including bone-bound curves, and hip translation are
    // always evaluated. Demand restricts only the bank rotation channels.
    if count >= 4
        && let WeightMap::Uniform(weight) = spec.map
        && weight > 0.
        && weights.is_none()
        && !spec.additive
        && spec.rotation_space == crate::BlendRotationSpace::Local
    {
        crate::rotations::blend(&a.rotations, &mut b.rotations, weight, ctx.demand);
        return;
    }
    let blend = |i: usize, from: Quat, to: Quat| {
        let alpha = alpha(Some(i));
        if alpha <= 0. {
            from
        } else if spec.additive {
            (Quat::IDENTITY.slerp(to, alpha) * from).normalize()
        } else {
            from.slerp(to, alpha)
        }
    };
    if spec.rotation_space == crate::BlendRotationSpace::MeshSpace
        && !spec.additive
        && let Some(parents) = ctx.bank.bone_parents()
        && parents.len() == a.rotations.len()
        && parents.len() == b.rotations.len()
    {
        if let Some(channels) = ctx.demand.channels() {
            let Some(&last) = channels.last() else {
                return;
            };
            for scratch in [&mut *ctx.mesh_a, &mut *ctx.mesh_b] {
                if scratch.len() <= last {
                    scratch.resize(last + 1, Quat::IDENTITY);
                }
            }
            // Keep both unblended parent transforms until their last child.
            // The destination doubles as the blended mesh-space scratch.
            for &i in channels {
                debug_assert!(
                    parents[i].is_none_or(|p| {
                        usize::from(p) < i && ctx.demand.contains(usize::from(p))
                    })
                );
                let from = BoneSpace::to_mesh_at(i, a.rotations[i], parents, ctx.mesh_a);
                let to = BoneSpace::to_mesh_at(i, b.rotations[i], parents, ctx.mesh_b);
                ctx.mesh_a[i] = from;
                ctx.mesh_b[i] = to;
                b.rotations[i] = blend(i, from, to);
            }
            for &i in channels.iter().rev() {
                b.rotations[i] = BoneSpace::to_local_at(i, &b.rotations, parents);
            }
        } else {
            let n = a.rotations.len();
            ctx.mesh_a.resize(n, Quat::IDENTITY);
            ctx.mesh_b.resize(n, Quat::IDENTITY);
            BoneSpace::local_to_mesh_rotation(&a.rotations, parents, ctx.mesh_a);
            BoneSpace::local_to_mesh_rotation(&b.rotations, parents, ctx.mesh_b);
            for (i, (from, to)) in ctx.mesh_a.iter().zip(ctx.mesh_b.iter_mut()).enumerate() {
                *to = blend(i, *from, *to);
            }
            BoneSpace::mesh_rotation_to_local(ctx.mesh_b, parents, &mut b.rotations);
        }
    } else if let Some(channels) = ctx.demand.channels() {
        for &i in channels {
            b.rotations[i] = blend(i, a.rotations[i], b.rotations[i]);
        }
    } else {
        for (i, (from, to)) in a.rotations.iter().zip(&mut b.rotations).enumerate() {
            *to = blend(i, *from, *to);
        }
    }
}
