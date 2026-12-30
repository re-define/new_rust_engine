//! 3D CSR spatial acceleration grid over LOD-0 mesh triangles for box-clipped ray voxelization.

mod intersect;

pub(super) use intersect::{inverse_direction, tri_intersects_box};

use super::MAX_CLUSTER_BONE_INFLUENCES;
use crate::types::MeshAsset;
use glam::{Vec2, Vec3};
use intersect::intersect_ray_tri;

/// Sparse weighted bone-vote container preserving true `u16` skeleton bone indices
/// (`0..=u16::MAX`) up to `MAX_CLUSTER_BONE_INFLUENCES` distinct bones per triangle/voxel,
/// preventing bone indices `>= MAX_CLUSTER_BONE_INFLUENCES` from folding onto slot 11.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct BoneVotes {
    entries: [(u16, f32); MAX_CLUSTER_BONE_INFLUENCES],
    len: u8,
}

impl BoneVotes {
    #[inline]
    pub(super) fn add(&mut self, bone: u16, weight: f32) {
        if weight <= 0.0 || !weight.is_finite() {
            return;
        }
        let n = self.len as usize;
        for (id, vote) in &mut self.entries[..n] {
            if *id == bone {
                *vote += weight;
                return;
            }
        }
        if n < MAX_CLUSTER_BONE_INFLUENCES {
            self.entries[n] = (bone, weight);
            self.len += 1;
            return;
        }
        // Replace the weakest slot only when the incoming vote is stronger.
        let mut min_i = 0usize;
        let mut min_w = self.entries[0].1;
        for (i, &(_, vote)) in self.entries.iter().enumerate().skip(1) {
            if vote < min_w {
                min_w = vote;
                min_i = i;
            }
        }
        if weight > min_w {
            self.entries[min_i] = (bone, weight);
        }
    }

    #[inline]
    pub(super) fn scale(&mut self, factor: f32) {
        for i in 0..self.len as usize {
            self.entries[i].1 *= factor;
        }
    }

