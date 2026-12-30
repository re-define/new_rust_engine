//! SGGX multi-ray box-clipped voxelization, CoverageHeap reduction, and 4×4×4 brick packing.

mod bricks;
mod reduce;

pub(super) use bricks::{PackedVoxelCluster, pack_voxels_into_clusters};

use super::rank_influences;
use super::ray_grid::{BoneVotes, MeshRayGrid, inverse_direction, tri_intersects_box};
use crate::sggx::{Sggx, quantize_weights_u8};
use crate::types::MeshAsset;
use glam::{Vec2, Vec3};
use reduce::run_coverage_heap_reduction;
use std::collections::{BTreeMap, HashMap, HashSet};

/// 4D R-sequence irrational constants ($\phi_4^{-k}$) for low-discrepancy ray sampling.
const R4_ALPHA: [f32; 4] = [0.856_674_9, 0.733_891_84, 0.628_706_7, 0.538_597_2];
const VOXEL_NUM_RAYS: u32 = 16;

/// Rich intermediate voxel record preserved across DAG levels (including `extra_voxels`).
#[derive(Clone)]
pub(super) struct DagVoxel {
    /// Center position in local mesh meters (enables seamless multi-level re-voxelization).
    pub(super) pos: Vec3,
    /// Voxel cell side length (m).
    pub(super) size: f32,
    /// Full symmetric 3×3 SGGX microflake normal distribution tensor.
    pub(super) ndf: Sggx,
    /// Hemisphere-consistent average normal direction (disambiguates `±Center` eigenvector sign).
    pub(super) avg_nrm_dir: Vec3,
    /// Ray-traced / `CoverageHeap`-preserved opacity coverage `[0..1]`.
    pub(super) coverage: f32,
    pub(super) uv: Vec2,
    pub(super) ao: f32,
    pub(super) cls: f32,
    pub(super) sample: crate::appearance::Sample,
    /// Dominant skeletal bone votes preserving true skeleton joint IDs.
    pub(super) bone_votes: BoneVotes,
}

impl DagVoxel {
    fn empty(pos: Vec3, size: f32) -> Self {
        Self {
            pos,
            size,
            ndf: Sggx::ZERO,
            avg_nrm_dir: Vec3::Y,
            coverage: 0.0,
            sample: Default::default(),
            uv: Vec2::ZERO,
            ao: 0.8,
            cls: 0.5,
            bone_votes: BoneVotes::default(),
        }
    }
}

/// Aggregates bone votes across all voxels in a cluster and quantizes the top 4 weights strictly to 255.
pub(super) fn compute_voxel_cluster_bone_influences(voxels: &[DagVoxel]) -> (Vec<u32>, u32) {
    let mut sums: BTreeMap<u16, f32> = BTreeMap::new();
    for v in voxels {
        for &(bone, vote) in v.bone_votes.as_slice() {
            if vote > 0.0 {
                *sums.entry(bone).or_default() += vote;
            }
        }
    }
    let mut pairs: Vec<(u32, f32)> = sums
        .into_iter()
        .filter(|&(_, w)| w > 1e-6)
        .map(|(b, w)| (u32::from(b), w))
        .collect();
    if pairs.is_empty() {
        return (Vec::new(), 0);
    }
    rank_influences(&mut pairs);
    let mut mask = 0u32;
    for &(b, _) in &pairs {
        if b < 32 {
            mask |= 1u32 << b;
        }
    }
    let mut top4_w = [0.0f32; 4];
    let mut top4_b = [0u32; 4];
    let cnt = pairs.len().min(4);
    for i in 0..cnt {
        top4_b[i] = pairs[i].0;
        top4_w[i] = pairs[i].1;
    }
    let q = quantize_weights_u8(&top4_w);
    let mut out = Vec::with_capacity(cnt);
    for i in 0..cnt {
        if q[i] > 0 {
            out.push((top4_b[i] << 8) | (q[i] as u32));
        }
    }
    (out, mask)
}

#[inline]
fn hash_voxel_u32(g: [i32; 3], salt: u32) -> u32 {
    let mut h = (g[0] as u32).wrapping_mul(0x9E37_79B1)
        ^ (g[1] as u32).wrapping_mul(0x85EB_CA77)
        ^ (g[2] as u32).wrapping_mul(0xC2B2_AE3D)
        ^ salt.wrapping_mul(0x27D4_EB2F);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^ (h >> 15)
}

#[inline]
fn hash_to_unit_f32(h: u32) -> f32 {
    (h >> 8) as f32 * (1.0 / 16_777_216.0)
}

