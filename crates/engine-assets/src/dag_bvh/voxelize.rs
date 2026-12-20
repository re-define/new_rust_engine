//! SGGX multi-ray voxelization, CoverageHeap reduction, and 4×4×4 brick packing.

use super::ray_grid::{MeshRayGrid, inverse_direction, tri_intersects_box};
use super::{
    GpuVoxelBrick, GpuVoxelCell, MAX_BRICKS_PER_VOXEL_CLUSTER, MAX_CLUSTER_BONE_INFLUENCES,
    cluster_bounds, morton3d, rank_influences,
};
use crate::sggx::{Sggx, quantize_weights_u8};
use crate::types::MeshAsset;
use glam::{Vec2, Vec3};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};

/// 4D R-sequence irrational constants ($\phi_4^{-k}$) for low-discrepancy UE 5.7 `GenerateRay` sampling.
const R4_ALPHA: [f32; 4] = [0.856_674_9, 0.733_891_84, 0.628_706_7, 0.538_597_2];
const VOXEL_NUM_RAYS: u32 = 16;

/// Pack fitted SGGX symmetry axis `n` (snorm8x3) + UE `ndf_alpha` (`Color.A` in `[0,1]` as unorm8).
#[inline]
fn pack_normal_and_sggx(n: Vec3, ndf_alpha: f32) -> u32 {
    let nn = if n.length_squared() > 1e-6 {
        n.normalize()
    } else {
        Vec3::Y
    };
    let enc = |v: f32| -> u32 { ((v.clamp(-1.0, 1.0) * 127.0).round() as i8) as u8 as u32 };
    let alpha_u8 = (ndf_alpha.clamp(0.0, 1.0) * 255.0).round() as u32 & 0xFF;
    enc(nn.x) | (enc(nn.y) << 8) | (enc(nn.z) << 16) | (alpha_u8 << 24)
}

/// Rich intermediate voxel record preserved across DAG levels (including `extra_voxels`!),
/// mirroring UE `FCluster::FVoxelData` (`Cluster.cpp:1730-1980`)!
#[derive(Clone)]
pub(super) struct DagVoxel {
    /// Center position in local mesh meters (enables seamless multi-level re-voxelization!).
    pub(super) pos: Vec3,
    /// Voxel cell side length (m).
    pub(super) size: f32,
    /// Full symmetric 3×3 SGGX microflake normal distribution tensor!
    pub(super) ndf: Sggx,
    /// Hemisphere-consistent average normal direction (disambiguates `±Center` eigenvector sign!).
    pub(super) avg_nrm_dir: Vec3,
    /// Ray-traced / `CoverageHeap`-preserved opacity coverage `[0..1]`.
    pub(super) coverage: f32,
    pub(super) uv: Vec2,
    pub(super) ao: f32,
    pub(super) cls: f32,
    pub(super) sample: crate::appearance::Sample,
    /// Dominant skeletal bone votes (top 12 bones for botanical foliage!).
    pub(super) bone_votes: [f32; MAX_CLUSTER_BONE_INFLUENCES],
}