    #[inline]
    pub(super) fn merge_scaled(&mut self, other: &Self, self_scale: f32, other_scale: f32) {
        self.scale(self_scale);
        for &(bone, weight) in other.as_slice() {
            self.add(bone, weight * other_scale);
        }
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[(u16, f32)] {
        &self.entries[..self.len as usize]
    }
}

pub(super) struct MeshTriRecord {
    pub(super) p: [Vec3; 3],
    normals: [Vec3; 3],
    uvs: [Vec2; 3],
    pub(super) bones: BoneVotes,
}

impl MeshTriRecord {
    // Evaluate the same smooth vertex normals and UVs as the triangle path.
    // The sign of a leaf normal affects two-sided transmission, including
    // downward facing leaves. Never orient all faces towards world up.
    pub(super) fn sample(&self, u: f32, v: f32) -> (Vec3, Vec2) {
        let w = (1. - u - v).max(0.);
        let [a, b, c] = self.normals;
        let n = (a * w + b * u + c * v).normalize_or(a);
        let [a, b, c] = self.uvs;
        (n, a * w + b * u + c * v)
    }
}

/// Fast 3D CSR Spatial Acceleration Grid over the original LOD-0 mesh triangles, mirroring UE 5.7
/// `DAG.RayTracingScene` (`Cluster.cpp:1767, 1857`): EVERY voxel DAG level (including coarse parent
/// levels!) traces box-clipped rays directly against the exact original leaves/needles (ZERO bloat!).
pub(super) struct MeshRayGrid {
    pub(super) surface: Option<std::sync::Arc<crate::BakeSurface>>,
    pub(super) vertex_palette: bool,
    pub(super) tris: Vec<MeshTriRecord>,
    origin: Vec3,
    cell_size: f32,
    inv_cell_size: f32,
    dims: [usize; 3],
    cell_offsets: Vec<u32>,
    cell_tris: Vec<u32>,
}

#[inline]
fn clamp_cell(p: Vec3, origin: Vec3, inv_cell_size: f32, dims: [usize; 3]) -> [usize; 3] {
    [
        (((p.x - origin.x) * inv_cell_size).floor() as isize).clamp(0, dims[0] as isize - 1)
            as usize,
        (((p.y - origin.y) * inv_cell_size).floor() as isize).clamp(0, dims[1] as isize - 1)
            as usize,
        (((p.z - origin.z) * inv_cell_size).floor() as isize).clamp(0, dims[2] as isize - 1)
            as usize,
    ]
}

fn build_tri_records(mesh: &MeshAsset, lod0_tris: &[[u32; 3]]) -> (Vec<MeshTriRecord>, Vec3, Vec3) {
    let has_skin = mesh.has_skin_stream();
    let mut tris = Vec::with_capacity(lod0_tris.len());
    let mut bmin = Vec3::splat(f32::INFINITY);
    let mut bmax = Vec3::splat(f32::NEG_INFINITY);

    for &t in lod0_tris {
        let p = [
            Vec3::from_array(mesh.positions[t[0] as usize]),
            Vec3::from_array(mesh.positions[t[1] as usize]),
            Vec3::from_array(mesh.positions[t[2] as usize]),
        ];
        for &vp in &p {
            bmin = bmin.min(vp);
            bmax = bmax.max(vp);
        }
        let cross = (p[1] - p[0]).cross(p[2] - p[0]);
        let len = cross.length();
        let raw_n = if len > 1e-6 { cross / len } else { Vec3::Y };
        let normals = t.map(|i| {
            mesh.normals
                .get(i as usize)
                .map_or(raw_n, |&n| Vec3::from(n).normalize_or(raw_n))
        });
        let mut tri_uvs = [Vec2::ZERO; 3];
        let mut bones = BoneVotes::default();
        for k in 0..3 {
            let vi = t[k] as usize;
            if let Some(&uv) = mesh.uvs.get(vi) {
                tri_uvs[k] = Vec2::from_array(uv);
            }
            if has_skin {
                let jj = mesh.joints[vi];
                let ww = mesh.weights[vi];
                for lane in 0..4 {
                    bones.add(jj[lane], ww[lane] * (1.0 / 3.0));
                }
            }
        }
        tris.push(MeshTriRecord {
            p,
            normals,
            uvs: tri_uvs,
            bones,
        });
    }
    (tris, bmin, bmax)
}

impl MeshRayGrid {
    #[inline]
    fn cell_coord(&self, p: Vec3) -> [usize; 3] {
        clamp_cell(p, self.origin, self.inv_cell_size, self.dims)
    }

