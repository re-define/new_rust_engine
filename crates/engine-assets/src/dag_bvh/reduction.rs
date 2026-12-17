//! Choose one legal parent or retain the current cut. Both candidates
//! see the same projection, parenting floor and authored material.
use super::{
    CutStats, DagVoxel, MeshRayGrid,
    qem::{self, Metric},
    quality::{Frame, Reference},
    voxelize_group_child_voxels_sggx, voxelize_group_triangles_sggx,
};
use glam::Vec3;
use std::collections::{HashMap, HashSet};

type Cells = HashMap<[i32; 3], DagVoxel>;

pub(super) enum Parent {
    Retain,
    Triangles(Vec<[u32; 3]>, f32),
    Voxels {
        size: f32,
        cells: Cells,
        extra: Vec<DagVoxel>,
        error: f32,
    },
}

pub(super) struct Group<'a> {
    pub metric: Metric<'a>,
    pub bounds: ([f32; 3], [f32; 3]),
    pub radius: f32,
    pub mesh_height: f32,
    pub child_error: f32,
    pub stats: &'a mut CutStats,
}

impl Group<'_> {
    fn floor(&self) -> f32 {
        self.child_error * 1.22 + self.mesh_height * 0.0012
    }
    fn frame(&self, size: f32) -> Frame {
        Frame {
            bounds: self.bounds,
            scale: (self.radius * 0.05).max(size),
        }
    }

    fn fit(
        &mut self,
        requested: f32,
        limits: (f32, f32),
        project: impl Fn(Frame) -> Reference,
        voxelize: impl Fn(f32) -> (Cells, Vec<DagVoxel>),
    ) -> (Reference, Parent) {
        let mut size = requested;
        let mut retry = true;
        loop {
            let reference = project(self.frame(size));
            let (cells, extra) = voxelize(size);
            match reference.voxel_loss(cells.values(), self.metric.surface) {
                Ok(loss) => {
                    let error = (0.9 * size).max(self.floor()).max(self.radius * 0.012) + loss;
                    return (
                        reference,
                        Parent::Voxels {
                            size,
                            cells,
                            extra,
                            error,
                        },
                    );
                }
                Err(factor) => {
                    self.stats.voxel_rejections = self.stats.voxel_rejections.saturating_add(1);
                    let adjusted = (size * factor.clamp(0.5, 1.8)).clamp(limits.0, limits.1);
                    if !retry || cells.is_empty() || (adjusted - size).abs() < 0.1 * size {
                        return (reference, Parent::Retain);
                    }
                    // One retry only. Keep the original cell budget and
                    // reproject the source if the footprint grew.
                    retry = false;
                    size = adjusted;
                }
            }
        }
    }

    pub fn triangles(
        &mut self,
        tris: &[[u32; 3]],
        boundary: &HashSet<u32>,
        grid: Option<&MeshRayGrid>,
        terminal: bool,
    ) -> Parent {
        let metric = self.metric;
        let priority = metric.surface.map_or(0., crate::BakeSurface::sensitivity);
        let reduced = (tris.len() > 16)
            .then(|| {
                let target = ((tris.len() as f32 * (0.50 + 0.10 * priority)) as usize).max(10);
                qem::simplify(metric, tris, boundary, target, None)
            })
            .filter(|(cut, _)| !cut.is_empty() && cut.len() * 5 <= tris.len() * 4);
        if reduced.is_none() && grid.is_none() {
            return Parent::Retain;
        }
        let project = |frame| Reference::triangles(frame, metric.mesh, metric.surface, tris);
        let (reference, voxel) = if let Some(grid) = grid {
            let area = tris
                .iter()
                .map(|tri| {
                    let [a, b, c] = tri.map(|i| Vec3::from(metric.mesh.positions[i as usize]));
                    (b - a).cross(c - a).length() * 0.5
                })
                .sum::<f32>();
            let target = (tris.len() * 2 / 5).clamp(24, 128);
            let limits = (
                (self.mesh_height * 0.008).max(0.006),
                (self.mesh_height * 0.055).max(0.028),
            );
            let pitch = (0.75 * (area / target as f32).sqrt())
                .max(self.child_error * 0.92)
                .max(self.radius * 0.032)
                .clamp(limits.0, limits.1);
            self.fit(pitch, (0.004, limits.1), project, |s| {
                voxelize_group_triangles_sggx(metric.mesh, grid, tris, s, target)
            })
        } else {
            (project(self.frame(0.)), Parent::Retain)
        };
        let Some((cut, step)) = reduced else {
            return voxel;
        };
        let (_, loss) = reference.triangle_loss(metric.mesh, metric.surface, &cut);
        let error = (self.child_error + step.max(self.radius * 0.008)).max(self.floor()) + loss;
        if matches!(&voxel,Parent::Voxels{error:v,..} if *v<error) {
            voxel
        } else if terminal {
            Parent::Retain
        } else {
            Parent::Triangles(cut, error)
        }
    }

    pub fn cells<'a>(
        &mut self,
        visible: impl Iterator<Item = &'a DagVoxel> + Clone,
        samples: &[DagVoxel],
        child_size: f32,
        grid: &MeshRayGrid,
    ) -> Parent {
        let max = (self.mesh_height * 0.14).max(0.08);
        let min = child_size * 1.05;
        if min > max {
            return Parent::Retain;
        }
        let size = (child_size * 1.55)
            .max(self.child_error * 1.10)
            .max(self.mesh_height * 0.012)
            .min(max);
        let target = (samples.len() / 2).clamp(12, 96);
        let surface = self.metric.surface;
        self.fit(
            size,
            (min, max),
            |frame| Reference::cells(frame, visible.clone(), surface),
            |s| voxelize_group_child_voxels_sggx(grid, samples, s, target),
        )
        .1
    }
}
