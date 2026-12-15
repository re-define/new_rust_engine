//! Bound the geometric distance between two cuts. Measuring the travel of
//! collapsed vertices alone overestimates error on almost-flat surfaces.
use glam::Vec3;
type Face = [Vec3; 3];

struct Node {
    min: Vec3,
    max: Vec3,
    // A leaf stores a triangle range. Internal nodes store two child indices.
    children: Option<[usize; 2]>,
    begin: usize,
    end: usize,
}
struct Surface {
    faces: Vec<Face>,
    nodes: Vec<Node>,
}
fn center([a, b, c]: Face) -> Vec3 {
    (a + b + c) / 3.
}
fn distance_to_segment(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let dir = b - a;
    let t = ((p - a).dot(dir) / dir.length_squared().max(f32::MIN_POSITIVE)).clamp(0., 1.);
    p.distance_squared(a + dir * t)
}
fn distance_sq(p: Vec3, [a, b, c]: Face) -> f32 {
    let ab = b - a;
    let ac = c - a;
    let n = ab.cross(ac);
    let nn = n.length_squared();
    if nn > f32::MIN_POSITIVE {
        let ap = p - a;
        let u = ap.cross(ac).dot(n);
        let v = ab.cross(ap).dot(n);
        if u >= 0. && v >= 0. && u + v <= nn {
            let h = ap.dot(n);
            return h * h / nn;
        }
    }
    distance_to_segment(p, a, b)
        .min(distance_to_segment(p, b, c))
        .min(distance_to_segment(p, c, a))
}
impl Surface {
    fn new(vertices: &[[f32; 3]], indices: &[[u32; 3]]) -> Self {
        let faces: Vec<_> = indices
            .iter()
            .map(|t| t.map(|i| Vec3::from_array(vertices[i as usize])))
            .collect();
        let count = faces.len();
        let mut s = Self {
            faces,
            nodes: Vec::with_capacity(count / 2),
        };
        s.build(0, count);
        s
    }

    fn build(&mut self, begin: usize, end: usize) -> usize {
        let faces = &mut self.faces[begin..end];
        let (mut min, mut max) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for &p in faces.iter().flatten() {
            min = min.min(p);
            max = max.max(p);
        }
        let slot = self.nodes.len();
        self.nodes.push(Node {
            min,
            max,
            children: None,
            begin,
            end,
        });
        if faces.len() > 8 {
            let size = max - min;
            let axis = (0..3).max_by(|&a, &b| size[a].total_cmp(&size[b])).unwrap();
            let mid = faces.len() / 2;
            faces.select_nth_unstable_by(mid, |a, b| center(*a)[axis].total_cmp(&center(*b)[axis]));
            let left = self.build(begin, begin + mid);
            let right = self.build(begin + mid, end);
            self.nodes[slot].children = Some([left, right]);
        }
        slot
    }
    fn closest(&self, p: Vec3, id: usize, radius: &mut f32, hit: &mut Option<Face>) {
        let node = &self.nodes[id];
        if p.distance_squared(p.clamp(node.min, node.max)) > *radius {
            return;
        }
        if let Some([a, b]) = node.children {
            let distance = |n: &Node| p.distance_squared(p.clamp(n.min, n.max));
            let nearer = distance(&self.nodes[a]) <= distance(&self.nodes[b]);
            let order = if nearer { [a, b] } else { [b, a] };
            for i in order {
                self.closest(p, i, radius, hit);
            }
        } else {
            for &face in &self.faces[node.begin..node.end] {
                let d = distance_sq(p, face);
                if d <= *radius {
                    *radius = d;
                    *hit = Some(face);
                }
            }
        }
    }
    fn covers(&self, face: Face, tolerance: f32, depth: u8) -> bool {
        let p = center(face);
        let mut d = tolerance * tolerance;
        let mut hit = None;
        self.closest(p, 0, &mut d, &mut hit);
        let Some(witness) = hit else {
            return false;
        };
        // A single target triangle is convex. Interpolating the three
        // witnesses proves the bound for every interior point as well.
        if face
            .iter()
            .all(|&v| distance_sq(v, witness) <= tolerance * tolerance)
        {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let [a, b, c] = face;
        let ab = (a + b) * 0.5;
        let bc = (b + c) * 0.5;
        let ca = (c + a) * 0.5;
        [[a, ab, ca], [ab, b, bc], [ca, bc, c], [ab, bc, ca]]
            .into_iter()
            .all(|f| self.covers(f, tolerance, depth - 1))
    }
}

/// Return a certified upper bound, falling back to the cumulative collapse
/// bound if the refinement budget is exhausted. Test both directions, so a
/// shortcut that closes an opening cannot pass a one-sided distance test.
pub(super) fn bound(
    vertices: &[[f32; 3]],
    before: &[[u32; 3]],
    after: &[[u32; 3]],
    limit: f32,
) -> f32 {
    if limit <= 0. || before.is_empty() || after.is_empty() {
        return limit;
    }
    let a = Surface::new(vertices, before);
    let b = Surface::new(vertices, after);
    // Raise one shared bound as faces demand it. A witness at a smaller
    // tolerance remains valid at every larger one, so we never have to
    // walk either surface from the beginning to refine a coarse estimate.
    const STEPS: u32 = 128;
    let mut step = STEPS / 16;
    let tolerance = |i: u32| limit * (i as f32 / STEPS as f32);
    for (source, target) in [(&a, &b), (&b, &a)] {
        for &face in &source.faces {
            while !target.covers(face, tolerance(step), 6) {
                step += 1;
                if step == STEPS {
                    return limit;
                }
            }
        }
    }
    tolerance(step)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translated_patch_bound_is_tight_in_both_directions() {
        let v = [
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 0., 1.],
            [0., 0.351, 0.],
            [1., 0.351, 0.],
            [0., 0.351, 1.],
        ];
        let a = [[0, 1, 2]];
        let b = [[3, 4, 5]];
        let upper = bound(&v, &a, &b, 1.);
        assert!((0.351..=0.351 + 1. / 128.).contains(&upper));
        assert_eq!(upper, bound(&v, &b, &a, 1.));
    }
    #[test]
    fn flat_retriangulation_is_tight_but_a_filled_opening_is_rejected() {
        let v = [
            [0., 0., 0.],
            [1., 0., 0.],
            [0., 0., 1.],
            [1., 0., 1.],
            [0.5, 0., 0.5],
        ];
        let old = [[0, 1, 4], [1, 3, 4], [3, 2, 4], [2, 0, 4]];
        let new = [[0, 1, 2], [1, 3, 2]];
        assert!(bound(&v, &old, &new, 0.4) < 0.05);
        assert!(bound(&v, &old[..3], &new, 0.4) >= 0.2);
        assert_eq!(distance_sq(Vec3::X, [Vec3::ZERO; 3]), 1.);
    }
}