    pub(super) fn build(mesh: &MeshAsset, lod0_tris: &[[u32; 3]]) -> Self {
        let is_uv_encoded_ao = mesh
            .flags
            .contains(crate::types::MeshFlags::UV_BAKED_VERTEX_ATTRS);
        let (tris, bmin, bmax) = build_tri_records(mesh, lod0_tris);

        let ext = (bmax - bmin).max(Vec3::splat(1e-3));
        let max_axis = ext.max_element();
        let cell_size = (max_axis / 56.0).max(0.012);
        let inv_cell_size = 1.0 / cell_size;
        let pad = Vec3::splat(cell_size * 0.25);
        let origin = bmin - pad;
        let span = (bmax + pad) - origin;
        let dims = [
            ((span.x * inv_cell_size).ceil() as usize).clamp(1, 64),
            ((span.y * inv_cell_size).ceil() as usize).clamp(1, 64),
            ((span.z * inv_cell_size).ceil() as usize).clamp(1, 64),
        ];
        let total_cells = dims[0] * dims[1] * dims[2];
        let mut counts = vec![0u32; total_cells];
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(tris.len() * 2);

        let half = cell_size * 0.5005;
        for (ti, tri) in tris.iter().enumerate() {
            let tmin = tri.p[0].min(tri.p[1]).min(tri.p[2]);
            let tmax = tri.p[0].max(tri.p[1]).max(tri.p[2]);
            let g0 = clamp_cell(tmin, origin, inv_cell_size, dims);
            let g1 = clamp_cell(tmax, origin, inv_cell_size, dims);
            let n_span = (g1[0] - g0[0] + 1) * (g1[1] - g0[1] + 1) * (g1[2] - g0[2] + 1);
            if n_span <= 512 {
                for gz in g0[2]..=g1[2] {
                    let cz = origin.z + (gz as f32 + 0.5) * cell_size;
                    for gy in g0[1]..=g1[1] {
                        let cy = origin.y + (gy as f32 + 0.5) * cell_size;
                        for gx in g0[0]..=g1[0] {
                            let cx = origin.x + (gx as f32 + 0.5) * cell_size;
                            if tri_intersects_box(
                                tri.p[0],
                                tri.p[1],
                                tri.p[2],
                                Vec3::new(cx, cy, cz),
                                half,
                            ) {
                                let ci = (gz * dims[1] + gy) * dims[0] + gx;
                                counts[ci] += 1;
                                pairs.push((ci as u32, ti as u32));
                            }
                        }
                    }
                }
            } else {
                // Rare giant triangle: insert into every covered grid cell within bounds
                for gz in g0[2]..=g1[2] {
                    for gy in g0[1]..=g1[1] {
                        for gx in g0[0]..=g1[0] {
                            let ci = (gz * dims[1] + gy) * dims[0] + gx;
                            counts[ci] += 1;
                            pairs.push((ci as u32, ti as u32));
                        }
                    }
                }
            }
        }

        let mut cell_offsets = vec![0u32; total_cells + 1];
        for i in 0..total_cells {
            cell_offsets[i + 1] = cell_offsets[i] + counts[i];
        }
        let mut cell_tris = vec![0u32; cell_offsets[total_cells] as usize];
        let mut write_pos = cell_offsets[..total_cells].to_vec();
        for (ci, ti) in pairs {
            let idx = write_pos[ci as usize] as usize;
            cell_tris[idx] = ti;
            write_pos[ci as usize] += 1;
        }

        Self {
            surface: mesh.bake_surface.clone(),
            vertex_palette: is_uv_encoded_ao
                || mesh.bake_surface.as_ref().is_some_and(|s| {
                    s.material
                        .flags
                        .contains(crate::MaterialFlags::VERTEX_PALETTE)
                }),
            tris,
            origin,
            cell_size,
            inv_cell_size,
            dims,
            cell_offsets,
            cell_tris,
        }
    }

