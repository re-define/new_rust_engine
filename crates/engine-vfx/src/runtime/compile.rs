//! Low-level GPU spawn-batch encoding and Catmull-Rom ribbon math helpers for VfxWorld.

use crate::asset::{InitialVelocity, ShapeLocation, SimSpace, VfxEmitterAsset};
use crate::gpu_types::GpuVfxSpawnBatch;
use glam::{DVec3, Quat};
pub(super) fn encode_spawn_batch(
    emitter_idx: u32,
    count: u32,
    em: &VfxEmitterAsset,
    rot: Quat,
    scale: f32,
    tint: [f32; 3],
    seed: u32,
) -> GpuVfxSpawnBatch {
    let rot_for_space = if em.sim_space == SimSpace::Local {
        Quat::IDENTITY
    } else {
        rot
    };
    let (shape_kind, shape_a, shape_b) = match em.shape {
        ShapeLocation::Point => (0u32, [0.0; 4], [0.0; 4]),
        ShapeLocation::Sphere {
            radius,
            surface_only,
        } => (
            1u32,
            [0.0, 0.0, 0.0, radius * scale],
            [0.0, 0.0, 0.0, if surface_only { 1.0 } else { 0.0 }],
        ),
        ShapeLocation::Ring { radius, thickness } => (
            2u32,
            [0.0, 1.0, 0.0, radius * scale],
            [0.0, 0.0, 0.0, thickness * scale],
        ),
        ShapeLocation::Cone { radius, height } => (
            3u32,
            [0.0, height * scale, 0.0, radius * scale],
            [0.0; 4],
        ),
        ShapeLocation::Box { half_extents } => {
            let e = half_extents * scale;
            (4u32, [e.x, e.y, e.z, 0.0], [0.0; 4])
        }
        ShapeLocation::LineSegment { start, end } => {
            let ws = rot_for_space * (start * scale);
            let we = rot_for_space * (end * scale);
            (
                5u32,
                [we.x, we.y, we.z, 0.0],
                [ws.x, ws.y, ws.z, 0.0],
            )
        }
    };

    let (vel_kind, vel_dir_spread, speed_min, speed_max) = match em.velocity {
        InitialVelocity::Radial {
            speed_min,
            speed_max,
        } => (0u32, [0.0, 1.0, 0.0, 0.0], speed_min, speed_max),
        InitialVelocity::Directional {
            dir,
            spread_deg,
            speed_min,
            speed_max,
        } => {
            let wd = (rot_for_space * dir).normalize_or_zero();
            (
                1u32,
                [wd.x, wd.y, wd.z, spread_deg.to_radians()],
                speed_min,
                speed_max,
            )
        }
        InitialVelocity::Cone {
            axis,
            angle_deg,
            speed_min,
            speed_max,
        } => {
            let wa = (rot_for_space * axis).normalize_or_zero();
            (
                2u32,
                [wa.x, wa.y, wa.z, angle_deg.to_radians()],
                speed_min,
                speed_max,
            )
        }
        InitialVelocity::Tangential {
            axis,
            speed_min,
            speed_max,
            upward_boost,
        } => {
            let wa = (rot_for_space * axis).normalize_or_zero();
            (
                3u32,
                [wa.x, wa.y, wa.z, upward_boost * scale],
                speed_min,
                speed_max,
            )
        }
    };

    GpuVfxSpawnBatch {
        header: [emitter_idx, count, shape_kind, vel_kind],
        shape_a,
        shape_b,
        vel_dir_spread,
        speed_life: [
            speed_min * scale,
            speed_max * scale,
            em.lifetime_range[0],
            em.lifetime_range[1],
        ],
        size_rot: [
            em.size_range[0] * scale,
            em.size_range[1] * scale,
            em.rotation_speed_range[0],
            em.rotation_speed_range[1],
        ],
        tint_seed: [tint[0], tint[1], tint[2], f32::from_bits(seed)],
    }
}

#[inline]
pub(super) fn catmull_rom(p0: DVec3, p1: DVec3, p2: DVec3, p3: DVec3, t: f32) -> DVec3 {
    let t = t as f64;
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

#[inline]
pub(super) fn lerp4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

#[inline]
pub(super) fn hash_signed(state: &mut u32) -> f32 {
    *state = state.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let w = ((*state >> ((*state >> 28).wrapping_add(4))) ^ *state).wrapping_mul(277_803_737);
    let u = ((w ^ (w >> 22)) & 0xFFFF) as f32 / 65535.0;
    u * 2.0 - 1.0
}

