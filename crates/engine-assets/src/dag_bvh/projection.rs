//! Orthographic cut comparison. Both candidates use the same bounds,
//! sample grid and view directions. The first and last intersections keep
//! backlit geometry from hiding behind an otherwise identical silhouette.
use super::{DagVoxel, MeshAsset};
use crate::{BakeSurface, ShadingModel, coverage::raster};
use glam::{Mat3, Vec2, Vec3};

const N: usize = u32::BITS as usize;
const VIEWS: usize = 7;
const DIAGONALS: [Vec3; 4] = [
    Vec3::new(1., 1., 1.),
    Vec3::new(-1., 1., 1.),
    Vec3::new(1., -1., 1.),
    Vec3::new(-1., -1., 1.),
];

#[derive(Clone, Copy)]
struct View {
    rotation: Mat3,
    pitch: f32,
}
impl View {
    fn new(index: usize, extent: Vec3) -> Self {
        let (x, y, z) = match index {
            0 => (Vec3::X, Vec3::Y, Vec3::Z),
            1 => (Vec3::Y, Vec3::Z, Vec3::X),
            2 => (Vec3::Z, Vec3::X, Vec3::Y),
            i => {
                let z = DIAGONALS[i - 3].normalize();
                let x = Vec3::new(z.y, -z.x, 0.).normalize();
                (x, z.cross(x), z)
            }
        };
        let half = x.abs().dot(extent).max(y.abs().dot(extent));
        Self {
            rotation: Mat3::from_cols(x, y, z).transpose(),
            pitch: (2. * half / N as f32).max(1e-6),
        }
    }
    fn point(self, p: Vec3) -> Vec3 {
        self.rotation * p / self.pitch + Vec3::splat((N - 1) as f32 * 0.5)
    }
}

#[derive(Clone, Copy)]
struct Layer {
    depth: f32,
    emission: Vec3,
}

struct Energy {
    pixels: Vec<[Layer; 2]>,
    flux: [Vec3; 2],
}
impl Energy {
    fn new() -> Self {
        let empty = Layer {
            depth: f32::NEG_INFINITY,
            emission: Vec3::ZERO,
        };
        Self {
            pixels: vec![[empty; 2]; N * N],
            flux: [Vec3::ZERO; 2],
        }
    }
    fn write(&mut self, x: usize, y: usize, z: [f32; 2], color: Vec3) {
        let pixel = &mut self.pixels[x + N * y];
        for (side, depth) in z.into_iter().enumerate() {
            let old = &mut pixel[side];
            if depth > old.depth {
                self.flux[side] += color - old.emission;
                *old = Layer {
                    depth,
                    emission: color,
                };
            }
        }
    }
}

pub(super) struct Projection {
    center: Vec3,
    views: [View; VIEWS],
    masks: [[u32; N]; VIEWS],
    flux: [[Vec3; 2]; VIEWS],
}

#[derive(Clone, Copy, Default)]
pub(super) struct Difference {
    pub area: f32,
    pub outline: f32,
    pub energy: f32,
    pub area_ratio: f32,
}

impl Difference {
    pub fn loss(self, scale: f32) -> f32 {
        0.5 * (scale * self.area + self.outline.min(scale)) + scale * self.energy
    }
}

fn emitted(s: Option<&BakeSurface>, sample: crate::appearance::Sample) -> Vec3 {
    match s.map(|m| m.material.shading) {
        Some(ShadingModel::Emitter) => sample.emission.max(sample.color),
        Some(ShadingModel::Pbr | ShadingModel::Toon) if sample.emission.max_element() > 0.05 => {
            sample.emission + sample.color * 0.25
        }
        _ => sample.emission,
    }
}

impl Projection {
    pub fn new(bounds: ([f32; 3], [f32; 3]), padding: f32) -> Self {
        Self {
            center: bounds.0.into(),
            views: std::array::from_fn(|i| {
                View::new(i, Vec3::from(bounds.1) + Vec3::splat(padding))
            }),
            masks: [[0; N]; VIEWS],
            flux: [[Vec3::ZERO; 2]; VIEWS],
        }
    }

    pub fn triangles(
        mut self,
        mesh: &MeshAsset,
        surface: Option<&BakeSurface>,
        tris: &[[u32; 3]],
    ) -> Self {
        let lit = surface.is_some_and(|s| {
            let m = &s.material;
            m.program.is_some() || m.shading == ShadingModel::Emitter || m.emissive != [0.; 3]
        });
        let resolve = surface.filter(|s| lit || s.material.alpha_cutoff > 0.);
        for (i, &view) in self.views.iter().enumerate() {
            let mut energy = lit.then(Energy::new);
            let rows = &mut self.masks[i];
            for tri in tris {
                let p =
                    tri.map(|v| view.point(Vec3::from(mesh.positions[v as usize]) - self.center));
                let uv = resolve.map(|_| {
                    tri.map(|v| Vec2::from(mesh.uvs.get(v as usize).copied().unwrap_or_default()))
                });
                raster::<N>(p, |x, y, w| {
                    if let (Some(s), Some(t)) = (resolve, uv) {
                        let coord = t[0] * w.x + t[1] * w.y + t[2] * w.z;
                        if !s.accepts(coord) {
                            return;
                        }
                        if let Some(e) = &mut energy {
                            let z = Vec3::from(p.map(|v| v.z)).dot(w);
                            let sample = s.sample(coord);
                            let color = emitted(Some(s), sample);
                            e.write(x, y, [z, -z], color);
                        }
                    }
                    rows[y] |= 1 << x;
                });
            }
            if let Some(e) = energy {
                self.flux[i] = e.flux;
            }
        }
        self
    }