    /// Exact 3D Amanatides–Woo DDA closest-hit raycast strictly within `[0, t_max]` against LOD-0 triangles.
    pub(super) fn trace_ray(&self, orig: Vec3, dir: Vec3, t_max: f32) -> Option<(usize, f32, f32)> {
        if self.tris.is_empty() || t_max <= 0.0 {
            return None;
        }
        let g_max = self.origin
            + Vec3::new(
                self.dims[0] as f32,
                self.dims[1] as f32,
                self.dims[2] as f32,
            ) * self.cell_size;
        let inv_d = inverse_direction(dir);

        let t0v = (self.origin - orig) * inv_d;
        let t1v = (g_max - orig) * inv_d;
        let t_enter = t0v.min(t1v).max_element().max(0.0);
        let t_exit = t0v.max(t1v).min_element().min(t_max);
        if t_enter > t_exit {
            return None;
        }

        let start_p = orig + dir * t_enter;
        let [start_x, start_y, start_z] = self.cell_coord(start_p);
        let mut gx = start_x as isize;
        let mut gy = start_y as isize;
        let mut gz = start_z as isize;

        let axis_dda = |o: f32, d: f32, inv: f32, g: isize, org: f32| -> (isize, f32, f32) {
            let step = if d >= 0.0 { 1 } else { -1 };
            let next_b = org + (g + isize::from(step > 0)) as f32 * self.cell_size;
            if d.abs() > 1e-7 {
                (step, (next_b - o) * inv, self.cell_size * inv.abs())
            } else {
                (step, f32::INFINITY, f32::INFINITY)
            }
        };
        let (step_x, mut tmax_x, tdelta_x) = axis_dda(orig.x, dir.x, inv_d.x, gx, self.origin.x);
        let (step_y, mut tmax_y, tdelta_y) = axis_dda(orig.y, dir.y, inv_d.y, gy, self.origin.y);
        let (step_z, mut tmax_z, tdelta_z) = axis_dda(orig.z, dir.z, inv_d.z, gz, self.origin.z);

        let mut best_t = t_max;
        let mut best_hit: Option<(usize, f32, f32)> = None;

        for _ in 0..128 {
            let ci = (gz as usize * self.dims[1] + gy as usize) * self.dims[0] + gx as usize;
            let s = self.cell_offsets[ci] as usize;
            let e = self.cell_offsets[ci + 1] as usize;
            for &ti_u32 in &self.cell_tris[s..e] {
                let ti = ti_u32 as usize;
                let tri = &self.tris[ti];
                if let Some((t, bu, bv)) =
                    intersect_ray_tri(orig, dir, tri.p[0], tri.p[1], tri.p[2], best_t)
                {
                    if self.surface.as_ref().is_some_and(|s| {
                        s.material.alpha_cutoff > 0. && !s.accepts(tri.sample(bu, bv).1)
                    }) {
                        continue;
                    }
                    best_t = t;
                    best_hit = Some((ti, bu, bv));
                }
            }

            let next_t = tmax_x.min(tmax_y).min(tmax_z);
            if best_hit.is_some() && best_t <= next_t {
                break;
            }
            if next_t > t_exit {
                break;
            }

            if tmax_x <= tmax_y && tmax_x <= tmax_z {
                gx += step_x;
                if gx < 0 || gx >= self.dims[0] as isize {
                    break;
                }
                tmax_x += tdelta_x;
            } else if tmax_y <= tmax_z {
                gy += step_y;
                if gy < 0 || gy >= self.dims[1] as isize {
                    break;
                }
                tmax_y += tdelta_y;
            } else {
                gz += step_z;
                if gz < 0 || gz >= self.dims[2] as isize {
                    break;
                }
                tmax_z += tdelta_z;
            }
        }

        best_hit
    }

    /// Fallback lookup only when ALL candidate voxels of a sparse group missed all rays (`Cluster.cpp:2176`).
    pub(super) fn nearest_tri_in_cell(&self, pt: Vec3) -> usize {
        let [gx, gy, gz] = self.cell_coord(pt);
        let ci = (gz * self.dims[1] + gy) * self.dims[0] + gx;
        let s = self.cell_offsets[ci] as usize;
        let e = self.cell_offsets[ci + 1] as usize;
        if s < e {
            return self.cell_tris[s] as usize;
        }
        // Check immediate 26-neighbor cells
        for dz in -1isize..=1 {
            let nz = gz as isize + dz;
            if nz < 0 || nz >= self.dims[2] as isize {
                continue;
            }
            for dy in -1isize..=1 {
                let ny = gy as isize + dy;
                if ny < 0 || ny >= self.dims[1] as isize {
                    continue;
                }
                for dx in -1isize..=1 {
                    let nx = gx as isize + dx;
                    if nx < 0 || nx >= self.dims[0] as isize {
                        continue;
                    }
                    let nci =
                        (nz as usize * self.dims[1] + ny as usize) * self.dims[0] + nx as usize;
                    let ns = self.cell_offsets[nci] as usize;
                    let ne = self.cell_offsets[nci + 1] as usize;
                    if ns < ne {
                        return self.cell_tris[ns] as usize;
                    }
                }
            }
        }
        0
    }
}
