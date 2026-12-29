//! Garland-Heckbert simplification shared by rigid and mixed geometry.

mod fit;
mod ring;
mod solver;
#[cfg(test)]
mod tests;

use crate::types::MeshAsset;
use glam::{Vec2, Vec3};
use std::collections::{HashMap, HashSet};

/// Shared by the paged DAG and static proxy caches. Bump when the same
/// source mesh can produce a different cut without a binary format change.
pub const SIMPLIFICATION_REVISION: u32 = 11;
const NORMAL_SEAM_SQ: f32 = 0.0001;

/// Exporters split coincident vertices at UV or normal discontinuities.
/// Tolerate quantization noise (~0.6 degrees for unit normals). World-space
/// projection can ignore UV seams, never hard normals or packed attributes.
pub(super) fn simplification_vertices(mesh: &MeshAsset, world_uv: bool) -> Vec<u32> {
    if !mesh.joints.is_empty() || !mesh.weights.is_empty() {
        return Vec::new();
    }
    let preserve_uv = !world_uv
        || mesh
            .flags
            .contains(crate::types::MeshFlags::UV_BAKED_VERTEX_ATTRS);
    let mut first = HashMap::with_capacity(mesh.positions.len());
    let bits = |x: f32| if x == 0. { 0 } else { x.to_bits() };
    mesh.positions
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let uv = mesh
                .uvs
                .get(i)
                .filter(|_| preserve_uv)
                .map(|uv| uv.map(bits));
            let j = *first.entry((p.map(bits), uv)).or_insert(i);
            let normal = |k| mesh.normals.get(k).copied().map(Vec3::from_array);
            match (normal(i), normal(j)) {
                (Some(a), Some(b)) if a.distance_squared(b) <= NORMAL_SEAM_SQ => j as u32,
                (None, None) => j as u32,
                _ => i as u32,
            }
        })
        .collect()
}

/// Within a chart the geometry solver fits continuous attributes. Topology
/// locks authored UV seams and hard normals before edge selection.
#[derive(Clone, Copy)]
struct Vertex {
    pos: Vec3,
    n: Vec3,
    uv: Vec2,
}

#[derive(Clone, Copy)]
struct Metric<'a> {
    mesh: &'a MeshAsset,
    surface: Option<&'a crate::BakeSurface>,
    world_uv: bool,
}

impl Metric<'_> {
    fn vertex(self, i: usize) -> Vertex {
        let n = self
            .mesh
            .normals
            .get(i)
            .copied()
            .map_or(Vec3::ZERO, Vec3::from);
        let uv = if self.world_uv {
            Vec2::ZERO
        } else {
            self.mesh.uvs.get(i).copied().map_or(Vec2::ZERO, Vec2::from)
        };
        Vertex {
            pos: self.mesh.positions[i].into(),
            n,
            uv,
        }
    }
}

#[cfg(test)]
pub(super) fn simplify_group_qem(
    positions: &[[f32; 3]],
    group_tris: &[[u32; 3]],
    locked: &HashSet<u32>,
    target: usize,
) -> (Vec<[u32; 3]>, f32) {
    let mut m = crate::primitives::unit_cube();
    m.positions = positions.to_vec();
    m.normals.clear();
    m.uvs.clear();
    simplify(
        Metric {
            mesh: &m,
            surface: None,
            world_uv: false,
        },
        group_tris,
        locked,
        target,
        None,
    )
}

/// A representation switch needs a world-space displacement bound. Track the
/// radius of the accumulated source vertices around every live endpoint. The
/// cluster baker keeps its existing quadric error metric and pays no extra storage.
pub fn simplify_static_mesh(
    mesh: &MeshAsset,
    world_uv: bool,
    surface: Option<&crate::BakeSurface>,
    target: usize,
    max_triangles: usize,
    max_displacement: f32,
) -> Option<(Vec<[u32; 3]>, f32)> {
    let (faces, remainder) = mesh.indices.as_chunks::<3>();
    if !mesh.joints.is_empty() || !mesh.weights.is_empty() || !remainder.is_empty() {
        return None;
    }
    let map = simplification_vertices(mesh, world_uv);
    let mut triangles = Vec::with_capacity(faces.len());
    for ids in faces {
        triangles.push([
            *map.get(ids[0] as usize)?,
            *map.get(ids[1] as usize)?,
            *map.get(ids[2] as usize)?,
        ]);
    }
    let (after, limit) = simplify(
        Metric {
            mesh,
            surface,
            world_uv,
        },
        &triangles,
        &HashSet::new(),
        target,
        Some(max_displacement),
    );
    // Do not build two surface trees for a template that cannot be used.
    if after.is_empty() || after.len() > max_triangles {
        return None;
    }
    let (stats, loss) = super::quality::triangle_loss(
        mesh,
        surface,
        &triangles,
        &after,
        (mesh.bounds_center, [mesh.bounds_radius; 3]),
        mesh.bounds_radius * 0.035,
    );
    if !stats.acceptable(surface.map_or(0., crate::BakeSurface::sensitivity)) {
        return None;
    }
    let bound = super::surface::bound(&mesh.positions, &triangles, &after, limit);
    Some((after, bound + loss))
}

/// The HLOD template path references the original mesh. Only DAG parents
/// own a vertex stream in which a new position can safely be allocated.
pub(super) struct Reduction {
    pub triangles: Vec<[u32; 3]>,
    pub error: f32,
    generated: Vec<(Vertex, u32)>,
}

impl Reduction {
    pub fn commit(self, mesh: &mut MeshAsset) -> Vec<[u32; 3]> {
        if self.generated.is_empty() {
            return self.triangles;
        }
        let count = mesh.positions.len();
        let skin = mesh.has_skin_stream();
        mesh.normals.resize(count, [0., 1., 0.]);
        mesh.uvs.resize(count, [0.; 2]);
        for (v, src) in self.generated {
            mesh.positions.push(v.pos.to_array());
            mesh.normals.push(v.n.to_array());
            mesh.uvs.push(v.uv.to_array());
            if skin {
                mesh.joints.push(mesh.joints[src as usize]);
                mesh.weights.push(mesh.weights[src as usize]);
            }
        }
        self.triangles
    }
}

pub(super) fn reduce_patch(
    mesh: &MeshAsset,
    faces: &[[u32; 3]],
    locked: &HashSet<u32>,
    target: usize,
) -> Reduction {
    // Packed UVs are discrete payloads. Interpolating them can change the
    // selected material, even when two positions lie on the same plane.
    let movable = !mesh
        .flags
        .contains(crate::types::MeshFlags::UV_BAKED_VERTEX_ATTRS);
    solver::solve(
        Metric {
            mesh,
            surface: None,
            world_uv: false,
        },
        faces,
        locked,
        target,
        None,
        movable,
    )
}

fn simplify(
    metric: Metric<'_>,
    group_tris: &[[u32; 3]],
    locked_global_verts: &HashSet<u32>,
    target_tris: usize,
    max_displacement: Option<f32>,
) -> (Vec<[u32; 3]>, f32) {
    let cut = solver::solve(
        metric,
        group_tris,
        locked_global_verts,
        target_tris,
        max_displacement,
        false,
    );
    (cut.triangles, cut.error)
}