    pub fn cells<'v>(
        mut self,
        voxels: impl Iterator<Item = &'v DagVoxel>,
        surface: Option<&BakeSurface>,
    ) -> Self {
        let mut cells: Vec<_> = voxels.filter(|v| v.coverage > 0.).collect();
        let lit = cells
            .iter()
            .any(|v| emitted(surface, v.sample) != Vec3::ZERO);
        if lit {
            cells.sort_unstable_by_key(|v| v.pos.to_array().map(f32::to_bits));
        }
        for (i, &view) in self.views.iter().enumerate() {
            let mut energy = lit.then(Energy::new);
            let rows = &mut self.masks[i];
            let inv = view.rotation.transpose();
            let ray = inv.z_axis;
            // Slab intersection of a parallel ray with a real voxel cube.
            // Axial opaque boxes can fill a span with a single bit operation.
            let extent = inv
                .x_axis
                .abs()
                .element_sum()
                .max(inv.y_axis.abs().element_sum());
            for cell in &cells {
                let c = view.point(cell.pos - self.center);
                let h = 0.5 * cell.size / view.pitch;
                let radius = h * extent;
                let lo = (c.truncate() - Vec2::splat(radius))
                    .ceil()
                    .clamp(Vec2::ZERO, Vec2::splat(N as f32))
                    .as_uvec2();
                let end = (c.truncate() + Vec2::splat(radius))
                    .ceil()
                    .clamp(Vec2::ZERO, Vec2::splat(N as f32))
                    .as_uvec2();
                if i < 3 && !lit {
                    let mask = ((1u64 << end.x) - (1u64 << lo.x)) as u32;
                    for row in &mut rows[lo.y as usize..end.y as usize] {
                        *row |= mask;
                    }
                    continue;
                }
                for y in lo.y..end.y {
                    for x in lo.x..end.x {
                        let (near, far) = if i < 3 {
                            (-h, h)
                        } else {
                            let offset = inv * Vec3::new(x as f32 - c.x, y as f32 - c.y, 0.);
                            let mid = -offset / ray;
                            let r = Vec3::splat(h) / ray.abs();
                            ((mid - r).max_element(), (mid + r).min_element())
                        };
                        if near >= far {
                            continue;
                        }
                        rows[y as usize] |= 1 << x;
                        if let Some(e) = &mut energy {
                            e.write(
                                x as usize,
                                y as usize,
                                [c.z + far, -c.z - near],
                                emitted(surface, cell.sample),
                            );
                        }
                    }
                }
            }
            if let Some(e) = energy {
                self.flux[i] = e.flux;
            }
        }
        self
    }

    pub fn difference(&self, other: &Self) -> Difference {
        let mut union = 0;
        let mut changed = 0;
        let mut before = 0;
        let mut after = 0;
        let mut edge = 0.;
        let mut spans = 0;
        let mut delta = 0.;
        let mut power = 0.;
        for (i, view) in self.views.iter().enumerate() {
            for (&a, &b) in self.masks[i].iter().zip(&other.masks[i]) {
                union += (a | b).count_ones();
                changed += (a ^ b).count_ones();
                before += a.count_ones();
                after += b.count_ones();
                if a != 0 && b != 0 {
                    edge += view.pitch
                        * (a.leading_zeros().abs_diff(b.leading_zeros())
                            + a.trailing_zeros().abs_diff(b.trailing_zeros()))
                            as f32;
                    spans += 2;
                }
            }
            for (&a, &b) in self.flux[i].iter().zip(&other.flux[i]) {
                delta += (a - b).length();
                power += a.length() + b.length();
            }
        }
        Difference {
            area: changed as f32 / union.max(1) as f32,
            area_ratio: before as f32 / after.max(1) as f32,
            outline: edge / spans.max(1) as f32,
            energy: delta / (power + 2. * union.max(1) as f32),
        }
    }
}
#[test]
fn coverage_detects_holes_and_lateral_shift_even_at_constant_area() {
    let mut a = Projection::new(([0.; 3], [1.; 3]), 0.);
    a.masks[0][10] = 0b11111;
    let mut b = Projection::new(([0.; 3], [1.; 3]), 0.);
    b.masks = a.masks;
    assert_eq!(a.difference(&b).loss(1.), 0.);
    b.masks[0][10] = 0b11011;
    let hole = a.difference(&b).loss(1.);
    assert!(hole > 0.);
    b.masks[0][10] = 0b111110;
    assert!(a.difference(&b).loss(1.) > hole);
}

#[test]
fn oblique_holes_and_front_back_emission_survive_comparison() {
    let mut a = Projection::new(([0.; 3], [1.; 3]), 0.);
    let mut b = Projection::new(([0.; 3], [1.; 3]), 0.);
    a.masks[4][14] = 0b11111;
    b.masks[4][14] = 0b11011;
    assert!(a.difference(&b).area > 0.);
    b.masks = a.masks;
    let mut e = Energy::new();
    e.write(3, 4, [1., -1.], Vec3::X);
    e.write(3, 4, [3., -3.], Vec3::Y * 8.);
    e.write(3, 4, [2., -2.], Vec3::Z * 400.);
    assert_eq!(e.flux, [Vec3::Y * 8., Vec3::X]);
    a.flux[4] = e.flux;
    b.flux[4] = [e.flux[1], e.flux[0]];
    let diff = a.difference(&b);
    assert_eq!(diff.area, 0.);
    assert!(diff.energy > 0.2);
}
