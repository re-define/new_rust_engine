//! Triangle and volume cuts compete in object-space length units.
//! Materials participate in shading and alpha coverage, never as an LOD bias.
use super::{
    CutStats, DagVoxel, MAX_BRICKS_PER_VOXEL_CLUSTER, MAX_VOXEL_CELLS, MeshAsset, MeshRayGrid, qem,
    voxelize_group_child_voxels_sggx, voxelize_group_triangles_sggx,
};
use glam::Vec3;
use std::collections::{HashMap, HashSet};

type Cells = HashMap<[i32; 3], DagVoxel>;

pub(super) enum Parent {
    Retain,
    Triangles(qem::Reduction, f32),
    Voxels {
        size: f32,
        cells: Cells,
        extra: Vec<DagVoxel>,
        error: f32,
    },
}

pub(super) struct Group<'a> {
    pub mesh: &'a MeshAsset,
    pub child_error: f32,
    pub children: usize,
    pub stats: &'a mut CutStats,
}

impl Group<'_> {
    fn error(&self, local: f32) -> f32 {
        // Ties need only one representable step for the strict cut invariant.
        // A flat patch is independent of the height of the rest of the mesh.
        local.max(self.child_error.next_up()).max(f32::MIN_POSITIVE)
    }

    fn fit(
        &mut self,
        mut pitch: f32,
        ceiling: f32,
        voxelize: impl Fn(f32) -> (Cells, Vec<DagVoxel>),
    ) -> Parent {
        let budget = self.children.div_ceil(2) * MAX_BRICKS_PER_VOXEL_CLUSTER;
        // Grow cells only to meet the brick budget. Stop when a triangle cut
        // is already as accurate, or there is no occupied surface to replace.
        for _ in 0..6 {
            if !pitch.is_finite() || self.error(pitch) >= ceiling {
                break;
            }
            let (cells, extra) = voxelize(pitch);
            let occupied = cells
                .keys()
                .map(|p| p.map(|x| x.div_euclid(4)))
                .collect::<HashSet<_>>();
            if !cells.is_empty() && occupied.len() <= budget {
                return Parent::Voxels {
                    size: pitch,
                    cells,
                    extra,
                    error: self.error(pitch),
                };
            }
            if cells.is_empty() {
                break;
            }
            pitch *= 1.2;
        }
        self.stats.voxel_rejections = self.stats.voxel_rejections.saturating_add(1);
        Parent::Retain
    }

    pub fn triangles(
        &mut self,
        tris: &[[u32; 3]],
        boundary: &HashSet<u32>,
        grid: Option<&MeshRayGrid>,
        terminal: bool,
    ) -> Parent {
        let mesh = self.mesh;
        let reduced = (tris.len() > 16)
            .then(|| qem::reduce_patch(mesh, tris, boundary, (tris.len() / 2).max(10)))
            .filter(|r| {
                !r.triangles.is_empty()
                    && r.triangles.len() * 5 <= tris.len() * 4
                    && r.error.is_finite()
            });
        let triangle_error = reduced
            .as_ref()
            .map_or(f32::INFINITY, |r| self.error(r.error));
        if let Some(grid) = grid {
            let area = tris
                .iter()
                .map(|t| {
                    let [a, b, c] = t.map(|i| Vec3::from(mesh.positions[i as usize]));
                    (b - a).cross(c - a).length() * 0.5
                })
                .sum::<f32>();
            let target = (tris.len() * 2 / 5).clamp(24, MAX_VOXEL_CELLS);
            let pitch = (0.75 * (area / target as f32).sqrt())
                .max(self.child_error)
                .max(0.004);
            let voxel = self.fit(pitch, triangle_error, |s| {
                voxelize_group_triangles_sggx(mesh, grid, tris, s, target)
            });
            if matches!(voxel, Parent::Voxels { .. }) {
                return voxel;
            }
        }
        match reduced {
            Some(cut) if !terminal => Parent::Triangles(cut, triangle_error),
            _ => Parent::Retain,
        }
    }

    pub fn cells(&mut self, samples: &[DagVoxel], child_size: f32, grid: &MeshRayGrid) -> Parent {
        let size = (child_size * 1.55).max(self.child_error).max(0.006);
        let target = (samples.len() / 2).clamp(12, 96);
        self.fit(size, f32::INFINITY, |s| {
            voxelize_group_child_voxels_sggx(grid, samples, s, target)
        })
    }
}
