//! 3D CSR spatial acceleration grid over LOD-0 mesh triangles for box-clipped ray voxelization.

use super::MAX_CLUSTER_BONE_INFLUENCES;
use crate::types::MeshAsset;
use glam::{Vec2, Vec3};

/// Exact Möller–Trumbore ray-triangle intersection (double-sided) returning hit distance `t` in `[0, t_max]`.
#[inline]
fn intersect_ray_tri(
    orig: Vec3,
    dir: Vec3,
    p0: Vec3,
    p1: Vec3,
    p2: Vec3,
    t_max: f32,
) -> Option<(f32, f32, f32)> {
    let e1 = p1 - p0;
    let e2 = p2 - p0;
    let h = dir.cross(e2);
    let det = e1.dot(h);
    if det.abs() < 1e-7 {
        return None;
    }
    let inv_det = 1.0 / det;
    let s = orig - p0;
    let u = s.dot(h) * inv_det;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = dir.dot(q) * inv_det;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv_det;
    if t >= 0.0 && t <= t_max {
        Some((t, u, v))
    } else {
        None
    }
}

/// Exact 13-axis Akenine-Möller Triangle–AABB SAT intersection (UE `VoxelizeTri26`, `Cluster.cpp:1714`).
/// Eliminates the bloated empty-air AABB halo stamped around diagonal pine needles and twigs!
#[inline]
pub(super) fn tri_intersects_box(
    p0: Vec3,
    p1: Vec3,
    p2: Vec3,
    box_center: Vec3,
    half: f32,
) -> bool {
    let v0 = p0 - box_center;
    let v1 = p1 - box_center;
    let v2 = p2 - box_center;

    // 1. 3 Box face axes (AABB overlap)
    if v0.x.min(v1.x).min(v2.x) > half || v0.x.max(v1.x).max(v2.x) < -half {
        return false;
    }
    if v0.y.min(v1.y).min(v2.y) > half || v0.y.max(v1.y).max(v2.y) < -half {
        return false;
    }
    if v0.z.min(v1.z).min(v2.z) > half || v0.z.max(v1.z).max(v2.z) < -half {
        return false;
    }

    let e0 = v1 - v0;
    let e1 = v2 - v1;
    let e2 = v0 - v2;

    // 2. Triangle plane normal axis
    let n = e0.cross(e1);
    let r_n = half * (n.x.abs() + n.y.abs() + n.z.abs());
    let d_n = n.dot(v0);
    if d_n > r_n || d_n < -r_n {
        return false;
    }

    // 3. 9 edge × coordinate-axis separating tests
    for e in [e0, e1, e2] {
        let ex = e.x.abs();
        let ey = e.y.abs();
        let ez = e.z.abs();

        // e × X = (0, -e.z, e.y)
        let a0 = -e.z * v0.y + e.y * v0.z;
        let a1 = -e.z * v1.y + e.y * v1.z;
        let a2 = -e.z * v2.y + e.y * v2.z;
        let rx = half * (ez + ey);
        if a0.min(a1).min(a2) > rx || a0.max(a1).max(a2) < -rx {
            return false;
        }

        // e × Y = (e.z, 0, -e.x)
        let b0 = e.z * v0.x - e.x * v0.z;
        let b1 = e.z * v1.x - e.x * v1.z;
        let b2 = e.z * v2.x - e.x * v2.z;
        let ry = half * (ez + ex);
        if b0.min(b1).min(b2) > ry || b0.max(b1).max(b2) < -ry {
            return false;
        }

        // e × Z = (-e.y, e.x, 0)
        let c0 = -e.y * v0.x + e.x * v0.y;
        let c1 = -e.y * v1.x + e.x * v1.y;
        let c2 = -e.y * v2.x + e.x * v2.y;
        let rz = half * (ey + ex);
        if c0.min(c1).min(c2) > rz || c0.max(c1).max(c2) < -rz {
            return false;
        }
    }

    true
}

