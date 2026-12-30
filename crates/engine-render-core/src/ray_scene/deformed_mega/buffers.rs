//! Per-in-flight-slot GPU storage & scratch buffers for `DeformedMegaPool`.

use super::{
    DEFORMED_VERTEX_BYTES, DeformSlotDesc, DeformedPoseJob, MAX_DEFORMED_CLUSTERS,
    MAX_DEFORMED_POSES, MAX_DEFORMED_VERTS, POSE_HEADER_BYTES, deform_blas_limits,
    inst_cluster_limits,
};
use anyhow::{Context, Result};
use engine_rhi::{BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice,
    mega::{CLUSTERS_BOTTOM_LEVEL_INFO_BYTES, INSTANTIATE_CLUSTER_INFO_BYTES},
};
use std::sync::Arc;

pub(super) struct DeformedSlotBuffers {
    pub(super) cap_poses: usize,
    pub(super) cap_clusters: usize,
    pub(super) cap_verts: usize,
    pub(super) slot_desc: GpuBuffer,
    pub(super) jobs_upload: GpuBuffer,
    pub(super) counters: GpuBuffer,
    pub(super) pose_headers: GpuBuffer,
    pub(super) deform_blas_table: GpuBuffer,
    pub(super) tasks: GpuBuffer,
    pub(super) cluster_meta: GpuBuffer,
    pub(super) inst_infos: GpuBuffer,
    pub(super) blas_infos: GpuBuffer,
    pub(super) blas_slots: GpuBuffer,
    pub(super) tmp_clas_addrs: GpuBuffer,
    pub(super) tmp_blas_addrs: GpuBuffer,
    pub(super) deformed_verts: GpuBuffer,
    pub(super) clas_implicit: GpuBuffer,
    pub(super) clas_implicit_bytes: u64,
    pub(super) blas_implicit: GpuBuffer,
    pub(super) blas_implicit_bytes: u64,
    pub(super) scratch: GpuBuffer,
    pub(super) scratch_bytes: u64,
}

fn compute_slot_build_sizes(
    d: &VulkanDevice,
    cap_poses: usize,
    cap_clusters: usize,
    cap_verts: usize,
    scratch_alignment: u64,
) -> (u64, u64, u64) {
    let inst_sizes = inst_cluster_limits(cap_clusters as u32, cap_verts as u32).build_sizes(d);
    let blas_sizes = deform_blas_limits(
        cap_poses as u32,
        cap_clusters.min(4_096) as u32,
        cap_clusters as u32,
    )
    .build_sizes(d);
    let clas_implicit_bytes = inst_sizes.acceleration_structure_size.max(65_536);
    let blas_implicit_bytes = blas_sizes.acceleration_structure_size.max(65_536);
    let scratch_bytes = inst_sizes
        .build_scratch_size
        .max(blas_sizes.build_scratch_size)
        .max(scratch_alignment);
    (clas_implicit_bytes, blas_implicit_bytes, scratch_bytes)
}

impl DeformedSlotBuffers {
    pub(super) fn new(
        d: &Arc<VulkanDevice>,
        cap_poses: usize,
        cap_clusters: usize,
        cap_verts: usize,
    ) -> Result<Self> {
        let ext = d.mega_device().context("NV CLAS unavailable")?;
        let cp = cap_poses.clamp(64, MAX_DEFORMED_POSES);
        let cc = cap_clusters.clamp(2_048, MAX_DEFORMED_CLUSTERS);
        let cv = cap_verts.clamp(65_536, MAX_DEFORMED_VERTS);

        let (clas_implicit_bytes, blas_implicit_bytes, scratch_bytes) =
            compute_slot_build_sizes(d, cp, cc, cv, ext.scratch_alignment);

        let gpu_buf = |name: &str, bytes: u64, usage: BufferUsage, loc: MemoryLocation| {
            GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                name,
                bytes,
                usage,
                loc,
            )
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
            (cc * INSTANTIATE_CLUSTER_INFO_BYTES) as u64,
            rw_as,
            MemoryLocation::GpuOnly,
        )?;
        let blas_infos = gpu_buf(
            "DeformBlasInfos",
            (cp * CLUSTERS_BOTTOM_LEVEL_INFO_BYTES) as u64,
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
            BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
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
        let slot_desc = gpu_buf(
            "DeformSlotDesc",
            size_of::<DeformSlotDesc>() as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        let mut out = Self {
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
        };
        out.write_slot_desc()?;
        Ok(out)
    }

    fn write_slot_desc(&mut self) -> Result<()> {
        let desc = DeformSlotDesc {
            pose_headers_bda: self.pose_headers.device_address,
            deform_blas_table_bda: self.deform_blas_table.device_address,
            tasks_bda: self.tasks.device_address,
            cluster_meta_bda: self.cluster_meta.device_address,
            inst_infos_bda: self.inst_infos.device_address,
            blas_infos_bda: self.blas_infos.device_address,
            blas_slots_bda: self.blas_slots.device_address,
            tmp_clas_addrs_bda: self.tmp_clas_addrs.device_address,
            deformed_verts_bda: self.deformed_verts.device_address,
            counters_bda: self.counters.device_address,
            max_inst_clusters: self.cap_clusters as u32,
            max_deformed_verts: self.cap_verts as u32,
            max_poses: self.cap_poses as u32,
            _pad0: 0,
        };
        self.slot_desc.write_mapped(0, bytemuck::bytes_of(&desc))
    }

    pub(super) fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> Result<()> {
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
