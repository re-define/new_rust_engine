//! Sweep real cross sections along a stem and fold a leaf around its midrib.
//! All coordinates are local to the plant, with +Y up.
use super::MeshAcc;
use glam::Vec3;
use std::f32::consts::{PI, TAU};

impl MeshAcc {
    pub(super) fn vertex(&mut self, p: Vec3, n: Vec3, uv: [f32; 2]) -> u32 {
        let i = self.pos.len() as u32;
        self.pos.push(p.to_array());
        self.nrm.push(n.normalize_or(Vec3::Y).to_array());
        self.uvs.push(uv);
        i
    }

    pub(super) fn join_rings(&mut self, start: u32, count: u32) {
        for j in 0..count - 1 {
            let b = start + j;
            let a = b - count;
            self.idx.extend([a, a + 1, b, b, a + 1, b + 1]);
        }
    }

    /// Parallel transport avoids a twisting bark seam at changes of curvature.
    pub(super) fn bough(&mut self, path: &[(Vec3, f32)], sides: u32, fluted: bool) {
        let mut axis = (path[1].0 - path[0].0).normalize().any_orthonormal_vector();
        let mut v = 0.;
        for (i, &(center, radius)) in path.iter().enumerate() {
            let (prev, r0) = path[i.saturating_sub(1)];
            let (next, r1) = path[(i + 1).min(path.len() - 1)];
            let delta = next - prev;
            let along = delta.normalize();
            axis = (axis - along * axis.dot(along)).normalize_or(along.any_orthonormal_vector());
            let other = along.cross(axis);
            v += center.distance(prev) / (5. * path[0].1).max(0.38);
            let ring = self.pos.len() as u32;
            let amplitude = if fluted {
                0.026 + 0.12 * (-center.y.max(0.) * 1.3).exp()
            } else {
                0.
            };
            for j in 0..=sides {
                let u = j as f32 / sides as f32;
                let (s, c) = (TAU * u).sin_cos();
                let normal = axis * c + other * s;
                let tangent = other * c - axis * s;
                let (a, b) = (u * 6. * TAU + center.y * 0.38).sin_cos();
                let (d, e) = (u * 11. * TAU - center.y * 0.73).sin_cos();
                let relief = 1. + amplitude * (b + 0.26 * e);
                let slope = (r0 - r1) / delta.length();
                self.vertex(
                    center + normal * (radius * relief),
                    normal + along * slope + tangent * (amplitude * (6. * a + 2.86 * d) / relief),
                    [u, v],
                );
            }
            if i > 0 {
                self.join_rings(ring, sides + 1);
            }
        }
    }
}

/// A point at each end and two strips along the raised midrib. No collapsed
/// tip triangles. The outline callback supplies width and UV at each station.
pub(super) struct Blade {
    pub base: Vec3,
    pub span: Vec3,
    pub half: Vec3,
    pub bend: f32,
    pub fold: f32,
    pub twist: f32,
}

impl Blade {
    pub(super) fn grow(
        &self,
        acc: &mut MeshAcc,
        steps: u32,
        width: impl Fn(f32) -> f32,
        uv: impl Fn(f32, f32) -> [f32; 2],
    ) {
        let axis = self.span.normalize();
        let side = self.half.normalize();
        let up = side.cross(axis).normalize();
        let start = acc.vertex(self.base, up, uv(0., 0.));
        for i in 1..steps {
            let t = i as f32 / steps as f32;
            let (s, c) = (self.twist * t).sin_cos();
            let cross = side * c + up * s;
            let center = self.base + self.span * t + up * (self.bend * 4. * t * (1. - t));
            let forward = self.span + up * (4. * self.bend * (1. - 2. * t));
            let n = cross.cross(forward).normalize();
            let radius = self.half.length() * width(t);
            let ring = acc.pos.len() as u32;
            for x in [-1.0f32, 0., 1.] {
                let p = center + (cross * x - n * (self.fold * x.abs())) * radius;
                acc.vertex(p, n + cross * (x * self.fold), uv(x, t));
            }
            if i == 1 {
                acc.idx
                    .extend([start, ring + 1, ring, start, ring + 2, ring + 1]);
            } else {
                acc.join_rings(ring, 3);
            }
        }
        let end = acc.vertex(self.base + self.span, up, uv(0., 1.));
        acc.idx
            .extend([end - 3, end - 2, end, end - 2, end - 1, end]);
    }
}

pub(super) fn lance(t: f32) -> f32 {
    (PI * t).sin().max(0.).sqrt() * (1.12 - 0.28 * t)
}

#[cfg(test)]
pub(super) fn assert_geometry(mesh: &engine_sim::authoring::MeshAsset) {
    let n = mesh.positions.len();
    assert_eq!(n, mesh.normals.len());
    assert_eq!(n, mesh.uvs.len());
    assert!(n > 0 && mesh.indices.len().is_multiple_of(3));
    assert!(mesh.uvs.iter().flatten().all(|x| x.is_finite()));
    assert!(
        mesh.normals
            .iter()
            .all(|&v| Vec3::from_array(v).is_normalized())
    );
    let center = Vec3::from_array(mesh.bounds_center);
    for &p in &mesh.positions {
        assert!(center.distance(Vec3::from_array(p)) <= mesh.bounds_radius + 1e-4);
    }
    for tri in mesh.indices.as_chunks::<3>().0 {
        let [a, b, c] = tri.map(|i| Vec3::from_array(mesh.positions[i as usize]));
        assert!(
            (b - a).cross(c - a).length_squared() > 0.,
            "collapsed face in {}",
            mesh.name
        );
    }
}