#[inline]
pub(super) fn inverse_direction(dir: Vec3) -> Vec3 {
    dir.map(|d| {
        if d.abs() > 1e-7 {
            d.recip()
        } else {
            1e7_f32.copysign(d)
        }
    })
}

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
        for i in 0..n {
            if self.entries[i].0 == bone {
                self.entries[i].1 += weight;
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
        for i in 1..MAX_CLUSTER_BONE_INFLUENCES {
            if self.entries[i].1 < min_w {
                min_w = self.entries[i].1;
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

impl MeshRayGrid {
    pub(super) fn build(mesh: &MeshAsset, lod0_tris: &[[u32; 3]]) -> Self {
        let has_skin = mesh.has_skin_stream();
        let is_uv_encoded_ao = mesh
            .flags
            .contains(crate::types::MeshFlags::UV_BAKED_VERTEX_ATTRS);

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
                    let v2 = Vec2::from_array(uv);
                    tri_uvs[k] = v2;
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
            let g0 = [
                (((tmin.x - origin.x) * inv_cell_size).floor() as isize)
                    .clamp(0, dims[0] as isize - 1) as usize,
                (((tmin.y - origin.y) * inv_cell_size).floor() as isize)
                    .clamp(0, dims[1] as isize - 1) as usize,
                (((tmin.z - origin.z) * inv_cell_size).floor() as isize)
                    .clamp(0, dims[2] as isize - 1) as usize,
            ];
            let g1 = [
                (((tmax.x - origin.x) * inv_cell_size).floor() as isize)
                    .clamp(0, dims[0] as isize - 1) as usize,
                (((tmax.y - origin.y) * inv_cell_size).floor() as isize)
                    .clamp(0, dims[1] as isize - 1) as usize,
                (((tmax.z - origin.z) * inv_cell_size).floor() as isize)
                    .clamp(0, dims[2] as isize - 1) as usize,
            ];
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
        let mut gx = (((start_p.x - self.origin.x) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[0] as isize - 1);
        let mut gy = (((start_p.y - self.origin.y) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[1] as isize - 1);
        let mut gz = (((start_p.z - self.origin.z) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[2] as isize - 1);

        let step_x: isize = if dir.x >= 0.0 { 1 } else { -1 };
        let step_y: isize = if dir.y >= 0.0 { 1 } else { -1 };
        let step_z: isize = if dir.z >= 0.0 { 1 } else { -1 };

        let next_bx = self.origin.x + (gx + if step_x > 0 { 1 } else { 0 }) as f32 * self.cell_size;
        let next_by = self.origin.y + (gy + if step_y > 0 { 1 } else { 0 }) as f32 * self.cell_size;
        let next_bz = self.origin.z + (gz + if step_z > 0 { 1 } else { 0 }) as f32 * self.cell_size;

        let mut tmax_x = if dir.x.abs() > 1e-7 {
            (next_bx - orig.x) * inv_d.x
        } else {
            f32::INFINITY
        };
        let mut tmax_y = if dir.y.abs() > 1e-7 {
            (next_by - orig.y) * inv_d.y
        } else {
            f32::INFINITY
        };
        let mut tmax_z = if dir.z.abs() > 1e-7 {
            (next_bz - orig.z) * inv_d.z
        } else {
            f32::INFINITY
        };
        let tdelta_x = if dir.x.abs() > 1e-7 {
            self.cell_size * inv_d.x.abs()
        } else {
            f32::INFINITY
        };
        let tdelta_y = if dir.y.abs() > 1e-7 {
            self.cell_size * inv_d.y.abs()
        } else {
            f32::INFINITY
        };
        let tdelta_z = if dir.z.abs() > 1e-7 {
            self.cell_size * inv_d.z.abs()
        } else {
            f32::INFINITY
        };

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
        let gx = (((pt.x - self.origin.x) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[0] as isize - 1) as usize;
        let gy = (((pt.y - self.origin.y) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[1] as isize - 1) as usize;
        let gz = (((pt.z - self.origin.z) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[2] as isize - 1) as usize;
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