#[inline]
fn grid_coord(p: Vec3, inv_vs: f32) -> [i32; 3] {
    [
        (p.x * inv_vs).floor() as i32,
        (p.y * inv_vs).floor() as i32,
        (p.z * inv_vs).floor() as i32,
    ]
}

#[inline]
fn cell_center(g: [i32; 3], vs: f32) -> Vec3 {
    Vec3::new(
        (g[0] as f32 + 0.5) * vs,
        (g[1] as f32 + 0.5) * vs,
        (g[2] as f32 + 0.5) * vs,
    )
}

/// Generate the `attempt`-th 4D R-sequence ray and clip it strictly to `[-half_vs, +half_vs]^3`.
fn sample_box_ray(
    seed_f: [f32; 4],
    attempt: u32,
    center: Vec3,
    half_vs: f32,
) -> Option<(Vec3, Vec3, f32)> {
    let kf = attempt as f32;
    let u1 = (seed_f[0] + kf * R4_ALPHA[0]).fract();
    let u2 = (seed_f[1] + kf * R4_ALPHA[1]).fract();
    let u3 = (seed_f[2] + kf * R4_ALPHA[2]).fract();
    let u4 = (seed_f[3] + kf * R4_ALPHA[3]).fract();

    let z = 1.0 - 2.0 * u1;
    let sin_t = (1.0 - z * z).max(0.0).sqrt();
    let phi = std::f32::consts::TAU * u2;
    let dir = Vec3::new(sin_t * phi.cos(), sin_t * phi.sin(), z);

    // Duff et al. 2017 orthonormal basis
    let sign = if dir.z >= 0.0 { 1.0f32 } else { -1.0f32 };
    let a = -1.0 / (sign + dir.z);
    let b = dir.x * dir.y * a;
    let tan_x = Vec3::new(1.0 + sign * a * dir.x * dir.x, sign * b, -sign * dir.x);
    let tan_y = Vec3::new(b, sign + a * dir.y * dir.y, -dir.y);

    let disk_radius = half_vs * 1.732_050_8;
    let r_disk = u3.sqrt() * disk_radius;
    let theta = std::f32::consts::TAU * u4;
    let offset = tan_x * (r_disk * theta.cos()) + tan_y * (r_disk * theta.sin());

    let inv_dir = inverse_direction(dir);
    let center_t = -offset * inv_dir;
    let ext_t = inv_dir.abs() * half_vs;
    let t_enter = (center_t - ext_t).max_element();
    let t_exit = (center_t + ext_t).min_element();
    if t_enter >= t_exit {
        return None;
    }

    Some((center + offset + dir * t_enter, dir, t_exit - t_enter))
}

/// Trace up to `VOXEL_NUM_RAYS` (16) isotropic 4D R-sequence rays strictly clipped to
/// `[-0.5*vs, +0.5*vs]^3` against the LOD-0 `MeshRayGrid`. Returns `None` on zero hits.
fn trace_voxel_cell(ray_grid: &MeshRayGrid, g: [i32; 3], vs: f32) -> Option<DagVoxel> {
    let half_vs = vs * 0.5;
    let center = cell_center(g, vs);
    let seed_f = [
        hash_to_unit_f32(hash_voxel_u32(g, 0x11)),
        hash_to_unit_f32(hash_voxel_u32(g, 0x22)),
        hash_to_unit_f32(hash_voxel_u32(g, 0x33)),
        hash_to_unit_f32(hash_voxel_u32(g, 0x44)),
    ];

    let mut ndf = Sggx::ZERO;
    let mut avg_nrm = Vec3::ZERO;
    // Keep a real hit for material changes. Choose the sample nearest
    // to the optical mean, never a point between unrelated UV islands.
    let mut samples = [(Vec2::ZERO, crate::appearance::Sample::default()); VOXEL_NUM_RAYS as usize];
    let mut moments = crate::appearance::Sample::default();
    let mut ao_sum = 0.0f32;
    let mut cls_sum = 0.0f32;
    let mut bone_votes = BoneVotes::default();
    let mut hit_count = 0u32;
    let mut ray_count = 0u32;

    let mut attempt = 0u32;
    while ray_count < VOXEL_NUM_RAYS && attempt < 96 {
        let Some((ray_orig, dir, ray_len)) = sample_box_ray(seed_f, attempt, center, half_vs)
        else {
            attempt += 1;
            continue;
        };
        attempt += 1;
        ray_count += 1;

        if let Some((ti, bu, bv)) = ray_grid.trace_ray(ray_orig, dir, ray_len) {
            let tri = &ray_grid.tris[ti];
            hit_count += 1;
            let (normal, uv) = tri.sample(bu, bv);
            ndf.add_normal(normal, 1.0);
            avg_nrm += normal;
            let value = ray_grid
                .surface
                .as_ref()
                .map_or_else(Default::default, |s| s.sample(uv));
            samples[hit_count as usize - 1] = (uv, value);
            moments.add(value, 1.);
            if ray_grid.vertex_palette {
                ao_sum += uv.x.clamp(0.22, 1.);
                cls_sum += uv.y.clamp(0., 1.);
            }
            for &(bone, vote) in tri.bones.as_slice() {
                bone_votes.add(bone, vote);
            }
        }
    }

    if hit_count == 0 || ray_count == 0 {
        return None;
    }

    let inv_rays = 1.0 / ray_count as f32;
    let inv_hits = 1.0 / hit_count as f32;
    let mean = moments.scaled(inv_hits);
    let rep_uv = samples[..hit_count as usize]
        .iter()
        .min_by(|a, b| a.1.difference(&mean).total_cmp(&b.1.difference(&mean)))
        .unwrap()
        .0;
    ndf.scale(inv_rays);
    let coverage = (hit_count as f32 * inv_rays).clamp(0.0, 1.0);
    bone_votes.scale(inv_hits);

    Some(DagVoxel {
        pos: center,
        size: vs,
        ndf,
        avg_nrm_dir: if avg_nrm.length_squared() > 1e-6 {
            avg_nrm.normalize()
        } else {
            Vec3::Y
        },
        coverage,
        uv: rep_uv,
        sample: mean,
        ao: if ray_grid.vertex_palette {
            ao_sum * inv_hits
        } else {
            1.
        },
        cls: if ray_grid.vertex_palette {
            cls_sum * inv_hits
        } else {
            0.5
        },
        bone_votes,
    })
}

