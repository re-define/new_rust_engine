//! 26-neighbor SGGX projected-area weighted `CoverageHeap` voxel reduction.

use super::{DagVoxel, hash_to_unit_f32, hash_voxel_u32};
use glam::Vec3;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

impl DagVoxel {
    /// CoverageHeap transfer: probabilistic discrete UV selection (never averages across
    /// disconnected UV islands) and over/under `SrcBlend`/`DstBlend` for SGGX NDF and coverage union.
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
        self.bone_votes
            .merge_scaled(&src.bone_votes, dst_blend, ndf_src_w);
        self.coverage = (src_cov + dst_cov - src_cov * dst_cov).clamp(0.0, 1.0);
    }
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
        // Min-heap: pop lowest-coverage voxel first.
        other
            .coverage
            .total_cmp(&self.coverage)
            .then_with(|| self.key.cmp(&other.key))
    }
}

/// Pops lowest-coverage voxels while `grid.len() > effective_target`, saving popped voxels in
/// `extra_voxels` (for coarser parent DAG levels) and transferring coverage, SGGX NDF, and
/// discrete UV to existing 26-neighbors weighted by `voxel.ndf.projected_area(direction)`.
pub(super) fn run_coverage_heap_reduction(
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
            continue;
        }
        let Some(removed) = grid.remove(&top.key) else {
            continue;
        };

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

        // Preserve removed voxel in `extra_voxels` so coarser parent DAG levels retain density.
        extra_voxels.push(removed);
    }

    extra_voxels
}