impl DagVoxel {
    /// Exact UE 5.7 `Cluster.cpp:2058-2079` `CoverageHeap` transfer:
    /// - Probabilistic discrete UV selection (NEVER averages across disconnected UV islands!).
    /// - Exact over/under average `SrcBlend / DstBlend` for `TSGGX` NDF & coverage union!
    fn transfer_from_ue57(&mut self, src: &DagVoxel, weight_frac: f32, rand01: f32) {
        let src_cov = src.coverage * weight_frac;
        if src_cov <= 0.0 {
            return;
        }
        let dst_cov = self.coverage;
        let src_blend = 1.0 - 0.5 * dst_cov;
        let dst_blend = 1.0 - 0.5 * src_cov;

        let s_num = src_cov * src_blend;
        let denom = s_num + dst_cov * dst_blend;
        if denom > 1e-7 && s_num > denom * rand01 {
            self.uv = src.uv;
        }

        let ndf_src_w = src_blend * weight_frac;
        self.ndf.scale(dst_blend);
        self.ndf.add_weighted(src.ndf, ndf_src_w);
        self.avg_nrm_dir = self.avg_nrm_dir * dst_blend + src.avg_nrm_dir * ndf_src_w;

        // Blend conditional moments with the same projected weights as
        // coverage union. Apply the surviving coverage only to the mask.
        let w = s_num / denom.max(1e-8);
        self.sample = self.sample.scaled(1. - w);
        self.sample.add(src.sample, w);
        self.ao += (src.ao - self.ao) * w;
        self.cls += (src.cls - self.cls) * w;
        for b in 0..MAX_CLUSTER_BONE_INFLUENCES {
            self.bone_votes[b] = self.bone_votes[b] * dst_blend + src.bone_votes[b] * ndf_src_w;
        }
        self.coverage = (src_cov + dst_cov - src_cov * dst_cov).clamp(0.0, 1.0);
    }
}

/// Exact UE `NaniteEncodeSkinning.cpp::CalculateInfluences` for a voxel cluster (`VoxelBoneInfluences`):
/// aggregates bone votes across all voxels in the cluster and quantizes the top 4 weights strictly to 255!
pub(super) fn compute_voxel_cluster_bone_influences(voxels: &[DagVoxel]) -> (Vec<u32>, u32) {
    let mut sums = [0.0f32; MAX_CLUSTER_BONE_INFLUENCES];
    for v in voxels {
        for (sum, &vote) in sums.iter_mut().zip(&v.bone_votes) {
            *sum += vote;
        }
    }
    let mut pairs: Vec<(u32, f32)> = sums
        .iter()
        .enumerate()
        .filter(|&(_, &w)| w > 1e-6)
        .map(|(b, &w)| (b as u32, w))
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
    // Quantize top 4 influences strictly summing to 255 for `SampleVoxelPerClusterSkinningTransform`!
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

#[derive(Clone, Copy)]
struct CoverageHeapItem {
    coverage: f32,
    key: [i32; 3],
    stamp: u32,
}
impl PartialEq for CoverageHeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.coverage == other.coverage && self.key == other.key && self.stamp == other.stamp
    }
}
impl Eq for CoverageHeapItem {}
impl PartialOrd for CoverageHeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for CoverageHeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap: pop lowest-coverage voxel first (exact UE `CoverageHeap`!)
        other
            .coverage
            .total_cmp(&self.coverage)
            .then_with(|| self.key.cmp(&other.key))
    }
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