/// Safety fallback if every candidate voxel in a sparse group missed all rays.
fn fallback_voxel_cell(
    ray_grid: &MeshRayGrid,
    fallback_pt: Vec3,
    vs: f32,
) -> Option<([i32; 3], DagVoxel)> {
    if ray_grid.tris.is_empty() {
        return None;
    }
    let fg = grid_coord(fallback_pt, 1.0 / vs);
    let ti = ray_grid.nearest_tri_in_cell(fallback_pt);
    let tri = &ray_grid.tris[ti];
    let (normal, uv) = tri.sample(1. / 3., 1. / 3.);
    if ray_grid.surface.as_ref().is_some_and(|s| !s.accepts(uv)) {
        return None;
    }
    let mut ndf = Sggx::ZERO;
    ndf.add_normal(normal, 0.25);
    Some((
        fg,
        DagVoxel {
            pos: cell_center(fg, vs),
            size: vs,
            ndf,
            avg_nrm_dir: normal,
            coverage: 0.25,
            sample: ray_grid
                .surface
                .as_ref()
                .map_or_else(Default::default, |s| s.sample(uv)),
            uv,
            ao: if ray_grid.vertex_palette {
                uv.x.clamp(0.22, 1.)
            } else {
                1.
            },
            cls: if ray_grid.vertex_palette {
                uv.y.clamp(0., 1.)
            } else {
                0.5
            },
            bone_votes: tri.bones,
        },
    ))
}

/// Trace box-clipped 16-ray SGGX samples against the LOD-0 `MeshRayGrid`, discard zero-hit empty
/// cells into `extra_voxels`, and run `CoverageHeap` reduction down to `floor(coverage_sum)`.
fn voxelize_cells_sggx_ue57(
    ray_grid: &MeshRayGrid,
    candidate_cells: &HashSet<[i32; 3]>,
    voxel_size: f32,
    target_voxels: usize,
    fallback_pt: Vec3,
) -> (HashMap<[i32; 3], DagVoxel>, Vec<DagVoxel>) {
    let vs = voxel_size.max(0.004);
    let mut grid: HashMap<[i32; 3], DagVoxel> = HashMap::with_capacity(candidate_cells.len());
    let mut zero_hit_extras: Vec<DagVoxel> = Vec::new();
    let mut coverage_sum = 0.0f64;

    let mut candidates = candidate_cells.iter().copied().collect::<Vec<_>>();
    candidates.sort_unstable();
    for g in candidates {
        if let Some(voxel) = trace_voxel_cell(ray_grid, g, vs) {
            coverage_sum += f64::from(voxel.coverage);
            grid.insert(g, voxel);
        } else {
            // Preserve zero-hit spatial location in `extra_voxels` for coarser parent DAG levels.
            zero_hit_extras.push(DagVoxel::empty(cell_center(g, vs), vs));
        }
    }

    if grid.is_empty() {
        if let Some((fg, voxel)) = fallback_voxel_cell(ray_grid, fallback_pt, vs) {
            grid.insert(fg, voxel);
        } else {
            return (grid, zero_hit_extras);
        }
    }

    // Accumulate in sorted cell order, independent of randomized map iteration.
    let effective_target = target_voxels.min((coverage_sum.floor() as usize).max(1));
    let mut extra_voxels = run_coverage_heap_reduction(&mut grid, effective_target);
    extra_voxels.extend(zero_hit_extras);
    (grid, extra_voxels)
}

