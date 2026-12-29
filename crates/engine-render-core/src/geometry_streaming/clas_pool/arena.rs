//! Compacted NV CLAS / Template arena slabs, scratch buffers, and deferred slab retirement.

use super::{
    MAX_CLAS_BATCH, MAX_IDX_BYTES_PER_CLUSTER, MAX_MESHLET_TRIS_U32, MAX_MESHLET_VERTS_U32,
    MAX_TPL_BATCH,
};
use anyhow::{Context, Result};
use engine_rhi::{BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
    mega::{
        ClusterBuildLimits, ClusterOp, ClusterOpMode, ClusterType, MoveObjectsInfo, Template,
        TriangleClusterInfo,
    },
};
use std::collections::HashMap;
use std::sync::Arc;

pub(super) struct ClasSlab {
    pub(super) id: u32,
    pub(super) storage: GpuBuffer,
    pub(super) base_bda: u64,
    pub(super) capacity_blocks: u32,
    pub(super) cursor_gpu: GpuBuffer,
    pub(super) cursor_readback: [GpuBuffer; MAX_FRAMES_IN_FLIGHT],
    confirmed_blocks: u32,
    pub(super) in_flight_upper_blocks: [u32; MAX_FRAMES_IN_FLIGHT],
    pub(super) live_refs: u32,
    pub(super) needs_init: bool,
}

