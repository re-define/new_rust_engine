//! Geometry is built once per recipe. Queries and the solver share immutable shape data.
use engine_assets::ColliderShape;
use glam::{DVec3, Quat, Vec3};
use rapier3d::parry::shape::FeatureId;
use rapier3d::prelude::*;

const LWC_ORIGIN_QUANT_M: f64 = 128.0;
const LWC_REBASE_THRESHOLD_M: f64 = 256.0;

#[derive(Clone, Debug)]
pub struct PhysicsShape(pub(crate) SharedShape);

impl From<&ColliderShape> for PhysicsShape {
    fn from(shape: &ColliderShape) -> Self {
        Self(build_shape(shape))
    }
}

impl From<ColliderShape> for PhysicsShape {
    fn from(shape: ColliderShape) -> Self {
        Self::from(&shape)
    }
}

impl PhysicsShape {
    pub fn capsule_y(half_height: f32, radius: f32) -> Self {
        Self::from(ColliderShape::CapsuleY {
            half_height,
            radius,
        })
    }
    pub fn cuboid(half_extents: [f32; 3]) -> Self {
        Self::from(ColliderShape::Box { half_extents })
    }
    pub fn capsule_dimensions(&self) -> Option<(f32, f32)> {
        let c = self.0.as_capsule()?;
        Some((c.half_height(), c.radius))
    }
    /// Horizontal (XZ) bounding radius around the shape origin when oriented by `rotation`.
    pub fn xz_bounding_radius(&self, rotation: Quat) -> f32 {
        let iso = Isometry::from_parts(Translation::identity(), quat_to_na(rotation));
        let aabb = self.0.compute_aabb(&iso);
        let rx = aabb.mins.x.abs().max(aabb.maxs.x.abs());
        let rz = aabb.mins.z.abs().max(aabb.maxs.z.abs());
        let r = rx.hypot(rz);
        if r.is_finite() { r } else { 0.0 }
    }
}

pub(crate) fn next_origin(origin: DVec3, viewer: DVec3) -> DVec3 {
    let offset = viewer - origin;
    if !viewer.is_finite() || offset.length() <= LWC_REBASE_THRESHOLD_M {
        return origin;
    }
    let quantize = |x: f64| (x / LWC_ORIGIN_QUANT_M).round() * LWC_ORIGIN_QUANT_M;
    DVec3::new(quantize(viewer.x), quantize(viewer.y), quantize(viewer.z))
}

#[inline]
fn quat_to_na(rotation: Quat) -> nalgebra::UnitQuaternion<f32> {
    nalgebra::UnitQuaternion::from_quaternion(nalgebra::Quaternion::new(
        rotation.w, rotation.x, rotation.y, rotation.z,
    ))
}

#[inline]
pub(crate) fn na_to_quat(rotation: &nalgebra::UnitQuaternion<f32>) -> Quat {
    let q = rotation.quaternion();
    Quat::from_xyzw(q.i, q.j, q.k, q.w).normalize()
}

#[inline]
pub(crate) fn vec3_to_na(v: Vec3) -> Vector<f32> {
    vector![v.x, v.y, v.z]
}

#[inline]
pub(crate) fn vec3_to_point(v: Vec3) -> Point<f32> {
    point![v.x, v.y, v.z]
}

#[inline]
pub(crate) fn na_to_vec3(v: &Vector<f32>) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

#[inline]
pub(crate) fn try_world_to_local_vec3(origin: DVec3, world: DVec3) -> Option<Vec3> {
    let local = (world - origin).as_vec3();
    local.is_finite().then_some(local)
}

#[inline]
pub(crate) fn world_to_local(origin: DVec3, world: DVec3) -> Vector<f32> {
    vec3_to_na((world - origin).as_vec3())
}

#[inline]
pub(crate) fn local_to_world(origin: DVec3, local: Vector<f32>) -> DVec3 {
    origin + na_to_vec3(&local).as_dvec3()
}

#[inline]
pub(crate) fn local_pose(origin: DVec3, position: DVec3, rotation: Quat) -> Isometry<f32> {
    Isometry::from_parts(
        Translation {
            vector: world_to_local(origin, position),
        },
        quat_to_na(rotation),
    )
}

/// One-based step index. Both the solver and the synchronous sweep use this pose.
pub(crate) fn substep_pose(
    start: &Isometry<f32>,
    end: &Isometry<f32>,
    i: u32,
    count: u32,
) -> Isometry<f32> {
    if i >= count {
        *end
    } else {
        start
            .try_lerp_slerp(end, i as f32 / count as f32, 1e-6)
            .unwrap_or(*end)
    }
}