/// Collect exact 26-connected candidate voxel cells via Akenine-Möller SAT, then trace
/// box-clipped rays against the original LOD-0 `MeshRayGrid`.
pub(super) fn voxelize_group_triangles_sggx(
    mesh: &MeshAsset,
    ray_grid: &MeshRayGrid,
    tris: &[[u32; 3]],
    voxel_size: f32,
    target_voxels: usize,
) -> (HashMap<[i32; 3], DagVoxel>, Vec<DagVoxel>) {
    let vs = voxel_size.max(0.004);
    let inv_vs = 1.0 / vs;
    let half = vs * 0.5005;
    let mut candidates: HashSet<[i32; 3]> = HashSet::with_capacity(tris.len() * 2);
    let mut fallback_pt = Vec3::ZERO;

    for (idx, &t) in tris.iter().enumerate() {
        let p0 = Vec3::from_array(mesh.positions[t[0] as usize]);
        let p1 = Vec3::from_array(mesh.positions[t[1] as usize]);
        let p2 = Vec3::from_array(mesh.positions[t[2] as usize]);
        if idx == 0 {
            fallback_pt = (p0 + p1 + p2) * (1.0 / 3.0);
        }
        let g0 = grid_coord(p0.min(p1).min(p2), inv_vs);
        let g1 = grid_coord(p0.max(p1).max(p2), inv_vs);
        let span =
            (g1[0] - g0[0] + 1) as i64 * (g1[1] - g0[1] + 1) as i64 * (g1[2] - g0[2] + 1) as i64;
        if span <= 125 {
            for gz in g0[2]..=g1[2] {
                let cz = (gz as f32 + 0.5) * vs;
                for gy in g0[1]..=g1[1] {
                    let cy = (gy as f32 + 0.5) * vs;
                    for gx in g0[0]..=g1[0] {
                        let cx = (gx as f32 + 0.5) * vs;
                        if tri_intersects_box(p0, p1, p2, Vec3::new(cx, cy, cz), half) {
                            candidates.insert([gx, gy, gz]);
                        }
                    }
                }
            }
        } else {
            // Very long branch/trunk triangle: dense barycentric sampling along edges & interior
            for u in 0..=6 {
                for v in 0..=(6 - u) {
                    let fu = u as f32 / 6.0;
                    let fv = v as f32 / 6.0;
                    let fw = 1.0 - fu - fv;
                    let sp = p0 * fw + p1 * fu + p2 * fv;
                    candidates.insert(grid_coord(sp, inv_vs));
                }
            }
        }
    }

    voxelize_cells_sggx_ue57(ray_grid, &candidates, vs, target_voxels, fallback_pt)
}

/// Map child voxels + `extra_voxels` into coarser parent candidate cells, then ray-trace directly
/// against the original LOD-0 mesh triangles (zero compounding bloat across coarser DAG levels).
pub(super) fn voxelize_group_child_voxels_sggx(
    ray_grid: &MeshRayGrid,
    child_voxels: &[DagVoxel],
    voxel_size: f32,
    target_voxels: usize,
) -> (HashMap<[i32; 3], DagVoxel>, Vec<DagVoxel>) {
    let vs = voxel_size.max(0.006);
    let inv_vs = 1.0 / vs;
    let mut candidates: HashSet<[i32; 3]> = HashSet::with_capacity(child_voxels.len());
    let mut fallback_pt = Vec3::ZERO;

    for (idx, cv) in child_voxels.iter().enumerate() {
        if idx == 0 {
            fallback_pt = cv.pos;
        }
        // Shrink child box slightly by 1e-4 to avoid grazing spillover across exact integer grid faces
        let half = (cv.size * 0.5 - 1e-4).max(0.0);
        let g0 = grid_coord(cv.pos - Vec3::splat(half), inv_vs);
        let g1 = grid_coord(cv.pos + Vec3::splat(half), inv_vs);
        for gz in g0[2]..=g1[2] {
            for gy in g0[1]..=g1[1] {
                for gx in g0[0]..=g1[0] {
                    candidates.insert([gx, gy, gz]);
                }
            }
        }
    }

    voxelize_cells_sggx_ue57(ray_grid, &candidates, vs, target_voxels, fallback_pt)
}