impl ClasSlab {
    fn new(
        d: &Arc<VulkanDevice>,
        id: u32,
        align: u64,
        min_bytes: u64,
        first_bytes: u64,
        next_bytes: u64,
        tag: &str,
    ) -> Result<Self> {
        let base_size = if id == 0 { first_bytes } else { next_bytes };
        let slab_bytes = base_size.max(min_bytes.next_power_of_two());
        let storage = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("{tag}Slab_{id}"),
            slab_bytes + align,
            BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let base_bda = storage.device_address.next_multiple_of(align);
        let capacity_blocks = (slab_bytes / align) as u32;
        let cursor_gpu = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("{tag}Cursor_{id}"),
            16,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let mut cursor_readback = Vec::with_capacity(MAX_FRAMES_IN_FLIGHT);
        for slot in 0..MAX_FRAMES_IN_FLIGHT {
            let mut rb = GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::Readback,
                &format!("{tag}CursorRb_{id}_{slot}"),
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
            live_refs: 0,
            needs_init: true,
        })
    }

    fn poll_completed_slot(&mut self, frame_slot: usize) {
        let s = frame_slot % MAX_FRAMES_IN_FLIGHT;
        if let Ok(bytes) = self.cursor_readback[s].read_mapped()
            && bytes.len() >= 4
        {
            let v = u32::from_le_bytes(bytes[..4].try_into().unwrap());
            self.confirmed_blocks = self.confirmed_blocks.max(v);
        }
        self.in_flight_upper_blocks[s] = 0;
    }

    fn conservative_used_blocks(&self) -> u32 {
        let inflight: u32 = self.in_flight_upper_blocks.iter().copied().sum();
        self.confirmed_blocks.saturating_add(inflight)
    }

    fn has_room(&self, upper_blocks: u32) -> bool {
        self.conservative_used_blocks().saturating_add(upper_blocks) <= self.capacity_blocks
    }
}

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
        let max_batch = if is_template {
            MAX_TPL_BATCH
        } else {
            MAX_CLAS_BATCH
        };
        let cap = capacity.clamp(128, max_batch);
        let (op, ctype, info_stride, align, tag) = if is_template {
            (
                ClusterOp::BuildTriangleClusterTemplate,
                ClusterType::TriangleClusterTemplate,
                size_of::<Template>(),
                ext.template_alignment,
                "Tpl",
            )
        } else {
            (
                ClusterOp::BuildTriangleCluster,
                ClusterType::TriangleCluster,
                size_of::<TriangleClusterInfo>(),
                ext.cluster_alignment,
                "Clas",
            )
        };
        let build_limits = ClusterBuildLimits::triangle_clusters(
            op,
            ClusterOpMode::ImplicitDestinations,
            cap as u32,
            [MAX_MESHLET_TRIS_U32, MAX_MESHLET_VERTS_U32],
            [
                cap as u32 * MAX_MESHLET_TRIS_U32,
                cap as u32 * MAX_MESHLET_VERTS_U32,
            ],
            false,
        );
        let build_sizes = build_limits.build_sizes(d);
        let move_limits = ClusterBuildLimits::move_objects(
            ctype,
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
            infos: gpu_buf(&format!("{tag}Infos"), (cap * info_stride) as u64, rw_as)?,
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
                (cap * size_of::<MoveObjectsInfo>()) as u64,
                rw_as,
            )?,
            move_dsts: gpu_buf(&format!("{tag}MoveDsts"), (cap * 8) as u64, rw_as)?,
            implicit_tmp: gpu_buf(
                &format!("{tag}ImplicitTmp"),
                implicit_bytes + align,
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
pub(super) struct CompactArena {
    pub(super) slabs: Vec<ClasSlab>,
    active_slab: Option<usize>,
    next_slab_id: u32,
    pub(super) slot_slabs: HashMap<(bool, u32), Vec<u32>>,
    pub(super) scratch: Option<ScratchBuffers>,
}

impl CompactArena {
    pub(super) fn poll_completed(&mut self, frame_slot: usize) {
        for slab in &mut self.slabs {
            slab.poll_completed_slot(frame_slot);
        }
    }

    pub(super) fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> Result<()> {
        for s in &self.slabs {
            frame.audit_buffer(s.storage.handle, site, false)?;
            frame.audit_buffer(s.cursor_gpu.handle, site, false)?;
            for rb in &s.cursor_readback {
                frame.audit_buffer(rb.handle, site, false)?;
            }
        }
        if let Some(sc) = &self.scratch {
            sc.declare(frame, site)?;
        }
        Ok(())
    }

    pub(super) fn on_evict(&mut self, key: (bool, u32)) {
        if let Some(touched_slabs) = self.slot_slabs.remove(&key) {
            for slab_id in touched_slabs {
                if let Some(slab) = self.slabs.iter_mut().find(|s| s.id == slab_id) {
                    slab.live_refs = slab.live_refs.saturating_sub(1);
                }
            }
        }
    }

    pub(super) fn ensure_slab(
        &mut self,
        d: &Arc<VulkanDevice>,
        align: u64,
        upper_blocks: u32,
        first_bytes: u64,
        next_bytes: u64,
        tag: &str,
    ) -> Result<usize> {
        if let Some(idx) = self.active_slab
            && self.slabs[idx].has_room(upper_blocks)
        {
            return Ok(idx);
        }
        if let Some((best_idx, _)) = self
            .slabs
            .iter()
            .enumerate()
            .filter(|(_, s)| s.has_room(upper_blocks))
            .min_by_key(|(_, s)| {
                s.capacity_blocks
                    .saturating_sub(s.conservative_used_blocks())
            })
        {
            self.active_slab = Some(best_idx);
            return Ok(best_idx);
        }
        let id = self.next_slab_id;
        self.next_slab_id += 1;
        let min_bytes = u64::from(upper_blocks) * align;
        self.slabs.push(ClasSlab::new(
            d,
            id,
            align,
            min_bytes,
            first_bytes,
            next_bytes,
            tag,
        )?);
        let idx = self.slabs.len() - 1;
        self.active_slab = Some(idx);
        Ok(idx)
    }

    pub(super) fn retire_empty(&mut self, retire: u64, deferred: &DeferredDeletionQueue) {
        let active_id = self.active_slab.map(|i| self.slabs[i].id);
        let mut i = 0;
        while i < self.slabs.len() {
            if self.slabs[i].live_refs == 0 && Some(self.slabs[i].id) != active_id {
                let dead = self.slabs.swap_remove(i);
                deferred.push(retire, dead);
                if let Some(aid) = active_id {
                    self.active_slab = self.slabs.iter().position(|s| s.id == aid);
                }
            } else {
                i += 1;
            }
        }
    }
}
