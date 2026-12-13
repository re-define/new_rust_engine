//! Small binary orthographic projections used only by the asset baker.
//! A cell in the visibility pass is opaque. Compare that actual footprint,
//! including its holes, to the cut it would replace, before packing bricks.
use super::{DagVoxel, MeshAsset};
use glam::{Vec2, Vec3};

const N: usize = u32::BITS as usize;
type Masks = [[u32; N]; 3];

pub(super) struct Projection {
    origin: Vec3,
    pitch: f32,
    masks: Masks,
}

impl Projection {
    pub fn new(bounds: ([f32; 3], [f32; 3]), padding: f32) -> Self {
        let half = Vec3::from(bounds.1).max_element() + padding;
        Self {
            origin: Vec3::from(bounds.0) - Vec3::splat(half),
            pitch: (2. * half / N as f32).max(1e-6),
            masks: [[0; N]; 3],
        }
    }

    fn point(&self, p: Vec3) -> Vec3 {
        (p - self.origin) / self.pitch - Vec3::splat(0.5)
    }

    pub fn triangles(mut self, mesh: &MeshAsset, tris: &[[u32; 3]]) -> Self {
        for tri in tris {
            let p = tri.map(|i| self.point(Vec3::from(mesh.positions[i as usize])));
            for (axis, rows) in self.masks.iter_mut().enumerate() {
                let [a, b, c] = p.map(|v| Vec2::new(v[axis], v[(axis + 1) % 3]));
                let lo = a.min(b).min(c).ceil().max(Vec2::ZERO).as_uvec2();
                let hi = a
                    .max(b)
                    .max(c)
                    .floor()
                    .min(Vec2::splat((N - 1) as f32))
                    .as_uvec2();
                let area = (b - a).perp_dot(c - a);
                if area.abs() < 1e-8 {
                    continue;
                }
                let sign = area.signum();
                for y in lo.y..=hi.y {
                    for x in lo.x..=hi.x {
                        let offset = Vec2::new(x as f32, y as f32) - a;
                        let u = offset.perp_dot(c - a) * sign;
                        let v = (b - a).perp_dot(offset) * sign;
                        if u >= 0. && v >= 0. && u + v <= area.abs() {
                            rows[y as usize] |= 1 << x;
                        }
                    }
                }
            }
        }
        self
    }

    pub fn cells<'v>(mut self, voxels: impl Iterator<Item = &'v DagVoxel>) -> Self {
        for cell in voxels {
            // Discarded samples are retained for future ray queries only.
            if cell.coverage <= 0. {
                continue;
            }
            let half = Vec3::splat(cell.size * 0.5);
            let lo = self
                .point(cell.pos - half)
                .ceil()
                .clamp(Vec3::ZERO, Vec3::splat(N as f32))
                .as_uvec3();
            let hi = self
                .point(cell.pos + half)
                .ceil()
                .clamp(Vec3::ZERO, Vec3::splat(N as f32))
                .as_uvec3();
            for (axis, rows) in self.masks.iter_mut().enumerate() {
                let y = (axis + 1) % 3;
                let bits = ((1u64 << hi[axis]) - (1u64 << lo[axis])) as u32;
                for row in &mut rows[lo[y] as usize..hi[y] as usize] {
                    *row |= bits;
                }
            }
        }
        self
    }

    /// Convert lost/gained projected area and scanline silhouette motion
    /// into local-space error. Bound undersampling noise to one cell so a
    /// sparse outlier cannot freeze a whole subtree at the finest cut.
    pub fn error(&self, other: &Self, cell: f32) -> f32 {
        let mut union = 0;
        let mut changed = 0;
        let mut edge = 0;
        let mut spans = 0;
        for (&a, &b) in self
            .masks
            .iter()
            .flatten()
            .zip(other.masks.iter().flatten())
        {
            union += (a | b).count_ones();
            changed += (a ^ b).count_ones();
            if a != 0 && b != 0 {
                edge += a.leading_zeros().abs_diff(b.leading_zeros())
                    + a.trailing_zeros().abs_diff(b.trailing_zeros());
                spans += 2;
            }
        }
        let area = cell * changed as f32 / union.max(1) as f32;
        let outline = self.pitch * edge as f32 / spans.max(1) as f32;
        0.5 * (area + outline.min(cell))
    }
}

#[test]
fn coverage_detects_holes_and_lateral_shift_even_at_constant_area() {
    let mut a = Projection::new(([0.; 3], [1.; 3]), 0.);
    a.masks[0][10] = 0b11111;
    let mut b = Projection::new(([0.; 3], [1.; 3]), 0.);
    b.masks = a.masks;
    assert_eq!(a.error(&b, 1.), 0.);
    b.masks[0][10] = 0b11011;
    let hole = a.error(&b, 1.);
    assert!(hole > 0.);
    b.masks[0][10] = 0b111110;
    assert!(a.error(&b, 1.) > hole);
}
