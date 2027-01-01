//! Unified GPU-Driven Skinned & Wind MegaGeometry Pool (`deformed_mega`).
//!
//! Replaces legacy bone-part explosions with ONE `.ndag`-native MegaGeometry deformation pipeline:
//! - Deduplicates active characters (including `UAFMass` crowd aliases) and wind plants
//!   by `(runtime_asset_id, skin_offset, skin_count, clod_tier)`.
//! - Emits 1 TLAS instance per actor, skins directly from `.ndag` pages in VRAM, instantiates
//!   hardware CLAS from `ClasPagePool` templates, and builds deformed Cluster-BLASes in one batch.

mod buffers;
mod record;

pub(crate) use record::{DeformRecordInput, DeformedMegaPool, DeformedRecordOutput};

use crate::geometry_streaming::GeometryStreamingSystem;
use bytemuck::{Pod, Zeroable};
use engine_gpu_abi::{DAG_MAX_TRIANGLES, DAG_MAX_VERTICES};
use engine_rhi::PipelineHandle;
use engine_rhi_vulkan::mega::{ClusterBuildLimits, ClusterOp, ClusterOpMode};
use std::collections::HashMap;

/// Bit-62 tag in `PersistentRayPool::src_tlas[slot].blas` indicating an indirect deformed pose
/// resolved on GPU by `cs_compact_tlas` from `deform_blas_table[pose_slot]`.
pub(crate) const DEFORM_BLAS_TAG_BIT: u64 = 1u64 << 62;

pub(crate) const SKIN_NEAR_DIST_M: f32 = 45.0;
pub(crate) const SKIN_MAX_DIST_M: f32 = 140.0;

pub(super) const MAX_DEFORMED_POSES: usize = 1_024;
// Characters have priority. Wind also has to fit the remaining geometry budget.
pub(super) const MAX_WIND_POSES: usize = MAX_DEFORMED_POSES / 2;
pub(super) const MAX_DEFORMED_CLUSTERS: usize = 24_576;
pub(super) const MAX_DEFORMED_VERTS: usize = 1_048_576;
pub(super) const DEFORMED_VERTEX_BYTES: u64 = 32;
pub(super) const POSE_HEADER_BYTES: u64 = 32;

