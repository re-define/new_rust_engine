//! VM pose compositing, masked local/MeshSpace rotation blending, and dead-blend decay.

use crate::program::*;

pub(super) struct BlendCtx<'a> {
    pub graph: &'a EvaluationGraph,
    pub bank: &'a crate::MotionBank,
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

pub(super) fn combine(
    ctx: &mut BlendCtx<'_>,
    a: &CompactPose,
    b: &mut CompactPose,
    spec: BlendSpec<'_>,
) {
    let (hip, weights) = match spec.mask {
        Mask::FullBody => (1., None),
        Mask::UpperBody => (0., Some(&ctx.bank.upper_body_mask.weights)),
        Mask::Named(i) => (ctx.graph.masks[i].hip, Some(&ctx.graph.masks[i].weights)),
    };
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
    if spec.rotation_space == crate::BlendRotationSpace::MeshSpace
        && !spec.additive
        && let Some(parents) = ctx.bank.bone_parents.as_deref()
        && parents.len() == a.rotations.len()
        && parents.len() == b.rotations.len()
    {
        let n = a.rotations.len();
        ctx.mesh_a.resize(n, glam::Quat::IDENTITY);
        ctx.mesh_b.resize(n, glam::Quat::IDENTITY);
        crate::BoneSpace::local_to_mesh_rotation(&a.rotations, parents, ctx.mesh_a);
        crate::BoneSpace::local_to_mesh_rotation(&b.rotations, parents, ctx.mesh_b);
        for (i, (from, to)) in ctx.mesh_a.iter().zip(ctx.mesh_b.iter_mut()).enumerate() {
            let alpha = alpha(Some(i));
            *to = if alpha <= 0. {
                *from
            } else {
                from.slerp(*to, alpha)
            };
        }
        crate::BoneSpace::mesh_rotation_to_local(ctx.mesh_b, parents, &mut b.rotations);
        return;
    }
    for (i, (from, to)) in a.rotations.iter().zip(&mut b.rotations).enumerate() {
        let alpha = alpha(Some(i));
        *to = if alpha <= 0. {
            *from
        } else if spec.additive {
            (glam::Quat::IDENTITY.slerp(*to, alpha) * *from).normalize()
        } else {
            from.slerp(*to, alpha)
        };
    }
}
