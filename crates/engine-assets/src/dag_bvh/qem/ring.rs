//! Local one-ring topology gathering, signed volume tracking, and geometric acceptance checks
//! for edge collapses during QEM simplification.

use super::Vertex;
use super::fit::Volume;
use glam::Vec3;

pub(super) struct EdgeRing {
    faces: Vec<(usize, usize, bool)>,
    neighbours: Vec<usize>,
    opposite: Vec<(usize, usize)>,
    area: f32,
}

impl EdgeRing {
    pub(super) fn new() -> Self {
        Self {
            faces: Vec::new(),
            neighbours: Vec::new(),
            opposite: Vec::new(),
            area: 0.,
        }
    }

    /// Gather both one-rings. Moving to a fresh point also changes the
    /// triangles incident only to the destination.
    pub(super) fn gather(
        &mut self,
        ends: [usize; 2],
        adjacency: &[Vec<usize>],
        alive: &[bool],
        faces: &[[usize; 3]],
        vertices: &[Vertex],
    ) -> bool {
        self.faces.clear();
        self.neighbours.clear();
        self.opposite.clear();
        self.area = 0.;
        let mut common = 0;
        let mut removed = 0;
        for (k, &id) in ends.iter().enumerate() {
            let other = ends[1 - k];
            for &ti in &adjacency[id] {
                if !alive[ti] {
                    continue;
                }
                let t = faces[ti];
                let collapsed = t.contains(&other);
                for &i in &t {
                    if i == id || i == other {
                        continue;
                    }
                    if k == 0 {
                        if !self.neighbours.contains(&i) {
                            self.neighbours.push(i);
                        }
                    } else if let Some(slot) = self.neighbours.iter().position(|&x| x == i) {
                        self.neighbours.swap_remove(slot);
                        common += 1;
                    }
                }
                if collapsed && k == 1 {
                    continue;
                }
                let Some(corner) = t.iter().position(|&i| i == id) else {
                    return false;
                };
                if collapsed {
                    removed += 1;
                } else {
                    let a = t[(corner + 1) % 3];
                    let b = t[(corner + 2) % 3];
                    let edge = (a.min(b), a.max(b));
                    // A tetrahedron passes the common-neighbour count but
                    // collapsing its edge creates two coincident triangles.
                    if self.opposite.contains(&edge) {
                        return false;
                    }
                    self.opposite.push(edge);
                }
                self.faces.push((ti, corner, collapsed));
                let [a, b, c] = t.map(|i| vertices[i].pos);
                self.area += (b - a).cross(c - a).length();
            }
        }
        common == 2 && removed == 2 && self.area > 0.
    }

    pub(super) fn volume(
        &self,
        faces: &[[usize; 3]],
        vertices: &[Vertex],
        a: Vec3,
        b: Vec3,
    ) -> Volume {
        let mid = (a.as_dvec3() + b.as_dvec3()) * 0.5;
        let mut volume = Volume::default();
        for &(ti, corner, removed) in &self.faces {
            volume.add(faces[ti].map(|i| vertices[i].pos), mid, corner, removed);
        }
        volume
    }

    pub(super) fn accepts(
        &self,
        faces: &[[usize; 3]],
        vertices: &[Vertex],
        normals: &[Vec3],
        new: Vertex,
        normal_limit: f32,
    ) -> bool {
        if !new.pos.is_finite() || !new.n.is_finite() || !new.uv.is_finite() {
            return false;
        }
        let mut area = 0.;
        for &(ti, k, removed) in &self.faces {
            if removed {
                continue;
            }
            let t = faces[ti];
            let a = vertices[t[k]];
            let b = vertices[t[(k + 1) % 3]];
            let c = vertices[t[(k + 2) % 3]];
            let edge = c.pos - b.pos;
            let before = edge.cross(a.pos - b.pos);
            let after = edge.cross(new.pos - b.pos);
            let len = after.length();
            if before.dot(after) <= 0. || normals[ti].dot(after) < normal_limit * len {
                return false;
            }
            let uv_edge = c.uv - b.uv;
            let was = uv_edge.perp_dot(a.uv - b.uv);
            if was.abs() > 1e-7 && was * uv_edge.perp_dot(new.uv - b.uv) <= 0. {
                return false;
            }
            area += len;
        }
        // Limit both shrinkage of thin disconnected patches and expansion
        // from ill-conditioned tangents. A rigid planar collapse preserves area.
        (area - self.area).abs() <= 0.12 * self.area
    }
}
