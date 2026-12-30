//! Compacted Cluster-BLAS arena slabs and transient build scratch buffers.

use super::{
    BLAS_FIRST_SLAB_BYTES, BLAS_SLAB_BYTES, MAX_BLAS_BATCH, MAX_CLUSTER_REFS_PER_BATCH,
    MAX_CLUSTERS_PER_SINGLE_BLAS,
};
use anyhow::{Context, Result};
use engine_rhi::{BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation, VulkanDevice,
    mega::{
        CLUSTERS_BOTTOM_LEVEL_INFO_BYTES, ClusterBuildLimits, ClusterOpMode, ClusterType,
        MOVE_OBJECTS_INFO_BYTES,
    },
};
use std::sync::Arc;

pub(super) struct BlasSlab {
    pub(super) id: u32,
    pub(super) storage: GpuBuffer,
    pub(super) base_bda: u64,
    pub(super) capacity_blocks: u32,
    pub(super) cursor_gpu: GpuBuffer,
    pub(super) cursor_readback: [GpuBuffer; MAX_FRAMES_IN_FLIGHT],
    confirmed_blocks: u32,
    pub(super) in_flight_upper_blocks: [u32; MAX_FRAMES_IN_FLIGHT],
    pub(super) live_slots: u32,
    pub(super) needs_init: bool,
}

impl BlasSlab {
    pub(super) fn new(d: &Arc<VulkanDevice>, id: u32, align: u64, min_bytes: u64) -> Result<Self> {
        let base_size = if id == 0 {
            BLAS_FIRST_SLAB_BYTES
        } else {
            BLAS_SLAB_BYTES
        };
        let slab_bytes = base_size.max(min_bytes.next_power_of_two());
        let storage = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("BlasArenaSlab_{id}"),
            slab_bytes + align,
            BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let base_bda = storage.device_address.next_multiple_of(align);
        let capacity_blocks = (slab_bytes / align) as u32;
        let cursor_gpu = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("BlasSlabCursor_{id}"),
            16,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let mut cursor_readback = Vec::with_capacity(MAX_FRAMES_IN_FLIGHT);
        for slot in 0..MAX_FRAMES_IN_FLIGHT {
            let mut rb = GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::Readback,
                &format!("BlasSlabCursorRb_{id}_{slot}"),
                16,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuToCpu,
            )?;
            rb.write_mapped(0, &0u32.to_le_bytes())?;
            cursor_readback.push(rb);
        }
        Ok(Self {
            id,
            storage,
            base_bda,
            capacity_blocks,
            cursor_gpu,
            cursor_readback: cursor_readback.try_into().ok().unwrap(),
            confirmed_blocks: 0,
            in_flight_upper_blocks: [0; MAX_FRAMES_IN_FLIGHT],
            live_slots: 0,
            needs_init: true,
        })
    }

    pub(super) fn poll_completed_slot(&mut self, frame_slot: usize) {
        let s = frame_slot % MAX_FRAMES_IN_FLIGHT;
        if let Ok(bytes) = self.cursor_readback[s].read_mapped()
            && bytes.len() >= 4
        {
            let v = u32::from_le_bytes(bytes[..4].try_into().unwrap());
            self.confirmed_blocks = self.confirmed_blocks.max(v);
        }
        self.in_flight_upper_blocks[s] = 0;
    }

    pub(super) fn conservative_used_blocks(&self) -> u32 {
        let inflight: u32 = self.in_flight_upper_blocks.iter().copied().sum();
        self.confirmed_blocks.saturating_add(inflight)
    }

    pub(super) fn has_room(&self, upper_blocks: u32) -> bool {
        self.conservative_used_blocks().saturating_add(upper_blocks) <= self.capacity_blocks
    }
}

