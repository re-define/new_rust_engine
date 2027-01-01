//! Sample a clip or blend two poses. Each vector lane represents one
//! requested bone. All transposes are local to this module, so public poses,
//! graph channels and animation assets keep their existing layout.

use crate::{BoneDemand, MirrorBoneTable};
use glam::{Mat4, Quat, Vec4};

#[cfg(test)]
mod tests;

// The SIMD formulas below match glam 0.29's SSE2 backend. Scalar-math has
// four-byte alignment and a different dot reduction and trigonometric path.
const PACKETS: bool = cfg!(target_feature = "sse2") && align_of::<Quat>() == 16;

pub(crate) fn sample(
    a: &[Quat],
    b: &[Quat],
    t: f32,
    mirror: Option<&MirrorBoneTable>,
    out: &mut [Quat],
    demand: BoneDemand<'_>,
) {
    write(a, Some(b), t, mirror, out, demand);
}

/// For a uniform local blend the right-hand input doubles as destination.
pub(crate) fn blend(a: &[Quat], b: &mut [Quat], t: f32, demand: BoneDemand<'_>) {
    write(a, None, t, None, b, demand);
}

#[inline]
fn write(
    a: &[Quat],
    b: Option<&[Quat]>,
    t: f32,
    mirror: Option<&MirrorBoneTable>,
    out: &mut [Quat],
    demand: BoneDemand<'_>,
) {
    let channels = demand.channels();
    let available = a.len().min(b.map_or(out.len(), <[Quat]>::len));
    let count = channels.map_or(out.len(), <[usize]>::len);
    let mut first = 0;
    if PACKETS && count >= 4 && (0.0..=1.0).contains(&t) {
        if channels.is_none() && mirror.is_none() {
            let n = available.min(out.len()) / 4;
            let dst = &mut out.as_chunks_mut::<4>().0[..n];
            let src = a.as_chunks::<4>().0;
            let rhs = b.map(|r| r.as_chunks::<4>().0);
            for (i, slot) in dst.iter_mut().enumerate() {
                let from = src[i];
                let to = rhs.map_or(*slot, |r| r[i]);
                *slot = interpolate(from, to, t, false);
            }
            first = n * 4;
        } else {
            while count - first >= 4 {
                let indices = std::array::from_fn(|i| channels.map_or(first + i, |c| c[first + i]));
                if indices[3] >= out.len() {
                    break;
                }
                let src = mirror.map_or(indices, |m| indices.map(|i| m.source_bone(i, true)));
                if src.iter().any(|&i| i >= available) {
                    break;
                }
                let rhs = b.unwrap_or(out);
                let packet =
                    interpolate(src.map(|i| a[i]), src.map(|i| rhs[i]), t, mirror.is_some());
                for (i, q) in indices.into_iter().zip(packet) {
                    out[i] = q;
                }
                first += 4;
            }
        }
    }

    // Also covers non-SSE2 builds, incomplete sources and extrapolation.
    for j in first..count {
        let i = channels.map_or(j, |c| c[j]);
        let Some(target) = out.get_mut(i) else {
            break;
        };
        let src = mirror.map_or(i, |m| m.source_bone(i, true));
        if src < available {
            let to = b.map_or(*target, |r| r[src]);
            *target = MirrorBoneTable::mirror_rotation(a[src].slerp(to, t), mirror.is_some());
        }
    }
}

#[inline]
fn transpose([x, y, z, w]: [Vec4; 4]) -> [Vec4; 4] {
    let m = Mat4::from_cols(x, y, z, w).transpose();
    [m.x_axis, m.y_axis, m.z_axis, m.w_axis]
}

#[inline]
fn dot(a: [Vec4; 4], b: [Vec4; 4]) -> Vec4 {
    // Keep the SSE2 horizontal sum order at the linear/spherical boundary.
    (a[0] * b[0] + a[2] * b[2]) + (a[1] * b[1] + a[3] * b[3])
}

#[inline]
fn root(v: Vec4) -> Vec4 {
    Vec4::from_array(v.to_array().map(f32::sqrt))
}

// DirectXMath minimax coefficients used by glam 0.29. Shortest-arc angle
// and both weighted angles lie in [0, pi/2]. No argument reduction needed.
#[inline]
fn angle(d: Vec4) -> Vec4 {
    let mut p = Vec4::splat(-0.001_262_491_1);
    for c in [
        0.006_670_09,
        -0.017_088_126,
        0.030_891_88,
        -0.050_174_303,
        0.088_978_99,
        -0.214_598_8,
        std::f32::consts::FRAC_PI_2.next_down(),
    ] {
        p = p * d + Vec4::splat(c);
    }
    root((Vec4::ONE - d).max(Vec4::ZERO)) * p
}

#[inline]
fn sine(x: Vec4) -> Vec4 {
    let xx = x * x;
    let mut p = Vec4::splat(-2.388_985_9e-8);
    for c in [
        2.752_556_2e-6,
        -0.000_198_408_74,
        0.008_333_331,
        -0.166_666_67,
        1.,
    ] {
        p = p * xx + Vec4::splat(c);
    }
    x * p
}

#[inline]
fn interpolate(a: [Quat; 4], b: [Quat; 4], t: f32, mirrored: bool) -> [Quat; 4] {
    let a = transpose(a.map(Vec4::from));
    let b = transpose(b.map(Vec4::from));
    let cos = dot(a, b);
    let linear = cos.abs().cmpgt(Vec4::splat(1.0 - f32::EPSILON));
    let u = Vec4::splat(1.0 - t);
    let v = Vec4::splat(t);
    let (wa, wb, divisor) = if linear.all() {
        (u, v, Vec4::ZERO)
    } else {
        let theta = angle(cos.abs());
        (
            Vec4::select(linear, u, sine(u * theta)),
            Vec4::select(linear, v, sine(v * theta)),
            sine(theta),
        )
    };
    let wb = Vec4::select(cos.cmplt(Vec4::ZERO), -wb, wb);
    let mut q = std::array::from_fn(|i| a[i] * wa + b[i] * wb);
    let divisor = if linear.any() {
        Vec4::select(linear, root(dot(q, q)), divisor)
    } else {
        divisor
    };
    q = q.map(|x| x / divisor);
    if mirrored {
        q[1] = -q[1];
        q[2] = -q[2];
        let norm = root(dot(q, q));
        q = q.map(|x| x / norm);
    }
    transpose(q).map(Quat::from_vec4)
}
