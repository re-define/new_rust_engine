//! Area and orientation moments shared by the triangle, voxel and HLOD cuts.
use super::{DagVoxel, MeshAsset, Projection, projection::Difference};
use crate::{BakeSurface, appearance::Sample};
use glam::{Vec2, Vec3};

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Moments {
    area: f32,
    normal: Vec3,
    projected: Vec3,
    diagonal: Vec3,
    off_diagonal: Vec3,
    response: Sample,
}

impl Moments {
    fn add(&mut self, area: f32, n: Vec3, axis: Vec3, s: Sample) {
        self.area += area;
        self.normal += n * area;
        self.projected += axis.abs() * area;
        self.diagonal += n * n * area;
        self.off_diagonal += Vec3::new(n.x * n.y, n.y * n.z, n.z * n.x) * area;
        self.response.add(s, area);
    }
    pub fn triangles(mesh: &MeshAsset, surface: Option<&BakeSurface>, tris: &[[u32; 3]]) -> Self {
        let mut out = Self::default();
        for &tri in tris {
            let [a, b, c] = tri.map(|i| Vec3::from(mesh.positions[i as usize]));
            let cross = (b - a).cross(c - a);
            let area = 0.5 * cross.length();
            if area <= 1e-12 {
                continue;
            }
            let axis = cross / (2. * area);
            // Centroid quadrature. Use the actual triangle after endpoint
            // replacement, not the discarded vertex's previous coordinates.
            let mut n = Vec3::ZERO;
            let mut uv = Vec2::ZERO;
            for id in tri {
                let i = id as usize;
                n += mesh.normals.get(i).copied().map_or(axis, Vec3::from);
                uv += mesh.uvs.get(i).copied().map_or(Vec2::ZERO, Vec2::from);
            }
            uv /= 3.;
            if surface.is_some_and(|s| !s.accepts(uv)) {
                continue;
            }
            let sample = surface.map_or_else(Sample::default, |s| s.sample(uv));
            out.add(area, n.normalize_or(axis), axis, sample);
        }
        out
    }
    pub fn cells<'a>(iter: impl Iterator<Item = &'a DagVoxel>) -> Self {
        let mut out = Self::default();
        let mut cells = iter.collect::<Vec<_>>();
        cells.sort_unstable_by_key(|v| v.pos.to_array().map(f32::to_bits));
        for v in cells {
            if v.coverage <= 0. {
                continue;
            }
            // A cell surviving the coverage heap is opaque. Compare conditional
            // colors and orientations. The projection measures holes separately.
            let n = v.avg_nrm_dir.normalize_or(Vec3::Y);
            out.add(v.size * v.size, n, n, v.sample);
        }
        out
    }
    pub fn compare(self, other: Self, priority: f32, projection: Option<Difference>) -> CutError {
        let inv = 1. / self.area.max(1e-12);
        let rhs = 1. / other.area.max(1e-12);
        let delta = |a: Vec3, b: Vec3| (a * inv - b * rhs).length();
        let area = projection.map_or_else(
            || (self.area - other.area).abs() / self.area.max(other.area).max(1e-12),
            |d| d.area,
        );
        let normal = 0.5 * delta(self.normal, other.normal)
            + 0.25 * delta(self.diagonal, other.diagonal)
            + 0.5 * delta(self.off_diagonal, other.off_diagonal);
        let albedo = self
            .response
            .scaled(inv)
            .difference(&other.response.scaled(rhs));
        // Unfolded area is meaningful only for two triangle surfaces.
        // Cubes and triangles are compared at equal projected footprint.
        let (shape, energy) = if let Some(d) = projection {
            (0.5 * d.area, d.energy)
        } else {
            let a = self.response.emission;
            let b = other.response.emission;
            (
                area + 0.5 * delta(self.projected, other.projected),
                (a - b).length() / (self.area + other.area + a.length() + b.length()).max(1e-12),
            )
        };
        let cost = (0.3 + 0.7 * priority) * (shape + 0.75 * normal + albedo + energy);
        CutError {
            area,
            normal,
            albedo,
            energy,
            cost,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct CutError {
    area: f32,
    normal: f32,
    albedo: f32,
    energy: f32,
    pub cost: f32,
}
impl CutError {
    /// A single long-range proxy cannot fix a missing emitting patch.
    pub fn acceptable(self, priority: f32) -> bool {
        self.area < 0.12 - 0.08 * priority
            && self.normal < 0.22 - 0.11 * priority
            && self.albedo < 0.16 - 0.09 * priority
            && self.energy < 0.025
    }
}

/// One reference per group. The source and both candidates share the
/// exact projection frame, even when the voxelizer chooses a large cell.
#[derive(Clone, Copy)]
pub(super) struct Frame {
    pub bounds: ([f32; 3], [f32; 3]),
    pub scale: f32,
}
struct Cut {
    moments: Moments,
    projection: Projection,
}
impl Frame {
    fn triangles(self, mesh: &MeshAsset, surface: Option<&BakeSurface>, tris: &[[u32; 3]]) -> Cut {
        Cut {
            moments: Moments::triangles(mesh, surface, tris),
            projection: Projection::new(self.bounds, self.scale).triangles(mesh, surface, tris),
        }
    }
    fn cells<'a>(
        self,
        cells: impl Iterator<Item = &'a DagVoxel> + Clone,
        surface: Option<&BakeSurface>,
    ) -> Cut {
        Cut {
            moments: Moments::cells(cells.clone()),
            projection: Projection::new(self.bounds, self.scale).cells(cells, surface),
        }
    }
}

pub(super) struct Reference {
    frame: Frame,
    source: Cut,
    priority: f32,
}
impl Reference {
    pub fn triangles(
        frame: Frame,
        mesh: &MeshAsset,
        surface: Option<&BakeSurface>,
        tris: &[[u32; 3]],
    ) -> Self {
        Self {
            frame,
            source: frame.triangles(mesh, surface, tris),
            priority: surface.map_or(0., BakeSurface::sensitivity),
        }
    }
    pub fn cells<'a>(
        frame: Frame,
        cells: impl Iterator<Item = &'a DagVoxel> + Clone,
        surface: Option<&BakeSurface>,
    ) -> Self {
        Self {
            frame,
            source: frame.cells(cells, surface),
            priority: surface.map_or(0., BakeSurface::sensitivity),
        }
    }
    pub fn triangle_loss(
        &self,
        mesh: &MeshAsset,
        surface: Option<&BakeSurface>,
        tris: &[[u32; 3]],
    ) -> (CutError, f32) {
        let other = self.frame.triangles(mesh, surface, tris);
        let d = self.source.projection.difference(&other.projection);
        let diff = self
            .source
            .moments
            .compare(other.moments, self.priority, None);
        let loss =
            self.frame.scale * diff.cost + d.loss(self.frame.scale) * (0.35 + 0.65 * self.priority);
        (diff, loss)
    }
    pub fn voxel_loss<'a>(
        &self,
        cells: impl Iterator<Item = &'a DagVoxel> + Clone,
        surface: Option<&BakeSurface>,
    ) -> Result<f32, f32> {
        let other = self.frame.cells(cells, surface);
        let d = self.source.projection.difference(&other.projection);
        let diff = self
            .source
            .moments
            .compare(other.moments, self.priority, Some(d));
        // A cut that erases most of the silhouette or luminous response
        // is unusable even if no legal edge collapses remain.
        if d.area > 0.8 || d.energy > 0.2 || other.moments.area <= 0. {
            // At fixed cell count, projected area scales as pitch squared.
            return Err(d.area_ratio.sqrt());
        }
        Ok(self.frame.scale * diff.cost + 0.5 * d.outline.min(self.frame.scale))
    }
}

