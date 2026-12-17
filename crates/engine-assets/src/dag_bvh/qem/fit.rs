//! The position metric measures distance to the original face planes.
//! A second metric fits affine normal/UV fields on the same faces. Eliminating
//! their five unknowns leaves a 3x3 system, even when many planes meet.
use super::Vertex;
use glam::{DMat3, DVec3, DVec4, Vec2, Vec3};

#[derive(Clone, Copy)]
pub(super) struct Quadric {
    a: DMat3,
    b: DVec3,
    c: f64,
}

impl Default for Quadric {
    fn default() -> Self {
        Self {
            a: DMat3::ZERO,
            b: DVec3::ZERO,
            c: 0.,
        }
    }
}

impl Quadric {
    fn add_plane(&mut self, plane: DVec4, w: f64) {
        let n = plane.truncate();
        let scaled = n * w;
        self.a += DMat3::from_cols(scaled * n.x, scaled * n.y, scaled * n.z);
        self.b += scaled * plane.w;
        self.c += w * plane.w * plane.w;
    }
    pub(super) fn add(&mut self, rhs: &Self) {
        self.a += rhs.a;
        self.b += rhs.b;
        self.c += rhs.c;
    }

    pub(super) fn eval(&self, p: Vec3) -> f64 {
        let x = p.as_dvec3();
        (x.dot(self.a * x + 2. * self.b) + self.c).max(0.)
    }

    // Rank-deficient planes get a small tie-break toward the midpoint.
    // Reject a poorly conditioned inverse before falling back to the edge.
    pub(super) fn proposals(&self, a: Vec3, b: Vec3, volume: Volume) -> [Vec3; 4] {
        let mid = (a.as_dvec3() + b.as_dvec3()) * 0.5;
        let edge = b.as_dvec3() - a.as_dvec3();
        let h = self.a;
        let eps = (h.x_axis.x + h.y_axis.y + h.z_axis.z).max(1.) * 1e-8;
        let m = h + DMat3::from_diagonal(DVec3::splat(eps));
        let grad = h * mid + self.b;
        let mut out = [mid; 4];
        let denom = edge.dot(h * edge);
        if denom > 1e-16 {
            out[2] = mid - edge * (edge.dot(grad) / denom).clamp(-0.5, 0.5);
        }
        out[0] = out[2];
        out[1] = out[2];
        if m.determinant() > 0. {
            let inv = m.inverse();
            let optimum = mid - inv * grad;
            out[1] = optimum;
            // Minimize the same objective under the local signed volume constraint.
            let normal = volume.normal;
            let direction = inv * normal;
            let divisor = direction.dot(normal);
            out[0] = if divisor > 1e-28 {
                optimum + direction * ((volume.target - normal.dot(optimum - mid)) / divisor)
            } else {
                optimum
            };
        }
        out.map(|p| p.as_vec3())
    }
}

// Six times the oriented volume of the edge's one-ring about its midpoint.
// With both endpoints replaced, faces on the collapsed edge contribute zero.
#[derive(Default)]
pub(super) struct Volume {
    normal: DVec3,
    target: f64,
}

impl Volume {
    pub(super) fn add(&mut self, tri: [Vec3; 3], mid: DVec3, corner: usize, removed: bool) {
        let v = tri.map(|p| p.as_dvec3() - mid);
        let n = v[(corner + 1) % 3].cross(v[(corner + 2) % 3]);
        self.target += v[corner].dot(n);
        if !removed {
            self.normal += n;
        }
    }
}

const SCALE: [f64; 5] = [0.16, 0.16, 0.16, 0.5, 0.5];

#[derive(Clone, Copy, Default)]
pub(super) struct Fit {
    pub(super) geometry: Quadric,
    gradients: [DVec4; 5],
    weight: f64,
    fields: Quadric,
}

impl Fit {
    pub(super) fn face([a, b, c]: [Vertex; 3], movable: bool) -> Self {
        let p = a.pos.as_dvec3();
        let e = b.pos.as_dvec3() - p;
        let f = c.pos.as_dvec3() - p;
        let cross = e.cross(f);
        let area2 = cross.length();
        if area2 <= 1e-20 {
            return Self::default();
        }
        let n = cross / area2;
        let mut fit = Self::default();
        fit.geometry.add_plane(n.extend(-p.dot(n)), 1.);
        if !movable {
            return fit;
        }
        // Barycentric gradients in the triangle plane. Area turns the
        // squared attribute residual back into a squared length.
        let ge = f.cross(n) / area2;
        let gf = n.cross(e) / area2;
        let [va, vb, vc] = [a, b, c].map(|v| [v.n.x, v.n.y, v.n.z, v.uv.x, v.uv.y].map(f64::from));
        fit.weight = area2;
        for (k, s) in SCALE.into_iter().enumerate() {
            let g = ge * (vb[k] - va[k]) + gf * (vc[k] - va[k]);
            let plane = g.extend(va[k] - g.dot(p)) * s;
            fit.gradients[k] = plane * area2;
            fit.fields.add_plane(plane, area2);
        }
        fit
    }

    pub(super) fn add(&mut self, other: &Self) {
        self.geometry.add(&other.geometry);
        self.fields.add(&other.fields);
        self.weight += other.weight;
        for (g, other) in self.gradients.iter_mut().zip(other.gradients) {
            *g += other;
        }
    }

    pub(super) fn metric(&self) -> Quadric {
        let mut q = self.geometry;
        if self.weight > 0. {
            q.add(&self.fields);
            for g in self.gradients {
                q.add_plane(g, -self.weight.recip());
            }
        }
        q
    }

    pub(super) fn reconstruct(&self, pos: Vec3, a: Vertex, b: Vertex) -> Vertex {
        let p = pos.as_dvec3().extend(1.);
        let [nx, ny, nz, u, v] =
            std::array::from_fn(|k| (p.dot(self.gradients[k]) / (SCALE[k] * self.weight)) as f32);
        let n = Vec3::new(nx, ny, nz).normalize_or(a.n);
        // Do not turn an extrapolated attribute into a new wrap discontinuity.
        let uv = Vec2::new(u, v).clamp(a.uv.min(b.uv), a.uv.max(b.uv));
        Vertex { pos, n, uv }
    }
}