/// Official UE 5.7 `Cluster.cpp:1974-2084` `CoverageHeap` reduction:
/// pops lowest-coverage voxels while `grid.len() > effective_target`, saving popped voxels in
/// `extra_voxels` (for coarser parent DAG levels!) and transferring coverage, `TSGGX` NDF, and
/// discrete UV to existing 26-neighbors weighted purely by `voxel.ndf.projected_area(direction)`!
fn run_coverage_heap_reduction(
    grid: &mut HashMap<[i32; 3], DagVoxel>,
    target_voxels: usize,
) -> Vec<DagVoxel> {
    let mut extra_voxels = Vec::new();
    if grid.len() <= target_voxels.max(1) {
        return extra_voxels;
    }

    let mut gens: HashMap<[i32; 3], u32> = HashMap::with_capacity(grid.len());
    let mut heap: BinaryHeap<CoverageHeapItem> = BinaryHeap::with_capacity(grid.len());
    for (&k, v) in grid.iter() {
        gens.insert(k, 0);
        heap.push(CoverageHeapItem {
            coverage: v.coverage,
            key: k,
            stamp: 0,
        });
    }

    let mut step_salt: u32 = 1;
    while grid.len() > target_voxels.max(1) {
        let Some(top) = heap.pop() else {
            break;
        };
        if gens.get(&top.key).copied() != Some(top.stamp) {
            continue; // stale heap entry
        }
        let Some(removed) = grid.remove(&top.key) else {
            continue;
        };

        // Exact UE 5.7 `Cluster.cpp:2023-2047`: transfer weight = `SelfData.NDF.ProjectedArea(Direction)`!
        let mut neighbors: Vec<([i32; 3], f32)> = Vec::with_capacity(26);
        let mut weight_sum = 0.0f32;
        for dz in -1..=1 {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if dx == 0 && dy == 0 && dz == 0 {
                        continue;
                    }
                    let nb_key = [top.key[0] + dx, top.key[1] + dy, top.key[2] + dz];
                    if grid.contains_key(&nb_key) {
                        let dir = Vec3::new(dx as f32, dy as f32, dz as f32).normalize();
                        let w = removed.ndf.projected_area(dir);
                        if w > 1e-6 {
                            weight_sum += w;
                            neighbors.push((nb_key, w));
                        }
                    }
                }
            }
        }

        if weight_sum > 1e-6 {
            let inv_sum = 1.0 / weight_sum;
            for (nb_key, w) in neighbors {
                let frac = w * inv_sum;
                let rand01 = hash_to_unit_f32(hash_voxel_u32(nb_key, step_salt));
                step_salt = step_salt.wrapping_add(1);
                if let Some(nb) = grid.get_mut(&nb_key) {
                    nb.transfer_from_ue57(&removed, frac, rand01);
                    let g = gens.entry(nb_key).or_default();
                    *g += 1;
                    heap.push(CoverageHeapItem {
                        coverage: nb.coverage,
                        key: nb_key,
                        stamp: *g,
                    });
                }
            }
        }

        // Preserve removed voxel in `ExtraVoxels` so coarser parent DAG levels retain full density!
        extra_voxels.push(removed);
    }

    extra_voxels
}

