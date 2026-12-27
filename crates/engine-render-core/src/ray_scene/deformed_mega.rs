//! Unified GPU-Driven Skinned & Wind MegaGeometry Pool (`deformed_mega.rs`).
//!
//! Replaces the legacy `ClusterTemplate::rigid_parts` 62-slot explosion, `SkinnedBatch`, and
//! `wind::Pool` with ONE `.ndag`-native MegaGeometry deformation pipeline:
//! - Deduplicates every active character (including `UAFMass` aliased crowd NPCs) AND every
//!   near-field wind-swaying plant by `(runtime_asset_id, skin_offset, skin_count, clod_tier)`.
//! - Every character emits **1 TLAS instance** (down from 62 bone-part instances!).
//! - Reads bind vertices + `GpuSkinVertex` directly from `.ndag` pages in VRAM, skins on GPU,
//!   instantiates hardware CLAS from `ClasPagePool`'s per-page `TriangleClusterTemplate`s in ONE
//!   indirect `INSTANTIATE_TRIANGLE_CLUSTER`, and builds all deformed Cluster-BLASes in ONE
//!   indirect `BUILD_CLUSTERS_BOTTOM_LEVEL`.

use crate::geometry_streaming::{ClasPagePool, GeometryStreamingSystem};
use crate::{DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_core::AssetId;
use engine_rhi::{BufferHandle, BufferUsage, PipelineHandle, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
    mega::{
        AccelerationBuild, Bottom, ClusterBuildLimits, ClusterOp, ClusterOpMode, Instantiate,
        NvIndirectBuild,
    },
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// Bit-62 tag in `PersistentRayPool::src_tlas[slot].blas` indicating an indirect deformed pose
/// resolved on GPU by `cs_compact_tlas` from `deform_blas_table[pose_slot]`.
pub(crate) const DEFORM_BLAS_TAG_BIT: u64 = 1u64 << 62;

pub(crate) const WIND_INNER_M: f32 = 14.0;
pub(crate) const WIND_OUTER_M: f32 = 22.0;
const MAX_WIND_POSES: usize = 16;
const MAX_WIND_CLUSTER_BUDGET: u32 = 8_192;

pub(crate) const SKIN_NEAR_DIST_M: f32 = 45.0;
pub(crate) const SKIN_MAX_DIST_M: f32 = 140.0;

const MAX_DEFORMED_POSES: usize = 1_024;
const MAX_DEFORMED_CLUSTERS: usize = 24_576;
const MAX_DEFORMED_VERTS: usize = 1_048_576;
const MAX_MESHLET_VERTS_U32: u32 = engine_gpu_abi::dag_limits::MAX_MESHLET_VERTS as u32;
const MAX_MESHLET_TRIS_U32: u32 = engine_gpu_abi::dag_limits::MAX_MESHLET_TRIS as u32;
const DEFORMED_VERTEX_BYTES: u64 = 32;
const POSE_HEADER_BYTES: u64 = 32;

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
struct DeformedPoseJob {
    asset_desc_bda: u64,
    pose_slot: u32,
    skin_offset: u32,
    prev_skin_offset: u32,
    skin_count: u32,
    strength: f32,
    error_threshold: f32,
    min_voxel_error: f32,
    _pad0: u32,
}
const _: () = assert!(size_of::<DeformedPoseJob>() == 40);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DeformSlotDesc {
    pose_headers_bda: u64,
    deform_blas_table_bda: u64,
    tasks_bda: u64,
    cluster_meta_bda: u64,
    inst_infos_bda: u64,
    blas_infos_bda: u64,
    blas_slots_bda: u64,
    tmp_clas_addrs_bda: u64,
    deformed_verts_bda: u64,
    counters_bda: u64,
    max_inst_clusters: u32,
    max_deformed_verts: u32,
    max_poses: u32,
    _pad0: u32,
}
const _: () = assert!(size_of::<DeformSlotDesc>() == 96);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DeformSelectPush {
    slot_desc_bda: u64,
    jobs_bda: u64,
    root_table_bda: u64,
    stream_table_bda: u64,
    root_tpl_bda: u64,
    stream_tpl_bda: u64,
    job_count: u32,
    _pad0: u32,
}
crate::assert_push_abi!(DeformSelectPush => crate::shaders::DEFORM_SELECT_COMP_PUSH_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DeformSkinPush {
    tasks_bda: u64,
    jobs_bda: u64,
    skins_bda: u64,
    deformed_verts_bda: u64,
    counters_bda: u64,
    max_inst_clusters: u32,
    _pad0: u32,
}
crate::assert_push_abi!(DeformSkinPush => crate::shaders::DEFORM_SKIN_COMP_PUSH_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DeformPublishPush {
    counters_bda: u64,
    tmp_blas_addrs_bda: u64,
    blas_slots_bda: u64,
    deform_blas_table_bda: u64,
    max_poses: u32,
    _pad0: u32,
}
crate::assert_push_abi!(DeformPublishPush => crate::shaders::DEFORM_PUBLISH_COMP_PUSH_BYTES);

#[inline]
pub(crate) fn wind_strength(depth: f32) -> f32 {
    let u = ((WIND_OUTER_M - depth) / (WIND_OUTER_M - WIND_INNER_M)).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// Collects near-field wind pose observations and selects top `<= MAX_WIND_POSES` phase groups
/// with hysteresis so plants sharing a wind phase move coherently without thrashing.
#[derive(Default)]
pub(crate) struct WindRequests {
    entries: HashMap<(AssetId, u32), (f32, u32, u32)>,
}

impl WindRequests {
    pub(crate) fn observe(
        &mut self,
        id: AssetId,
        offset: u32,
        previous: u32,
        count: u32,
        distance: f32,
    ) {
        if count == 0 || offset == u32::MAX || !distance.is_finite() || distance >= WIND_OUTER_M {
            return;
        }
        let e = self
            .entries
            .entry((id, offset))
            .or_insert((distance, count, previous));
        e.0 = e.0.min(distance);
    }

    /// Select up to `MAX_WIND_POSES` wind poses within cluster budget.
    pub(crate) fn select(
        self,
        asset_dag_id: &HashMap<AssetId, u32>,
        geom: &GeometryStreamingSystem,
        history: &mut HashSet<(AssetId, u32)>,
    ) -> Vec<(AssetId, u32, u32, u32, u32, f32)> {
        // Group by `wind_offset` so trunk & canopy of one plant share phase.
        let mut groups = BTreeMap::<u32, Vec<(AssetId, u32, u32, u32, f32, u32)>>::new();
        for ((id, off), (depth, count, prev)) in self.entries {
            let Some(&aid) = asset_dag_id.get(&id) else {
                continue;
            };
            let Some(info) = geom.asset_ray_info(aid) else {
                continue;
            };
            if !info.has_skin_stream || !info.root_uploaded {
                continue;
            }
            groups.entry(off).or_default().push((
                id,
                aid,
                prev,
                count,
                depth,
                info.resident_clusters,
            ));
        }
        let mut ordered: Vec<_> = groups
            .into_iter()
            .map(|(off, items)| {
                let d = items.iter().map(|r| r.4).fold(WIND_OUTER_M, f32::min);
                let prio = if items.iter().any(|r| history.contains(&(r.0, off))) {
                    d - 2.0
                } else {
                    d
                };
                (prio, off, d, items)
            })
            .collect();
        ordered.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        history.clear();
        let mut chosen = Vec::new();
        let mut cluster_budget = MAX_WIND_CLUSTER_BUDGET;
        for (_, off, depth, items) in ordered {
            let cost: u32 = items.iter().map(|r| r.5).sum();
            if cost > cluster_budget || chosen.len() + items.len() > MAX_WIND_POSES {
                continue;
            }
            cluster_budget -= cost;
            let s = wind_strength(depth);
            for (id, aid, prev, count, _, _) in items {
                history.insert((id, off));
                chosen.push((id, aid, off, prev, count, s));
            }
        }
        chosen
    }
}

/// Per-frame builder accumulating unique character & wind poses before dispatching ONE batched GPU pass.
pub(crate) struct DeformedFramePlan {
    key_to_slot: HashMap<DeformedPoseKey, u32>,
    jobs: Vec<(DeformedPoseJob, u32)>, // (job, est_clusters)
    est_clusters: usize,
    est_verts: usize,
    pub(crate) wind_poses: u32,
    pub(crate) wind_est_tris: u32,
}

impl DeformedFramePlan {
    pub(crate) fn new() -> Self {
        Self {
            key_to_slot: HashMap::new(),
            jobs: Vec::new(),
            est_clusters: 0,
            est_verts: 0,
            wind_poses: 0,
            wind_est_tris: 0,
        }
    }

    /// Deduplicate & enqueue a pose, returning its `pose_slot` (or `None` if budget reached or asset not ready).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn request_pose(
        &mut self,
        geom: &GeometryStreamingSystem,
        aid: u32,
        skin_offset: u32,
        prev_skin_offset: u32,
        skin_count: u32,
        strength: f32,
        clod_tier: u8,
        is_wind: bool,
    ) -> Option<u32> {
        let key = DeformedPoseKey {
            aid,
            skin_offset,
            skin_count,
            clod_tier,
        };
        if let Some(&slot) = self.key_to_slot.get(&key) {
            return Some(slot);
        }
        if self.jobs.len() >= MAX_DEFORMED_POSES {
            return None;
        }
        let info = geom.asset_ray_info(aid)?;
        if !info.has_skin_stream || !info.root_uploaded {
            return None;
        }
        let root_only = clod_tier > 0 && !info.min_voxel_error.is_finite();
        let est_c = if root_only {
            info.root_clusters.max(1) as usize
        } else {
            info.resident_clusters.max(1) as usize
        };
        let est_v = est_c * (MAX_MESHLET_VERTS_U32 as usize);
        if self.est_clusters + est_c > MAX_DEFORMED_CLUSTERS
            || self.est_verts + est_v > MAX_DEFORMED_VERTS
        {
            return None;
        }
        // Tier 0 (`< 45m` or wind): finest resident cut; Tier 1 (`>= 45m` non-voxel actor):
        // coarse `RootPage`-only cut (`parent_error == +INF`), cutting cluster/vertex cost 4-6x!
        let error_threshold = if clod_tier == 0 {
            0.0
        } else if root_only {
            1e30
        } else {
            (info.bounds_radius * 0.035).max(0.05)
        };
        let slot = self.jobs.len() as u32;
        self.key_to_slot.insert(key, slot);
        self.jobs.push((
            DeformedPoseJob {
                asset_desc_bda: info.asset_desc_bda,
                pose_slot: slot,
                skin_offset,
                prev_skin_offset,
                skin_count,
                strength,
                error_threshold,
                min_voxel_error: info.min_voxel_error,
                _pad0: 0,
            },
            est_c as u32,
        ));
        self.est_clusters += est_c;
        self.est_verts += est_v;
        if is_wind {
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

struct DeformedSlotBuffers {
    cap_poses: usize,
    cap_clusters: usize,
    cap_verts: usize,
    slot_desc: GpuBuffer,
    jobs_upload: GpuBuffer,
    counters: GpuBuffer,
    pose_headers: GpuBuffer,
    deform_blas_table: GpuBuffer,
    tasks: GpuBuffer,
    cluster_meta: GpuBuffer,
    inst_infos: GpuBuffer,
    blas_infos: GpuBuffer,
    blas_slots: GpuBuffer,
    tmp_clas_addrs: GpuBuffer,
    tmp_blas_addrs: GpuBuffer,
    deformed_verts: GpuBuffer,
    clas_implicit: GpuBuffer,
    clas_implicit_bytes: u64,
    blas_implicit: GpuBuffer,
    blas_implicit_bytes: u64,
    scratch: GpuBuffer,
    scratch_bytes: u64,
}

impl DeformedSlotBuffers {
    fn new(
        d: &Arc<VulkanDevice>,
        cap_poses: usize,
        cap_clusters: usize,
        cap_verts: usize,
    ) -> Result<Self> {
        let ext = d.mega_device().context("NV CLAS unavailable")?;
        let cp = cap_poses.clamp(64, MAX_DEFORMED_POSES);
        let cc = cap_clusters.clamp(2_048, MAX_DEFORMED_CLUSTERS);
        let cv = cap_verts.clamp(65_536, MAX_DEFORMED_VERTS);

        let inst_limits = ClusterBuildLimits::triangle_clusters(
            ClusterOp::InstantiateTriangleCluster,
            ClusterOpMode::ImplicitDestinations,
            cc as u32,
            [MAX_MESHLET_TRIS_U32, MAX_MESHLET_VERTS_U32],
            [
                (cc as u32).saturating_mul(MAX_MESHLET_TRIS_U32),
                (cv as u32).max(cc as u32),
            ],
            true,
        );
        let inst_sizes = inst_limits.build_sizes(d);
        let blas_limits = ClusterBuildLimits::bottom_level(
            ClusterOpMode::ImplicitDestinations,
            cp as u32,
            cc.min(4_096) as u32,
            cc as u32,
            true,
        );
        let blas_sizes = blas_limits.build_sizes(d);

        let clas_implicit_bytes = inst_sizes.acceleration_structure_size.max(65_536);
        let blas_implicit_bytes = blas_sizes.acceleration_structure_size.max(65_536);
        let scratch_bytes = inst_sizes
            .build_scratch_size
            .max(blas_sizes.build_scratch_size)
            .max(ext.scratch_alignment);

        let gpu_buf = |name: &str, bytes: u64, usage: BufferUsage, loc: MemoryLocation| {
            GpuBuffer::new(Arc::clone(d), MemoryClass::RayTracing, name, bytes, usage, loc)
        };
        let rw_as = BufferUsage::STORAGE_BUFFER
            | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
            | BufferUsage::INDIRECT_BUFFER;
        let as_store = BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER;
        let jobs_upload = gpu_buf(
            "DeformPoseJobs",
            (cp * size_of::<DeformedPoseJob>()) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        let counters = gpu_buf(
            "DeformCounters",
            32,
            rw_as | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let pose_headers = gpu_buf(
            "DeformPoseHeaders",
            (cp as u64) * POSE_HEADER_BYTES,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let deform_blas_table = gpu_buf(
            "DeformBlasTable",
            (cp * 8) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let tasks = gpu_buf(
            "DeformClusterTasks",
            (cc * 32) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let cluster_meta = gpu_buf(
            "DeformClusterMeta",
            (cc * 16) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let inst_infos = gpu_buf(
            "DeformInstInfos",
            (cc * size_of::<Instantiate>()) as u64,
            rw_as,
            MemoryLocation::GpuOnly,
        )?;
        let blas_infos = gpu_buf(
            "DeformBlasInfos",
            (cp * size_of::<Bottom>()) as u64,
            rw_as,
            MemoryLocation::GpuOnly,
        )?;
        let blas_slots = gpu_buf(
            "DeformBlasSlots",
            (cp * 4) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let tmp_clas_addrs = gpu_buf(
            "DeformClasAddrs",
            (cc * 8) as u64,
            rw_as,
            MemoryLocation::GpuOnly,
        )?;
        let tmp_blas_addrs = gpu_buf(
            "DeformBlasAddrs",
            (cp * 8) as u64,
            rw_as,
            MemoryLocation::GpuOnly,
        )?;
        let deformed_verts = gpu_buf(
            "DeformVertices",
            (cv as u64) * DEFORMED_VERTEX_BYTES,
            BufferUsage::STORAGE_BUFFER
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            MemoryLocation::GpuOnly,
        )?;
        let clas_implicit = gpu_buf(
            "DeformClasImplicit",
            clas_implicit_bytes + ext.cluster_alignment,
            as_store,
            MemoryLocation::GpuOnly,
        )?;
        let blas_implicit = gpu_buf(
            "DeformBlasImplicit",
            blas_implicit_bytes + ext.blas_alignment,
            as_store,
            MemoryLocation::GpuOnly,
        )?;
        let scratch = gpu_buf(
            "DeformAsScratch",
            scratch_bytes + ext.scratch_alignment,
            as_store,
            MemoryLocation::GpuOnly,
        )?;
        let mut slot_desc = gpu_buf(
            "DeformSlotDesc",
            size_of::<DeformSlotDesc>() as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        let desc = DeformSlotDesc {
            pose_headers_bda: pose_headers.device_address,
            deform_blas_table_bda: deform_blas_table.device_address,
            tasks_bda: tasks.device_address,
            cluster_meta_bda: cluster_meta.device_address,
            inst_infos_bda: inst_infos.device_address,
            blas_infos_bda: blas_infos.device_address,
            blas_slots_bda: blas_slots.device_address,
            tmp_clas_addrs_bda: tmp_clas_addrs.device_address,
            deformed_verts_bda: deformed_verts.device_address,
            counters_bda: counters.device_address,
            max_inst_clusters: cc as u32,
            max_deformed_verts: cv as u32,
            max_poses: cp as u32,
            _pad0: 0,
        };
        slot_desc.write_mapped(0, bytemuck::bytes_of(&desc))?;
        Ok(Self {
            cap_poses: cp,
            cap_clusters: cc,
            cap_verts: cv,
            slot_desc,
            jobs_upload,
            counters,
            pose_headers,
            deform_blas_table,
            tasks,
            cluster_meta,
            inst_infos,
            blas_infos,
            blas_slots,
            tmp_clas_addrs,
            tmp_blas_addrs,
            deformed_verts,
            clas_implicit,
            clas_implicit_bytes,
            blas_implicit,
            blas_implicit_bytes,
            scratch,
            scratch_bytes,
        })
    }

    fn declare(&self, frame: &mut dyn ResourceAuditFrame, site: ResourceSiteDesc) -> Result<()> {
        for (b, writable) in [
            (&self.slot_desc, false),
            (&self.jobs_upload, false),
            (&self.counters, true),
            (&self.pose_headers, true),
            (&self.deform_blas_table, true),
            (&self.tasks, true),
            (&self.cluster_meta, true),
            (&self.inst_infos, true),
            (&self.blas_infos, true),
            (&self.blas_slots, true),
            (&self.tmp_clas_addrs, true),
            (&self.tmp_blas_addrs, true),
            (&self.deformed_verts, true),
            (&self.clas_implicit, true),
            (&self.blas_implicit, true),
            (&self.scratch, true),
        ] {
            frame.audit_buffer(b.handle, site, writable)?;
        }
        Ok(())
    }
}

/// Output handles returned by `DeformedMegaPool::record` for `PersistentRayPool` and `MegaGeometryBuildTLAS`.
pub(crate) struct DeformedRecordOutput {
    pub(crate) blas_table_bda: u64,
    pub(crate) blas_table_handle: BufferHandle,
    pub(crate) blas_storage_handle: BufferHandle,
    pub(crate) read_handles: [BufferHandle; 3],
}

#[derive(Default)]
pub(crate) struct DeformedMegaPool {
    slots: [Option<DeformedSlotBuffers>; MAX_FRAMES_IN_FLIGHT],
}

impl DeformedMegaPool {
    #[inline]
    pub(crate) fn encode_indirect_blas(pose_slot: u32) -> u64 {
        DEFORM_BLAS_TAG_BIT | u64::from(pose_slot)
    }

    #[inline]
    pub(crate) fn pose_header_bda(base_bda: u64, pose_slot: u32) -> u64 {
        base_bda + u64::from(pose_slot) * POSE_HEADER_BYTES
    }

    /// Ensure the active flight slot buffers are large enough for `plan` and return the stable
    /// `pose_headers_base_bda` BEFORE emitting TLAS instances (`RayBinding.batch`).
    pub(crate) fn prepare_slot_headers(
        &mut self,
        d: &Arc<VulkanDevice>,
        frame_slot: usize,
        plan: &DeformedFramePlan,
        cur_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> Result<Option<u64>> {
        if plan.is_empty() || d.mega_device().is_none() {
            return Ok(None);
        }
        let s = frame_slot % MAX_FRAMES_IN_FLIGHT;
        let need_p = plan.jobs.len();
        let need_c = plan.est_clusters.max(1);
        let need_v = plan.est_verts.max(1);
        let must_grow = self.slots[s].as_ref().is_none_or(|b| {
            b.cap_poses < need_p || b.cap_clusters < need_c || b.cap_verts < need_v
        });
        if must_grow {
            let cur_p = self.slots[s].as_ref().map_or(0, |b| b.cap_poses);
            let cur_c = self.slots[s].as_ref().map_or(0, |b| b.cap_clusters);
            let cur_v = self.slots[s].as_ref().map_or(0, |b| b.cap_verts);
            let next_p = cur_p.max(need_p.next_power_of_two()).min(MAX_DEFORMED_POSES);
            let next_c = cur_c
                .max(need_c.next_power_of_two())
                .min(MAX_DEFORMED_CLUSTERS);
            let next_v = cur_v.max(need_v.next_power_of_two()).min(MAX_DEFORMED_VERTS);
            let retire = cur_tl + MAX_FRAMES_IN_FLIGHT as u64;
            if let Some(old) =
                self.slots[s].replace(DeformedSlotBuffers::new(d, next_p, next_c, next_v)?)
            {
                deferred.push(retire, old);
            }
        }
        Ok(Some(
            self.slots[s].as_ref().unwrap().pose_headers.device_address,
        ))
    }

    /// Record the unified GPU deformation + `INSTANTIATE_TRIANGLE_CLUSTER` + `BUILD_CLUSTERS_BOTTOM_LEVEL` pipeline.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        geom: &GeometryStreamingSystem,
        clas_pool: &ClasPagePool,
        plan: &DeformedFramePlan,
        frame_slot: usize,
        root_table_bda: u64,
        stream_table_bda: u64,
        skins_buf: (BufferHandle, u64),
        pipes: DeformPipelines,
    ) -> Result<Option<DeformedRecordOutput>> {
        if plan.is_empty() {
            return Ok(None);
        }
        let Some(ext) = d.mega_device() else {
            return Ok(None);
        };
        let s = frame_slot % MAX_FRAMES_IN_FLIGHT;
        let Some(bufs) = self.slots[s].as_mut() else {
            return Ok(None);
        };

        let raw_jobs: Vec<DeformedPoseJob> = plan.jobs.iter().map(|(j, _)| *j).collect();
        bufs.jobs_upload
            .write_mapped(0, bytemuck::cast_slice(&raw_jobs))?;

        let job_count = raw_jobs.len() as u32;
        let max_per_blas = plan
            .jobs
            .iter()
            .map(|(_, c)| *c)
            .max()
            .unwrap_or(1)
            .clamp(1, 4_096);
        let est_clusters_u32 = (plan.est_clusters as u32).clamp(1, bufs.cap_clusters as u32);
        let est_verts_u32 = (plan.est_verts as u32).clamp(est_clusters_u32, bufs.cap_verts as u32);

        let desc_id = rdg.track_buffer(bufs.slot_desc.handle);
        let jobs_id = rdg.track_buffer(bufs.jobs_upload.handle);
        let counters_id = rdg.track_buffer(bufs.counters.handle);
        let headers_id = rdg.track_buffer(bufs.pose_headers.handle);
        let blas_tbl_id = rdg.track_buffer(bufs.deform_blas_table.handle);
        let tasks_id = rdg.track_buffer(bufs.tasks.handle);
        let meta_id = rdg.track_buffer(bufs.cluster_meta.handle);
        let inst_infos_id = rdg.track_buffer(bufs.inst_infos.handle);
        let blas_infos_id = rdg.track_buffer(bufs.blas_infos.handle);
        let blas_slots_id = rdg.track_buffer(bufs.blas_slots.handle);
        let tmp_clas_id = rdg.track_buffer(bufs.tmp_clas_addrs.handle);
        let tmp_blas_id = rdg.track_buffer(bufs.tmp_blas_addrs.handle);
        let verts_id = rdg.track_buffer(bufs.deformed_verts.handle);
        let clas_imp_id = rdg.track_buffer(bufs.clas_implicit.handle);
        let blas_imp_id = rdg.track_buffer(bufs.blas_implicit.handle);
        let scratch_id = rdg.track_buffer(bufs.scratch.handle);
        let skins_id = rdg.track_buffer(skins_buf.0);

        let bank_ids: Vec<_> = geom
            .root_bank_handles()
            .into_iter()
            .chain(geom.stream_bank_handles_live())
            .map(|h| rdg.track_buffer(h))
            .collect();
        let tpl_slab_ids: Vec<_> = clas_pool
            .tpl_slab_handles()
            .map(|h| rdg.track_buffer(h))
            .collect();

        // 1. Reset 32-byte counters (`[inst_c, def_v, blas_c, pad, dispatch_x, y, z, pad]`).
        rdg.fill_buffer_range(
            "DeformResetCounters",
            RdgQueue::AsyncCompute,
            counters_id,
            0,
            32,
            0,
        );

        // 2. Select watertight resident triangle cuts & templates for all unique poses on GPU.
        let mut sel_deps = Vec::with_capacity(bank_ids.len() + 12);
        for &bid in &bank_ids {
            sel_deps.push((bid, RdgBufferUsage::ComputeStorageRead));
        }
        if let Some(h) = clas_pool.root_tpl_handle() {
            sel_deps.push((rdg.track_buffer(h), RdgBufferUsage::ComputeStorageRead));
        }
        if let Some(h) = clas_pool.stream_tpl_handle() {
            sel_deps.push((rdg.track_buffer(h), RdgBufferUsage::ComputeStorageRead));
        }
        sel_deps.push((desc_id, RdgBufferUsage::ComputeStorageRead));
        sel_deps.push((jobs_id, RdgBufferUsage::ComputeStorageRead));
        sel_deps.push((headers_id, RdgBufferUsage::ComputeStorageWrite));
        sel_deps.push((blas_tbl_id, RdgBufferUsage::ComputeStorageWrite));
        sel_deps.push((tasks_id, RdgBufferUsage::ComputeStorageWrite));
        sel_deps.push((meta_id, RdgBufferUsage::ComputeStorageWrite));
        sel_deps.push((inst_infos_id, RdgBufferUsage::ComputeStorageWrite));
        sel_deps.push((blas_infos_id, RdgBufferUsage::ComputeStorageWrite));
        sel_deps.push((blas_slots_id, RdgBufferUsage::ComputeStorageWrite));
        sel_deps.push((counters_id, RdgBufferUsage::ComputeStorageReadWrite));

        let sel_pc = DeformSelectPush {
            slot_desc_bda: bufs.slot_desc.device_address,
            jobs_bda: bufs.jobs_upload.device_address,
            root_table_bda,
            stream_table_bda,
            root_tpl_bda: clas_pool.root_tpl_bda(),
            stream_tpl_bda: clas_pool.stream_tpl_bda(),
            job_count,
            _pad0: 0,
        };
        rdg.add_system(
            "DeformSelectClusters",
            RdgQueue::AsyncCompute,
            vec![],
            sel_deps,
            GpuCommand::compute(pipes.select, &sel_pc, [job_count, 1, 1]),
            false,
        );

        // 3. Indirect GPU vertex skinning directly from `.ndag` pages (`[inst_clusters, 1, 1]`).
        let mut skin_deps = Vec::with_capacity(bank_ids.len() + 5);
        for &bid in &bank_ids {
            skin_deps.push((bid, RdgBufferUsage::ComputeStorageRead));
        }
        skin_deps.push((tasks_id, RdgBufferUsage::ComputeStorageRead));
        skin_deps.push((jobs_id, RdgBufferUsage::ComputeStorageRead));
        skin_deps.push((skins_id, RdgBufferUsage::ComputeStorageRead));
        skin_deps.push((counters_id, RdgBufferUsage::IndirectAndComputeRead));
        skin_deps.push((verts_id, RdgBufferUsage::ComputeStorageWrite));

        let skin_pc = DeformSkinPush {
            tasks_bda: bufs.tasks.device_address,
            jobs_bda: bufs.jobs_upload.device_address,
            skins_bda: skins_buf.1,
            deformed_verts_bda: bufs.deformed_verts.device_address,
            counters_bda: bufs.counters.device_address,
            max_inst_clusters: bufs.cap_clusters as u32,
            _pad0: 0,
        };
        rdg.add_system(
            "DeformSkinVertices",
            RdgQueue::AsyncCompute,
            vec![],
            skin_deps,
            DispatchSize::Indirect {
                args_buffer: counters_id,
                args_offset: 16,
            }
            .command(pipes.skin, &skin_pc, false),
            false,
        );

        // 4. ONE batched `INSTANTIATE_TRIANGLE_CLUSTER (IMPLICIT_DESTINATIONS, count_address)`!
        let inst_limits = ClusterBuildLimits::triangle_clusters(
            ClusterOp::InstantiateTriangleCluster,
            ClusterOpMode::ImplicitDestinations,
            est_clusters_u32,
            [MAX_MESHLET_TRIS_U32, MAX_MESHLET_VERTS_U32],
            [
                est_clusters_u32.saturating_mul(MAX_MESHLET_TRIS_U32),
                est_verts_u32,
            ],
            true,
        );
        let mut inst_deps = Vec::with_capacity(tpl_slab_ids.len() + 6);
        for &sid in &tpl_slab_ids {
            inst_deps.push((sid, RdgBufferUsage::AccelerationInput));
        }
        inst_deps.push((inst_infos_id, RdgBufferUsage::AccelerationInput));
        inst_deps.push((verts_id, RdgBufferUsage::AccelerationInput));
        inst_deps.push((counters_id, RdgBufferUsage::AccelerationInput));
        inst_deps.push((clas_imp_id, RdgBufferUsage::ComputeStorageWrite));
        inst_deps.push((scratch_id, RdgBufferUsage::ComputeStorageWrite));
        inst_deps.push((tmp_clas_id, RdgBufferUsage::ComputeStorageWrite));

        let inst_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
            limits: inst_limits,
            implicit: bufs
                .clas_implicit
                .device_address
                .next_multiple_of(ext.cluster_alignment),
            implicit_bytes: bufs.clas_implicit_bytes,
            scratch: bufs
                .scratch
                .device_address
                .next_multiple_of(ext.scratch_alignment),
            scratch_bytes: bufs.scratch_bytes,
            dst_addresses: bufs.tmp_clas_addrs.device_address,
            dst_addresses_stride: 8,
            dst_addresses_bytes: (u64::from(est_clusters_u32)) * 8,
            dst_sizes: 0,
            dst_sizes_stride: 0,
            dst_sizes_bytes: 0,
            src_infos: bufs.inst_infos.device_address,
            src_infos_stride: size_of::<Instantiate>() as u64,
            src_infos_bytes: (u64::from(est_clusters_u32)) * (size_of::<Instantiate>() as u64),
            count_address: bufs.counters.device_address + 16,
            resolution_flags: 0,
        });
        rdg.add_system(
            "DeformInstantiateCLAS",
            RdgQueue::AsyncCompute,
            vec![],
            inst_deps,
            GpuCommand::acceleration(inst_cmd),
            true,
        );

        // 5. ONE batched `BUILD_CLUSTERS_BOTTOM_LEVEL (IMPLICIT_DESTINATIONS, count_address)`!
        let blas_limits = ClusterBuildLimits::bottom_level(
            ClusterOpMode::ImplicitDestinations,
            job_count,
            max_per_blas,
            est_clusters_u32,
            true,
        );
        let blas_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
            limits: blas_limits,
            implicit: bufs
                .blas_implicit
                .device_address
                .next_multiple_of(ext.blas_alignment),
            implicit_bytes: bufs.blas_implicit_bytes,
            scratch: bufs
                .scratch
                .device_address
                .next_multiple_of(ext.scratch_alignment),
            scratch_bytes: bufs.scratch_bytes,
            dst_addresses: bufs.tmp_blas_addrs.device_address,
            dst_addresses_stride: 8,
            dst_addresses_bytes: u64::from(job_count) * 8,
            dst_sizes: 0,
            dst_sizes_stride: 0,
            dst_sizes_bytes: 0,
            src_infos: bufs.blas_infos.device_address,
            src_infos_stride: size_of::<Bottom>() as u64,
            src_infos_bytes: u64::from(job_count) * (size_of::<Bottom>() as u64),
            count_address: bufs.counters.device_address + 8,
            resolution_flags: 0,
        });
        rdg.add_system(
            "DeformBuildBLAS",
            RdgQueue::AsyncCompute,
            vec![],
            vec![
                (clas_imp_id, RdgBufferUsage::AccelerationInput),
                (tmp_clas_id, RdgBufferUsage::AccelerationInput),
                (blas_infos_id, RdgBufferUsage::AccelerationInput),
                (counters_id, RdgBufferUsage::AccelerationInput),
                (blas_imp_id, RdgBufferUsage::ComputeStorageWrite),
                (scratch_id, RdgBufferUsage::ComputeStorageWrite),
                (tmp_blas_id, RdgBufferUsage::ComputeStorageWrite),
            ],
            GpuCommand::acceleration(blas_cmd),
            true,
        );

        // 6. Scatter built BLAS BDAs into `deform_blas_table[pose_slot]` for `cs_compact_tlas`.
        let pub_pc = DeformPublishPush {
            counters_bda: bufs.counters.device_address,
            tmp_blas_addrs_bda: bufs.tmp_blas_addrs.device_address,
            blas_slots_bda: bufs.blas_slots.device_address,
            deform_blas_table_bda: bufs.deform_blas_table.device_address,
            max_poses: bufs.cap_poses as u32,
            _pad0: 0,
        };
        rdg.add_system(
            "DeformPublishBlasTable",
            RdgQueue::AsyncCompute,
            vec![],
            vec![
                (counters_id, RdgBufferUsage::ComputeStorageRead),
                (tmp_blas_id, RdgBufferUsage::ComputeStorageRead),
                (blas_slots_id, RdgBufferUsage::ComputeStorageRead),
                (blas_tbl_id, RdgBufferUsage::ComputeStorageWrite),
            ],
            GpuCommand::compute(pipes.publish, &pub_pc, [job_count.div_ceil(64), 1, 1]),
            false,
        );

        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "DeformedMegaPool", "Graphics");
            frame.audit_buffer(skins_buf.0, site, false)?;
            bufs.declare(frame, site)?;
        }

        Ok(Some(DeformedRecordOutput {
            blas_table_bda: bufs.deform_blas_table.device_address,
            blas_table_handle: bufs.deform_blas_table.handle,
            blas_storage_handle: bufs.blas_implicit.handle,
            read_handles: [
                bufs.pose_headers.handle,
                bufs.cluster_meta.handle,
                bufs.deformed_verts.handle,
            ],
        }))
    }
}