pub(super) struct BlasScratch {
    pub(super) capacity: usize,
    pub(super) max_refs: usize,
    pub(super) counters: GpuBuffer,
    pub(super) blas_infos: GpuBuffer,
    pub(super) blas_slots: GpuBuffer,
    pub(super) cluster_refs: GpuBuffer,
    pub(super) tmp_addrs: GpuBuffer,
    pub(super) tmp_sizes: GpuBuffer,
    pub(super) move_srcs: GpuBuffer,
    pub(super) move_dsts: GpuBuffer,
    pub(super) implicit_tmp: GpuBuffer,
    pub(super) implicit_bytes: u64,
    pub(super) build_scratch: GpuBuffer,
    pub(super) build_scratch_bytes: u64,
}

impl BlasScratch {
    pub(super) fn new(d: &Arc<VulkanDevice>, capacity: usize, needed_refs: usize) -> Result<Self> {
        let ext = d.mega_device().context("NV CLAS unavailable")?;
        let cap = capacity.clamp(64, MAX_BLAS_BATCH);
        let max_refs = needed_refs.clamp(4_096, MAX_CLUSTER_REFS_PER_BATCH);
        let blas_limits = ClusterBuildLimits::bottom_level(
            ClusterOpMode::ImplicitDestinations,
            cap as u32,
            MAX_CLUSTERS_PER_SINGLE_BLAS,
            max_refs as u32,
            false,
        );
        let blas_sizes = blas_limits.build_sizes(d);
        let move_limits = ClusterBuildLimits::move_objects(
            ClusterType::ClustersBottomLevel,
            cap as u32,
            blas_sizes.acceleration_structure_size,
            true,
        );
        let move_sizes = move_limits.build_sizes(d);
        let implicit_bytes = blas_sizes.acceleration_structure_size.max(65_536);
        let build_scratch_bytes = blas_sizes
            .build_scratch_size
            .max(move_sizes.build_scratch_size)
            .max(ext.scratch_alignment);

        let gpu_buf = |name: &str, bytes: u64, usage: BufferUsage| {
            GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                name,
                bytes,
                usage,
                MemoryLocation::GpuOnly,
            )
        };
        let rw_as = BufferUsage::STORAGE_BUFFER
            | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
            | BufferUsage::INDIRECT_BUFFER;
        Ok(Self {
            capacity: cap,
            max_refs,
            counters: gpu_buf("DagBlasCounters", 16, rw_as | BufferUsage::TRANSFER_DST)?,
            blas_infos: gpu_buf(
                "DagBlasInfos",
                (cap * CLUSTERS_BOTTOM_LEVEL_INFO_BYTES) as u64,
                rw_as,
            )?,
            blas_slots: gpu_buf(
                "DagBlasSlots",
                (cap * 4) as u64,
                BufferUsage::STORAGE_BUFFER,
            )?,
            cluster_refs: gpu_buf("DagBlasClusterRefs", (max_refs * 8) as u64, rw_as)?,
            tmp_addrs: gpu_buf("DagBlasTmpAddrs", (cap * 8) as u64, rw_as)?,
            tmp_sizes: gpu_buf("DagBlasTmpSizes", (cap * 4) as u64, rw_as)?,
            move_srcs: gpu_buf(
                "DagBlasMoveSrcs",
                (cap * MOVE_OBJECTS_INFO_BYTES) as u64,
                rw_as,
            )?,
            move_dsts: gpu_buf("DagBlasMoveDsts", (cap * 8) as u64, rw_as)?,
            implicit_tmp: gpu_buf(
                "DagBlasImplicitTmp",
                implicit_bytes + ext.blas_alignment,
                BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            )?,
            implicit_bytes,
            build_scratch: gpu_buf(
                "DagBlasScratch",
                build_scratch_bytes + ext.scratch_alignment,
                BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            )?,
            build_scratch_bytes,
        })
    }

    pub(super) fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> Result<()> {
        for b in [
            &self.counters,
            &self.blas_infos,
            &self.blas_slots,
            &self.cluster_refs,
            &self.tmp_addrs,
            &self.tmp_sizes,
            &self.move_srcs,
            &self.move_dsts,
            &self.implicit_tmp,
            &self.build_scratch,
        ] {
            frame.audit_buffer(b.handle, site, true)?;
        }
        Ok(())
    }
}