#[derive(Clone, Copy)]
pub(crate) struct DeformPipelines {
    pub select: PipelineHandle,
    pub skin: PipelineHandle,
    pub publish: PipelineHandle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DeformedPoseKey {
    pub aid: u32,
    pub skin_offset: u32,
    pub skin_count: u32,
    pub clod_tier: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct DeformedPoseJob {
    pub(super) asset_desc_bda: u64,
    pub(super) pose_slot: u32,
    pub(super) skin_offset: u32,
    pub(super) prev_skin_offset: u32,
    pub(super) skin_count: u32,
    pub(super) strength: f32,
    pub(super) error_threshold: f32,
    pub(super) min_voxel_error: f32,
    pub(super) _pad0: u32,
}
const _: () = assert!(size_of::<DeformedPoseJob>() == 40);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct DeformSlotDesc {
    pub(super) pose_headers_bda: u64,
    pub(super) deform_blas_table_bda: u64,
    pub(super) tasks_bda: u64,
    pub(super) cluster_meta_bda: u64,
    pub(super) inst_infos_bda: u64,
    pub(super) blas_infos_bda: u64,
    pub(super) blas_slots_bda: u64,
    pub(super) tmp_clas_addrs_bda: u64,
    pub(super) deformed_verts_bda: u64,
    pub(super) counters_bda: u64,
    pub(super) max_inst_clusters: u32,
    pub(super) max_deformed_verts: u32,
    pub(super) max_poses: u32,
    pub(super) _pad0: u32,
}
const _: () = assert!(size_of::<DeformSlotDesc>() == 96);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct DeformSelectPush {
    pub(super) slot_desc_bda: u64,
    pub(super) jobs_bda: u64,
    pub(super) root_table_bda: u64,
    pub(super) stream_table_bda: u64,
    pub(super) root_tpl_bda: u64,
    pub(super) stream_tpl_bda: u64,
    pub(super) job_count: u32,
    pub(super) _pad0: u32,
}
crate::assert_push_abi!(DeformSelectPush => crate::shaders::DEFORM_SELECT_COMP_PUSH_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct DeformSkinPush {
    pub(super) tasks_bda: u64,
    pub(super) jobs_bda: u64,
    pub(super) skins_bda: u64,
    pub(super) deformed_verts_bda: u64,
    pub(super) counters_bda: u64,
    pub(super) max_inst_clusters: u32,
    pub(super) _pad0: u32,
}
crate::assert_push_abi!(DeformSkinPush => crate::shaders::DEFORM_SKIN_COMP_PUSH_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct DeformPublishPush {
    pub(super) counters_bda: u64,
    pub(super) tmp_blas_addrs_bda: u64,
    pub(super) blas_slots_bda: u64,
    pub(super) deform_blas_table_bda: u64,
    pub(super) max_poses: u32,
    pub(super) _pad0: u32,
}
crate::assert_push_abi!(DeformPublishPush => crate::shaders::DEFORM_PUBLISH_COMP_PUSH_BYTES);

pub(super) fn inst_cluster_limits(clusters: u32, verts: u32) -> ClusterBuildLimits {
    ClusterBuildLimits::triangle_clusters(
        ClusterOp::InstantiateTriangleCluster,
        ClusterOpMode::ImplicitDestinations,
        clusters,
        [DAG_MAX_TRIANGLES, DAG_MAX_VERTICES],
        [
            clusters.saturating_mul(DAG_MAX_TRIANGLES),
            verts.max(clusters),
        ],
        true,
    )
}

pub(super) fn deform_blas_limits(
    poses: u32,
    max_per_blas: u32,
    clusters: u32,
) -> ClusterBuildLimits {
    ClusterBuildLimits::bottom_level(
        ClusterOpMode::ImplicitDestinations,
        poses,
        max_per_blas,
        clusters,
        true,
    )
}

/// Per-frame builder accumulating unique character & wind poses before dispatching ONE batched GPU pass.
#[derive(Default)]
pub(crate) struct DeformedFramePlan {
    key_to_slot: HashMap<DeformedPoseKey, u32>,
    pub(super) jobs: Vec<DeformedPoseJob>,
    pub(super) max_clusters_per_pose: u32,
    pub(super) est_clusters: usize,
    pub(super) est_verts: usize,
    pub(crate) wind_poses: u32,
    pub(crate) wind_est_tris: u32,
}

/// Single skinned actor or wind pose request for [`DeformedFramePlan::request_pose`].
pub(crate) struct PoseRequest {
    pub aid: u32,
    pub skin_offset: u32,
    pub prev_skin_offset: u32,
    pub skin_count: u32,
    pub strength: f32,
    pub clod_tier: u8,
    pub is_wind: bool,
}

impl DeformedFramePlan {
    pub(super) fn wind_capacity(&self) -> (usize, usize) {
        let slots = (MAX_DEFORMED_POSES - self.jobs.len()).min(MAX_WIND_POSES);
        let by_vertices = (MAX_DEFORMED_VERTS - self.est_verts) / DAG_MAX_VERTICES as usize;
        (
            slots,
            by_vertices.min(MAX_DEFORMED_CLUSTERS - self.est_clusters),
        )
    }

    /// Deduplicate & enqueue a pose, returning its `pose_slot` (or `None` if budget reached or asset not ready).
    pub(crate) fn request_pose(
        &mut self,
        geom: &GeometryStreamingSystem,
        req: PoseRequest,
    ) -> Option<u32> {
        let key = DeformedPoseKey {
            aid: req.aid,
            skin_offset: req.skin_offset,
            skin_count: req.skin_count,
            clod_tier: req.clod_tier,
        };
        if let Some(&slot) = self.key_to_slot.get(&key) {
            return Some(slot);
        }
        if self.jobs.len() >= MAX_DEFORMED_POSES {
            return None;
        }
        let info = geom.asset_ray_info(req.aid)?;
        if !info.has_skin_stream || !info.root_uploaded {
            return None;
        }
        let root_only = req.clod_tier > 0 && !info.min_voxel_error.is_finite();
        let est_c = if req.is_wind && req.clod_tier == 0 {
            info.fine_skin_clusters.max(1) as usize
        } else if root_only {
            info.root_clusters.max(1) as usize
        } else {
            info.resident_clusters.max(1) as usize
        };
        let est_v = est_c * (DAG_MAX_VERTICES as usize);
        if self.est_clusters + est_c > MAX_DEFORMED_CLUSTERS
            || self.est_verts + est_v > MAX_DEFORMED_VERTS
        {
            return None;
        }
        let error_threshold = if req.clod_tier == 0 {
            0.0
        } else if root_only {
            1e30
        } else {
            (info.bounds_radius * 0.035).max(0.05)
        };
        let slot = self.jobs.len() as u32;
        self.key_to_slot.insert(key, slot);
        self.jobs.push(DeformedPoseJob {
            asset_desc_bda: info.asset_desc_bda,
            pose_slot: slot,
            skin_offset: req.skin_offset,
            prev_skin_offset: req.prev_skin_offset,
            skin_count: req.skin_count,
            strength: req.strength,
            error_threshold,
            min_voxel_error: info.min_voxel_error,
            _pad0: 0,
        });
        self.max_clusters_per_pose = self.max_clusters_per_pose.max(est_c as u32);
        self.est_clusters += est_c;
        self.est_verts += est_v;
        if req.is_wind {
            self.wind_poses += 1;
            self.wind_est_tris = self.wind_est_tris.saturating_add((est_c as u32) * 96);
        }
        Some(slot)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }
}
