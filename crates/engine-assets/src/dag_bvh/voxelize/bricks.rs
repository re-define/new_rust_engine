//! Sparse `4×4×4` SGGX voxel brick packing and Morton-ordered cluster splitting.

use super::super::{
    GpuVoxelBrick, GpuVoxelCell, MAX_BRICKS_PER_VOXEL_CLUSTER, cluster_bounds, morton3d,
};
use super::DagVoxel;
use crate::sggx::Sggx;
use glam::Vec3;
use std::collections::{BTreeMap, HashMap};

pub(in crate::dag_bvh) type PackedVoxelCluster = (
    u32,
    u32,
    u32,
    u32,
    Vec<DagVoxel>,
    [f32; 4],
    [f32; 3],
    [f32; 3],
);

/// Pack fitted SGGX symmetry axis `n` (snorm8x3) + `ndf_alpha` (`[0, 1]` as unorm8).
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

const DIRS6: [[i32; 3]; 6] = [
    [-1, 0, 0],
    [1, 0, 0],
    [0, -1, 0],
    [0, 1, 0],
    [0, 0, -1],
    [0, 0, 1],
];

fn encode_voxel_cell(
    grid: &HashMap<[i32; 3], DagVoxel>,
    g: [i32; 3],
    material: u32,
) -> (GpuVoxelCell, DagVoxel) {
    let v = &grid[&g];
    let mut exposed = 0u32;
    for (f, d) in DIRS6.iter().enumerate() {
        if !grid.contains_key(&[g[0] + d[0], g[1] + d[1], g[2] + d[2]]) {
            exposed |= 1u32 << f;
        }
    }
    // Preserve authored AO. Neighbour occupancy changes with LOD
    // and must not independently darken the voxel representation.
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
    let cell = GpuVoxelCell {
        material,
        color_rough,
        emission,
        properties,
        packed_normal: pack_normal_and_sggx(sggx_axis, ndf_code),
        exposed_mask: packed_meta,
    };
    (cell, v.clone())
}

struct BuiltBrick {
    brick: GpuVoxelBrick,
    cells: Vec<GpuVoxelCell>,
    voxels: Vec<DagVoxel>,
    center: Vec3,
    bmin: Vec3,
    bmax: Vec3,
}

fn build_brick(
    grid: &HashMap<[i32; 3], DagVoxel>,
    brick_coord: (i32, i32, i32),
    mut coords: Vec<[i32; 3]>,
    voxel_size: f32,
    material: u32,
) -> Option<BuiltBrick> {
    let (bx, by, bz) = brick_coord;
    let base_g = [bx * 4, by * 4, bz * 4];
    let mut bit_to_grid: [Option<[i32; 3]>; 64] = [None; 64];
    let mut occ: u64 = 0;
    let mut lo = [3u32; 3];
    let mut hi = [0u32; 3];
    let mut brick_bone_votes: BTreeMap<u16, f32> = BTreeMap::new();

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
                for &(bone, vote) in v.bone_votes.as_slice() {
                    *brick_bone_votes.entry(bone).or_default() += vote * w;
                }
            }
        }
    }
    if occ == 0 {
        return None;
    }

    let mut bone_idx = 0u32;
    let mut best_vote = -1.0f32;
    for (b, v) in brick_bone_votes {
        if v > best_vote {
            best_vote = v;
            bone_idx = u32::from(b);
        }
    }

    let mut brick_cells = Vec::with_capacity(occ.count_ones() as usize);
    let mut brick_voxels = Vec::with_capacity(occ.count_ones() as usize);
    for g in bit_to_grid.into_iter().flatten() {
        let (cell, voxel) = encode_voxel_cell(grid, g, material);
        brick_cells.push(cell);
        brick_voxels.push(voxel);
    }

    let origin = Vec3::new(
        base_g[0] as f32 * voxel_size,
        base_g[1] as f32 * voxel_size,
        base_g[2] as f32 * voxel_size,
    );
    let bmin = origin + Vec3::new(lo[0] as f32, lo[1] as f32, lo[2] as f32) * voxel_size;
    let bmax =
        origin + Vec3::new((hi[0] + 1) as f32, (hi[1] + 1) as f32, (hi[2] + 1) as f32) * voxel_size;
    let rev_occ = occ.reverse_bits();
    let bounds_packed =
        lo[0] | (lo[1] << 2) | (lo[2] << 4) | (hi[0] << 6) | (hi[1] << 8) | (hi[2] << 10);

    Some(BuiltBrick {
        brick: GpuVoxelBrick {
            origin_size: [origin.x, origin.y, origin.z, voxel_size],
            rev_occ_lo: rev_occ as u32,
            rev_occ_hi: (rev_occ >> 32) as u32,
            bounds_and_meta: GpuVoxelBrick::pack_bounds_and_meta(
                bounds_packed,
                bone_idx,
                brick_cells.len() as u32,
            ),
            cell_offset: 0,
        },
        cells: brick_cells,
        voxels: brick_voxels,
        center: (bmin + bmax) * 0.5,
        bmin,
        bmax,
    })
}

/// Group voxels into sparse `4×4×4` bricks and split spatially via Morton order into compact
/// Voxel Clusters (`<= MAX_BRICKS_PER_VOXEL_CLUSTER` bricks each) with bit-reversed occupancy
/// masks and fitted isotropic SGGX NDFs.
pub(in crate::dag_bvh) fn pack_voxels_into_clusters(
    grid: &HashMap<[i32; 3], DagVoxel>,
    voxel_size: f32,
    material: u32,
    out_bricks: &mut Vec<GpuVoxelBrick>,
    out_cells: &mut Vec<GpuVoxelCell>,
) -> Vec<PackedVoxelCluster> {
    if grid.is_empty() {
        return Vec::new();
    }

    let mut brick_buckets: BTreeMap<(i32, i32, i32), Vec<[i32; 3]>> = BTreeMap::new();
    for &g in grid.keys() {
        let key = (g[0].div_euclid(4), g[1].div_euclid(4), g[2].div_euclid(4));
        brick_buckets.entry(key).or_default().push(g);
    }

    let mut built: Vec<BuiltBrick> = brick_buckets
        .into_iter()
        .filter_map(|(coord, coords)| build_brick(grid, coord, coords, voxel_size, material))
        .collect();
    if built.is_empty() {
        return Vec::new();
    }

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