/// Official UE 5.7 `Cluster.cpp::Voxelize` (`GenerateRay` + `RayTracingScene` + `CoverageHeap`):
/// 1. Traces `VOXEL_NUM_RAYS` (16) isotropic uniform-disk rays **strictly clipped to `[-0.5*vs, +0.5*vs]^3`**
///    (`RayBackUp = 0.0`, exact `Cluster.cpp:1533-1570`!) against the original LOD-0 `MeshRayGrid`.
/// 2. Immediately removes zero-hit empty-air cells (recording them in `extra_voxels`), computing exact
///    Crofton projected coverage `HitCount / RayCount` with ZERO `area_cov` inflation!
/// 3. Runs `CoverageHeap` down to `floor(CoverageSum)` so solid voxel silhouette area matches thin leaves!
fn voxelize_cells_sggx_ue57(
    ray_grid: &MeshRayGrid,
    candidate_cells: &HashSet<[i32; 3]>,
    voxel_size: f32,
    target_voxels: usize,
    fallback_pt: Vec3,
) -> (HashMap<[i32; 3], DagVoxel>, Vec<DagVoxel>) {
    let vs = voxel_size.max(0.004);
    let inv_vs = 1.0 / vs;
    let half_vs = vs * 0.5;
    let disk_radius = half_vs * 1.732_050_8; // exact UE `VoxelSize * 0.5f * UE_SQRT_3`!

    let mut grid: HashMap<[i32; 3], DagVoxel> = HashMap::with_capacity(candidate_cells.len());
    let mut zero_hit_extras: Vec<DagVoxel> = Vec::new();
    let mut coverage_sum = 0.0f64;

    let mut candidates = candidate_cells.iter().copied().collect::<Vec<_>>();
    candidates.sort_unstable();
    for g in candidates {
        let cell_center = Vec3::new(
            (g[0] as f32 + 0.5) * vs,
            (g[1] as f32 + 0.5) * vs,
            (g[2] as f32 + 0.5) * vs,
        );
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
        let mut samples =
            [(Vec2::ZERO, crate::appearance::Sample::default()); VOXEL_NUM_RAYS as usize];
        let mut moments = crate::appearance::Sample::default();
        let mut ao_sum = 0.0f32;
        let mut cls_sum = 0.0f32;
        let mut bone_votes = [0.0f32; MAX_CLUSTER_BONE_INFLUENCES];
        let mut hit_count = 0u32;
        let mut ray_count = 0u32;

        // Exact UE `Cluster.cpp:1533-1570` `GenerateRay` loop (`RayBackUp = 0.0`, strict box clipping!)
        let mut attempt = 0u32;
        while ray_count < VOXEL_NUM_RAYS && attempt < 96 {
            let kf = attempt as f32;
            attempt += 1;

            let u1 = (seed_f[0] + kf * R4_ALPHA[0]).fract();
            let u2 = (seed_f[1] + kf * R4_ALPHA[1]).fract();
            let u3 = (seed_f[2] + kf * R4_ALPHA[2]).fract();
            let u4 = (seed_f[3] + kf * R4_ALPHA[3]).fract();

            let z = 1.0 - 2.0 * u1;
            let sin_t = (1.0 - z * z).max(0.0).sqrt();
            let phi = std::f32::consts::TAU * u2;
            let dir = Vec3::new(sin_t * phi.cos(), sin_t * phi.sin(), z);

            // Duff et al. 2017 orthonormal basis (`Cluster.cpp:1540-1545`)
            let sign = if dir.z >= 0.0 { 1.0f32 } else { -1.0f32 };
            let a = -1.0 / (sign + dir.z);
            let b = dir.x * dir.y * a;
            let tan_x = Vec3::new(1.0 + sign * a * dir.x * dir.x, sign * b, -sign * dir.x);
            let tan_y = Vec3::new(b, sign + a * dir.y * dir.y, -dir.y);

            let r_disk = u3.sqrt() * disk_radius;
            let theta = std::f32::consts::TAU * u4;
            let offset = tan_x * (r_disk * theta.cos()) + tan_y * (r_disk * theta.sin());

            let inv_dir = inverse_direction(dir);
            let center_t = -offset * inv_dir;
            let ext_t = inv_dir.abs() * half_vs;
            let t_enter = (center_t - ext_t).max_element();
            let t_exit = (center_t + ext_t).min_element();
            if t_enter >= t_exit {
                continue;
            }

            ray_count += 1;
            let ray_orig = cell_center + offset + dir * t_enter;
            let ray_len = t_exit - t_enter;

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
                for (sum, &vote) in bone_votes.iter_mut().zip(&tri.bones) {
                    *sum += vote;
                }
            }
        }

        if hit_count == 0 || ray_count == 0 {
            // Exact UE `Cluster.cpp:1988-1995`: immediately discard zero-hit empty air voxels,
            // preserving their spatial location in `ExtraVoxels` for coarser parent DAG levels!
            zero_hit_extras.push(DagVoxel {
                pos: cell_center,
                size: vs,
                ndf: Sggx::ZERO,
                avg_nrm_dir: Vec3::Y,
                coverage: 0.0,
                sample: Default::default(),
                uv: Vec2::ZERO,
                ao: 0.8,
                cls: 0.5,
                bone_votes: [0.0; MAX_CLUSTER_BONE_INFLUENCES],
            });
            continue;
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
        coverage_sum += f64::from(coverage);
        for vote in &mut bone_votes {
            *vote *= inv_hits;
        }

        grid.insert(
            g,
            DagVoxel {
                pos: cell_center,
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
            },
        );
    }

    // Exact UE `Cluster.cpp:2176-2194` safety fallback if EVERY voxel in a tiny sparse group missed all rays
    if grid.is_empty() && !ray_grid.tris.is_empty() {
        let fg = [
            (fallback_pt.x * inv_vs).floor() as i32,
            (fallback_pt.y * inv_vs).floor() as i32,
            (fallback_pt.z * inv_vs).floor() as i32,
        ];
        let ti = ray_grid.nearest_tri_in_cell(fallback_pt);
        let tri = &ray_grid.tris[ti];
        let mut ndf = Sggx::ZERO;
        let (normal, uv) = tri.sample(1. / 3., 1. / 3.);
        if ray_grid.surface.as_ref().is_some_and(|s| !s.accepts(uv)) {
            return (grid, zero_hit_extras);
        }
        ndf.add_normal(normal, 0.25);
        grid.insert(
            fg,
            DagVoxel {
                pos: Vec3::new(
                    (fg[0] as f32 + 0.5) * vs,
                    (fg[1] as f32 + 0.5) * vs,
                    (fg[2] as f32 + 0.5) * vs,
                ),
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
        );
    }

    // Accumulate in sorted cell order, independent of randomized map iteration.
    let effective_target = target_voxels.min((coverage_sum.floor() as usize).max(1));
    let mut extra_voxels = run_coverage_heap_reduction(&mut grid, effective_target);
    extra_voxels.extend(zero_hit_extras);
    (grid, extra_voxels)
}

/// Official UE 5.7 `Cluster.cpp:1701-1720`: collect exact 26-connected candidate voxel cells via
/// Akenine-Möller SAT (`VoxelizeTri26`), then trace box-clipped rays against original LOD-0 `MeshRayGrid`!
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
        let tmin = p0.min(p1).min(p2);
        let tmax = p0.max(p1).max(p2);
        let g0 = [
            (tmin.x * inv_vs).floor() as i32,
            (tmin.y * inv_vs).floor() as i32,
            (tmin.z * inv_vs).floor() as i32,
        ];
        let g1 = [
            (tmax.x * inv_vs).floor() as i32,
            (tmax.y * inv_vs).floor() as i32,
            (tmax.z * inv_vs).floor() as i32,
        ];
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
                    candidates.insert([
                        (sp.x * inv_vs).floor() as i32,
                        (sp.y * inv_vs).floor() as i32,
                        (sp.z * inv_vs).floor() as i32,
                    ]);
                }
            }
        }
    }

    voxelize_cells_sggx_ue57(ray_grid, &candidates, vs, target_voxels, fallback_pt)
}