fn build_shape(shape: &ColliderShape) -> SharedShape {
    match shape {
        ColliderShape::Box { half_extents } => SharedShape::cuboid(
            half_extents[0].max(0.05),
            half_extents[1].max(0.05),
            half_extents[2].max(0.05),
        ),
        ColliderShape::Sphere { radius } => SharedShape::ball(radius.max(0.05)),
        ColliderShape::CapsuleY {
            half_height,
            radius,
        } => SharedShape::capsule_y(half_height.max(0.05), radius.max(0.05)),
        ColliderShape::ConvexHull { points } => {
            let pts: Vec<Point<f32>> = points.iter().map(|p| point![p[0], p[1], p[2]]).collect();
            SharedShape::convex_hull(&pts).unwrap_or_else(|| SharedShape::ball(0.5))
        }
        ColliderShape::TriMesh { vertices, indices } => {
            if vertices.len() >= 3 && !indices.is_empty() {
                let verts: Vec<Point<f32>> =
                    vertices.iter().map(|p| point![p[0], p[1], p[2]]).collect();
                SharedShape::trimesh(verts, indices.clone())
            } else {
                SharedShape::cuboid(0.5, 0.5, 0.5)
            }
        }
        ColliderShape::HeightField {
            nrows,
            ncols,
            heights,
            scale,
        } => {
            if *nrows >= 2 && *ncols >= 2 && nrows.checked_mul(*ncols) == Some(heights.len()) {
                let mat = DMatrix::from_row_slice(*nrows, *ncols, heights);
                SharedShape::heightfield(
                    mat,
                    vector![scale[0].max(0.1), scale[1].max(0.1), scale[2].max(0.1)],
                )
            } else {
                SharedShape::cuboid(1.0, 0.1, 1.0)
            }
        }
        ColliderShape::Compound { parts } => {
            let mut sub = Vec::with_capacity(parts.len());
            for (pos, rot, sub_shape) in parts {
                let q = quat_to_na(Quat::from_array(*rot));
                let iso = Isometry::from_parts(Translation::new(pos[0], pos[1], pos[2]), q);
                sub.push((iso, build_shape(sub_shape)));
            }
            if sub.is_empty() {
                SharedShape::ball(0.5)
            } else {
                SharedShape::compound(sub)
            }
        }
    }
}

/// Resolve the true geometric face normal on the impacted collider when a rounded capsule
/// contacts a sharp cuboid, compound child, or triangle-mesh edge (avoiding radial hemisphere
/// tilt on flat stair/curb treads).
pub(crate) fn resolve_surface_normal(
    shape: &dyn Shape,
    pose: &Isometry<f32>,
    witness1: Point<f32>,
    fallback: Vec3,
) -> Vec3 {
    if let Some(compound) = shape.as_compound() {
        let mut best: Option<(f32, &dyn Shape, Isometry<f32>)> = None;
        for (sub_iso, sub_shape) in compound.shapes() {
            let world_iso = pose * sub_iso;
            let dist = sub_shape
                .distance_to_point(&world_iso, &witness1, true)
                .abs();
            if best.is_none_or(|(d, _, _)| dist < d) {
                best = Some((dist, sub_shape.as_ref(), world_iso));
            }
        }
        if let Some((_, sub_shape, world_iso)) = best {
            return resolve_surface_normal(sub_shape, &world_iso, witness1, fallback);
        }
    } else if let Some(trimesh) = shape.as_trimesh() {
        let local = pose.inverse_transform_point(&witness1);
        let (_, feat) = trimesh.project_local_point_and_get_feature(&local);
        if let FeatureId::Face(face_id) = feat {
            let tri_idx = face_id % (trimesh.num_triangles() as u32);
            if let Some(n) = trimesh.triangle(tri_idx).normal() {
                let rot = na_to_quat(&pose.rotation);
                let world_face = (rot * na_to_vec3(&n)).normalize_or_zero();
                if world_face.dot(fallback) > 0.0 {
                    return world_face;
                }
            }
        }
    } else if let Some(cuboid) = shape.as_cuboid() {
        let local = pose.inverse_transform_point(&witness1);
        let he = cuboid.half_extents;
        let rot = na_to_quat(&pose.rotation);
        let local_n = rot.inverse() * fallback;
        // Prefer the cuboid's top face normal when the witness lies on a tread top edge
        // (`|y - hy| <= 1.5 cm`, tread width >= 8 cm so razor barriers don't read as treads).
        if he.x >= 0.04
            && he.z >= 0.04
            && local_n.y > 0.08
            && (local.y - he.y).abs() <= 0.015
            && local.x.abs() <= he.x + 0.015
            && local.z.abs() <= he.z + 0.015
        {
            return (rot * Vec3::Y).normalize_or_zero();
        }
        // Otherwise pick the closest cuboid face aligned with the contact normal.
        let dx = (local.x.abs() - he.x).abs();
        let dy = (local.y.abs() - he.y).abs();
        let dz = (local.z.abs() - he.z).abs();
        let local_face = if dy <= dx && dy <= dz {
            Vec3::Y * if local.y >= 0.0 { 1.0 } else { -1.0 }
        } else if dx <= dz {
            Vec3::X * if local.x >= 0.0 { 1.0 } else { -1.0 }
        } else {
            Vec3::Z * if local.z >= 0.0 { 1.0 } else { -1.0 }
        };
        let world_face = (rot * local_face).normalize_or_zero();
        if world_face.dot(fallback) > 0.0 {
            return world_face;
        }
    }
    fallback
}