pub(super) fn triangle_loss(
    mesh: &MeshAsset,
    surface: Option<&BakeSurface>,
    before: &[[u32; 3]],
    after: &[[u32; 3]],
    bounds: ([f32; 3], [f32; 3]),
    scale: f32,
) -> (CutError, f32) {
    Reference::triangles(Frame { bounds, scale }, mesh, surface, before)
        .triangle_loss(mesh, surface, after)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AssetRegistry, MaterialAsset, ShadingModel, primitives};

    #[test]
    fn luminous_cut_retains_area_flux_and_direction_distribution() {
        let mut mesh = primitives::uv_sphere(64, 48);
        mesh.bind_bake_surface(
            &MaterialAsset {
                shading: ShadingModel::Emitter,
                emissive: [12., 3., 1.],
                roughness: 0.11,
                ..Default::default()
            },
            &AssetRegistry::new(),
        );
        let surface = mesh.bake_surface.as_deref();
        let faces = mesh
            .indices
            .chunks_exact(3)
            .map(|t| [t[0], t[1], t[2]])
            .collect::<Vec<_>>();
        let origin = Moments::triangles(&mesh, surface, &faces);
        let (cut, bound) = super::super::simplify_static_mesh(
            &mesh,
            false,
            surface,
            1800,
            faces.len() / 2,
            mesh.bounds_radius * 0.32,
        )
        .unwrap();
        let reduced = Moments::triangles(&mesh, surface, &cut);
        let bounds = (mesh.bounds_center, [mesh.bounds_radius; 3]);
        let project = || Projection::new(bounds, 0.);
        let footprint = project()
            .triangles(&mesh, surface, &faces)
            .difference(&project().triangles(&mesh, surface, &cut))
            .loss(1.);
        let diff = origin.compare(reduced, 1., None);
        let ratio = reduced.response.emission.x / origin.response.emission.x;
        println!(
            "emitting sphere {} -> {} tris, area {:.6} -> {:.6}, red flux ratio {ratio:.6}, normal error {:.6}, projected error {footprint:.6}, switch bound {bound:.6}",
            faces.len(),
            cut.len(),
            origin.area,
            reduced.area,
            diff.normal
        );
        assert!(diff.acceptable(1.));
        assert!((ratio - 1.).abs() < 0.02 && footprint < 0.03);
        let missing = Moments::triangles(&mesh, surface, &faces[..faces.len() / 2]);
        assert!(!origin.compare(missing, 1., None).acceptable(1.));
    }

    #[test]
    fn integrated_color_and_normal_changes_raise_cost_at_identical_positions() {
        let mut mesh = primitives::unit_cube();
        mesh.bind_bake_surface(
            &MaterialAsset {
                shading: ShadingModel::Foliage,
                flags: crate::MaterialFlags::VERTEX_PALETTE,
                vertex_palette_secondary: [0.05, 0.02, 0.01],
                base_color: [0.1, 0.7, 0.15, 1.],
                ..Default::default()
            },
            &AssetRegistry::new(),
        );
        mesh.uvs.fill([1., 0.5]);
        let sample = |m: &MeshAsset| Moments::triangles(m, m.bake_surface.as_deref(), &[[0, 1, 2]]);
        let leaf = sample(&mesh);
        assert_eq!(leaf.compare(leaf, 1., None).cost, 0.);
        mesh.uvs.fill([1., 0.]);
        let bark = sample(&mesh);
        let changed = leaf.compare(bark, 1., None);
        assert!(changed.albedo > 0.2 && changed.area == 0. && !changed.acceptable(1.));
        mesh.normals.fill([0., 1., 0.]);
        let n = sample(&mesh);
        mesh.normals.fill([1., 0., 0.]);
        assert!(n.compare(sample(&mesh), 1., None).normal > 0.5);
    }
}