/// Official UE 5.7 `Cluster.cpp:1722-1763` (`AddVoxels` + direct LOD-0 `RayTracingScene` trace!):
/// maps child voxels + `extra_voxels` into coarser parent candidate cells, then ray-traces directly
/// against the original LOD-0 mesh triangles (ZERO compounding bloat across coarser DAG levels!).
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
        let lo = cv.pos - Vec3::splat(half);
        let hi = cv.pos + Vec3::splat(half);
        let g0 = [
            (lo.x * inv_vs).floor() as i32,
            (lo.y * inv_vs).floor() as i32,
            (lo.z * inv_vs).floor() as i32,
        ];
        let g1 = [
            (hi.x * inv_vs).floor() as i32,
            (hi.y * inv_vs).floor() as i32,
            (hi.z * inv_vs).floor() as i32,
        ];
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

pub(super) type PackedVoxelCluster = (
    u32,
    u32,
    u32,
    u32,
    Vec<DagVoxel>,
    [f32; 4],
    [f32; 3],
    [f32; 3],
);

/// Official UE `Cluster.cpp::VoxelsToBricks` + spatial splitting into compact Voxel Clusters
/// (`<= MAX_BRICKS_PER_VOXEL_CLUSTER` bricks each) with `ReverseBrickBits` & fitted `TSGGX` NDF!
pub(super) fn pack_voxels_into_clusters(
    grid: &HashMap<[i32; 3], DagVoxel>,
    voxel_size: f32,
    material: u32,
    out_bricks: &mut Vec<GpuVoxelBrick>,
    out_cells: &mut Vec<GpuVoxelCell>,
) -> Vec<PackedVoxelCluster> {
    if grid.is_empty() {
        return Vec::new();
    }

    // Group voxels by spatial 4×4×4 brick coordinate `(bx, by, bz)` (exact UE `Cluster.cpp::VoxelsToBricks`!)
    // so co-located bricks are never duplicated per bone; each brick picks its coverage-weighted dominant `BoneIndex`.
    let mut brick_buckets: BTreeMap<(i32, i32, i32), Vec<[i32; 3]>> = BTreeMap::new();
    for &g in grid.keys() {
        let key = (g[0].div_euclid(4), g[1].div_euclid(4), g[2].div_euclid(4));
        brick_buckets.entry(key).or_default().push(g);
    }

    // Build individual bricks first, then Morton-sort & split into compact Voxel Clusters!
    struct BuiltBrick {
        brick: GpuVoxelBrick,
        cells: Vec<GpuVoxelCell>,
        voxels: Vec<DagVoxel>,
        center: Vec3,
        bmin: Vec3,
        bmax: Vec3,
    }
    let mut built: Vec<BuiltBrick> = Vec::with_capacity(brick_buckets.len());

    for ((bx, by, bz), coords) in brick_buckets {
        let base_g = [bx * 4, by * 4, bz * 4];
        let mut bit_to_grid: [Option<[i32; 3]>; 64] = [None; 64];
        let mut occ: u64 = 0;
        let mut lo = [3u32; 3];
        let mut hi = [0u32; 3];
        let mut brick_bone_votes = [0.0f32; MAX_CLUSTER_BONE_INFLUENCES];

        let mut coords = coords;
        coords.sort_unstable();
        for g in coords {
            let lx = (g[0] - base_g[0]) as u32;
            let ly = (g[1] - base_g[1]) as u32;
            let lz = (g[2] - base_g[2]) as u32;
            if lx < 4 && ly < 4 && lz < 4 {
                let bit = (lx + ly * 4 + lz * 16) as usize;
                occ |= 1u64 << bit;
                bit_to_grid[bit] = Some(g);
                lo[0] = lo[0].min(lx);
                lo[1] = lo[1].min(ly);
                lo[2] = lo[2].min(lz);
                hi[0] = hi[0].max(lx);
                hi[1] = hi[1].max(ly);
                hi[2] = hi[2].max(lz);
                if let Some(v) = grid.get(&g) {
                    let w = v.coverage.max(0.05);
                    for (sum, &vote) in brick_bone_votes.iter_mut().zip(&v.bone_votes) {
                        *sum += vote * w;
                    }
                }
            }
        }
        if occ == 0 {
            continue;
        }
        let mut bone_idx = 0u32;
        let mut best_vote = -1.0f32;
        for (b, &v) in brick_bone_votes.iter().enumerate() {
            if v > best_vote {
                best_vote = v;
                bone_idx = b as u32;
            }
        }

        let mut brick_cells = Vec::with_capacity(occ.count_ones() as usize);
        let mut brick_voxels = Vec::with_capacity(occ.count_ones() as usize);

        for g in bit_to_grid.into_iter().flatten() {
            let v = &grid[&g];
            let mut exposed = 0u32;
            const DIRS6: [[i32; 3]; 6] = [
                [-1, 0, 0],
                [1, 0, 0],
                [0, -1, 0],
                [0, 1, 0],
                [0, 0, -1],
                [0, 0, 1],
            ];
            for (f, d) in DIRS6.iter().enumerate() {
                if !grid.contains_key(&[g[0] + d[0], g[1] + d[1], g[2] + d[2]]) {
                    exposed |= 1u32 << f;
                }
            }
            // Preserve authored AO. Neighbour occupancy changes with LOD
            // and must not independently darken the voxel representation.

            // Fit official UE isotropic SGGX NDF (`Cluster.cpp:1998`)!
            let (mut sggx_axis, sggx_alpha) = v.ndf.fit_isotropic();
            if sggx_axis.dot(v.avg_nrm_dir) < 0.0 {
                sggx_axis = -sggx_axis;
            }
            let ndf_code = Sggx::encode_ndf_alpha(sggx_alpha);

            let exp6 = (if exposed == 0 { 63 } else { exposed }) & 63;
            let cov_u8 = (v.coverage.clamp(0., 1.) * 255.0).round() as u32 & 0xFF;
            let uv_u9 = (v.uv.x.rem_euclid(1.0) * 511.0).round() as u32 & 0x1FF;
            let uv_v9 = (v.uv.y.rem_euclid(1.0) * 511.0).round() as u32 & 0x1FF;
            let packed_meta = exp6 | (cov_u8 << 6) | (uv_u9 << 14) | (uv_v9 << 23);

            let [color_rough, emission] = v.sample.packed();
            let properties = u32::from_le_bytes(
                [v.ao, v.cls, v.sample.metal, v.sample.slope]
                    .map(|x| (x.clamp(0., 1.) * 255.).round() as u8),
            );
            brick_cells.push(GpuVoxelCell {
                material,
                color_rough,
                emission,
                properties,
                packed_normal: pack_normal_and_sggx(sggx_axis, ndf_code),
                exposed_mask: packed_meta,
            });
            brick_voxels.push(v.clone());
        }

        let origin = Vec3::new(
            base_g[0] as f32 * voxel_size,
            base_g[1] as f32 * voxel_size,
            base_g[2] as f32 * voxel_size,
        );
        let bmin = origin + Vec3::new(lo[0] as f32, lo[1] as f32, lo[2] as f32) * voxel_size;
        let bmax = origin
            + Vec3::new((hi[0] + 1) as f32, (hi[1] + 1) as f32, (hi[2] + 1) as f32) * voxel_size;
        let rev_occ = occ.reverse_bits();
        let bounds_packed =
            lo[0] | (lo[1] << 2) | (lo[2] << 4) | (hi[0] << 6) | (hi[1] << 8) | (hi[2] << 10);

        built.push(BuiltBrick {
            brick: GpuVoxelBrick {
                origin_size: [origin.x, origin.y, origin.z, voxel_size],
                rev_occ_lo: rev_occ as u32,
                rev_occ_hi: (rev_occ >> 32) as u32,
                bounds_packed,
                joint_idx: bone_idx,
                cell_offset: 0,
                cell_count: brick_cells.len() as u32,
                _pad0: 0,
                _pad1: 0,
            },
            cells: brick_cells,
            voxels: brick_voxels,
            center: (bmin + bmax) * 0.5,
            bmin,
            bmax,
        });
    }

    if built.is_empty() {
        return Vec::new();
    }

    // Spatial Morton sort by brick center so spatially split Voxel Clusters are tightly coherent
    // (exact UE `ClusterDAG.cpp:540`: split spatially by `Brick.Position`!)
    let mut all_min = Vec3::splat(f32::INFINITY);
    let mut all_max = Vec3::splat(f32::NEG_INFINITY);
    for b in &built {
        all_min = all_min.min(b.center);
        all_max = all_max.max(b.center);
    }
    let inv_ext = Vec3::ONE / (all_max - all_min).max(Vec3::splat(1e-4));
    built.sort_unstable_by_key(|b| morton3d(b.center, all_min, inv_ext));

    let mut clusters_out = Vec::new();
    for chunk in built.chunks(MAX_BRICKS_PER_VOXEL_CLUSTER) {
        let first_brick = out_bricks.len() as u32;
        let first_cell = out_cells.len() as u32;
        let mut cl_voxels = Vec::new();

        for bb in chunk {
            let mut br = bb.brick;
            br.cell_offset = out_cells.len() as u32;
            out_cells.extend_from_slice(&bb.cells);
            out_bricks.push(br);
            cl_voxels.extend_from_slice(&bb.voxels);
        }

        let brick_cnt = out_bricks.len() as u32 - first_brick;
        let cell_cnt = out_cells.len() as u32 - first_cell;
        let (sph, bc, be) = cluster_bounds(chunk.iter().map(|b| (b.bmin, b.bmax)));
        clusters_out.push((
            first_brick,
            brick_cnt,
            first_cell,
            cell_cnt,
            cl_voxels,
            sph,
            bc,
            be,
        ));
    }
    clusters_out
}
