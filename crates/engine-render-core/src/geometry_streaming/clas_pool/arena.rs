//! Page ownership and build scratch for triangle clusters and templates.
use super::{ClasKindSpec, MAX_IDX_BYTES_PER_CLUSTER, triangle_cluster_limits};
use crate::acceleration_slabs::SlabPool;
use anyhow::{Context, Result};
use engine_rhi::{BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice,
    mega::{ClusterBuildLimits, MOVE_OBJECTS_INFO_BYTES},
};
use std::collections::HashMap;
use std::sync::Arc;

pub(super) struct ScratchBuffers {
    pub(super) capacity: usize,
    pub(super) counters: GpuBuffer,
    pub(super) infos: GpuBuffer,
    pub(super) target_slots: GpuBuffer,
    pub(super) scratch_indices: GpuBuffer,
    pub(super) tmp_addrs: GpuBuffer,
    pub(super) tmp_sizes: GpuBuffer,
    pub(super) move_srcs: GpuBuffer,
    pub(super) move_dsts: GpuBuffer,
    pub(super) implicit_tmp: GpuBuffer,
    pub(super) implicit_bytes: u64,
    pub(super) build_scratch: GpuBuffer,
    pub(super) build_scratch_bytes: u64,
}

impl ScratchBuffers {
    pub(super) fn new(d: &Arc<VulkanDevice>, capacity: usize, is_template: bool) -> Result<Self> {
        let ext = d.mega_device().context("NV CLAS unavailable")?;
        let spec = ClasKindSpec::new(is_template, ext.cluster_alignment, ext.template_alignment);
        let cap = capacity.clamp(128, spec.max_batch);
        let tag = spec.tag;
        let build_limits = triangle_cluster_limits(spec.op, cap as u32);
        let build_sizes = build_limits.build_sizes(d);
        let move_limits = ClusterBuildLimits::move_objects(
            spec.ctype,
            cap as u32,
            build_sizes.acceleration_structure_size,
            true,
        );
        let move_sizes = move_limits.build_sizes(d);
        let implicit_bytes = build_sizes.acceleration_structure_size.max(65_536);
        let build_scratch_bytes = build_sizes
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
            counters: gpu_buf(
                &format!("{tag}Counters"),
                16,
                rw_as | BufferUsage::TRANSFER_DST,
            )?,
            infos: gpu_buf(
                &format!("{tag}Infos"),
                (cap * spec.info_stride) as u64,
                rw_as,
            )?,
            target_slots: gpu_buf(
                &format!("{tag}TargetSlots"),
                (cap * 4) as u64,
                BufferUsage::STORAGE_BUFFER,
            )?,
            scratch_indices: gpu_buf(
                &format!("{tag}ScratchIdx"),
                (cap as u64) * MAX_IDX_BYTES_PER_CLUSTER,
                rw_as,
            )?,
            tmp_addrs: gpu_buf(&format!("{tag}TmpAddrs"), (cap * 8) as u64, rw_as)?,
            tmp_sizes: gpu_buf(&format!("{tag}TmpSizes"), (cap * 4) as u64, rw_as)?,
            move_srcs: gpu_buf(
                &format!("{tag}MoveSrcs"),
                (cap * MOVE_OBJECTS_INFO_BYTES) as u64,
                rw_as,
            )?,
            move_dsts: gpu_buf(&format!("{tag}MoveDsts"), (cap * 8) as u64, rw_as)?,
            implicit_tmp: gpu_buf(
                &format!("{tag}ImplicitTmp"),
                implicit_bytes + spec.align,
                BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            )?,
            implicit_bytes,
            build_scratch: gpu_buf(
                &format!("{tag}BuildScratch"),
                build_scratch_bytes + ext.scratch_alignment,
                BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            )?,
            build_scratch_bytes,
        })
    }

    fn declare(&self, frame: &mut dyn ResourceAuditFrame, site: ResourceSiteDesc) -> Result<()> {
        for b in [
            &self.counters,
            &self.infos,
            &self.target_slots,
            &self.scratch_indices,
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

#[derive(Default)]
pub(in crate::geometry_streaming) struct CompactArena {
    pub(super) pool: SlabPool,
    pub(super) slot_slabs: HashMap<(bool, u32), Vec<u32>>,
    pub(super) scratch: Option<ScratchBuffers>,
}

impl CompactArena {
    pub(super) fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> Result<()> {
        self.pool.declare(frame, site)?;
        if let Some(sc) = &self.scratch {
            sc.declare(frame, site)?;
        }
        Ok(())
    }

    pub(super) fn on_evict(&mut self, key: (bool, u32)) {
        if let Some(touched_slabs) = self.slot_slabs.remove(&key) {
            for slab_id in touched_slabs {
                self.pool.release(slab_id);
            }
        }
    }
}
