//! Persistent GPU-only TLAS/binding buffers, per-flight upload staging buffers, and RDG audit helpers.

use super::{BINDINGS_TOTAL_BYTES, MAX_RAY_INSTANCES};
use crate::GpuSystemGraph;
use anyhow::Result;
use engine_rhi::{BufferHandle, BufferUsage, ResourceSiteDesc};
use engine_rhi_vulkan::{
    GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation, VulkanDevice, mega::RayInstance,
};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct SlotUpload {
    pub(super) patches: Option<GpuBuffer>,
    pub(super) clears: Option<GpuBuffer>,
    pub(super) motion: Option<GpuBuffer>,
    pub(super) ptlas_writes: Option<GpuBuffer>,
    pub(super) ptlas_updates: Option<GpuBuffer>,
    pub(super) ptlas_cmds: Option<GpuBuffer>,
    pub(super) ptlas_dirty_static: Option<GpuBuffer>,
    pub(super) ptlas_update_slots: Option<GpuBuffer>,
}

pub(super) struct RayGpuBuffers {
    pub(super) tlas: GpuBuffer,
    pub(super) bindings: GpuBuffer,
    compact_tlas: Option<GpuBuffer>,
    pub(super) uploads: [SlotUpload; MAX_FRAMES_IN_FLIGHT],
}

impl RayGpuBuffers {
    pub(super) fn new(d: &Arc<VulkanDevice>) -> Result<Self> {
        let tlas_bytes = (MAX_RAY_INSTANCES * std::mem::size_of::<RayInstance>()) as u64;
        let tlas = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "PersistentRayTlas_GpuOnly",
            tlas_bytes,
            BufferUsage::STORAGE_BUFFER
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
                | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let bindings = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "PersistentRayBindings_GpuOnly",
            BINDINGS_TOTAL_BYTES,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        // Initialize all persistent `tlas` slots to zero (`blas == 0` -> hardware-skipped) once.
        d.immediate_submit(|enc| {
            enc.fill_buffer(tlas.handle, 0, tlas_bytes, 0);
            enc.fill_buffer(bindings.handle, 0, 16, 0);
        })?;
        Ok(Self {
            tlas,
            bindings,
            compact_tlas: None,
            uploads: Default::default(),
        })
    }

    pub(super) fn ensure_compact_tlas(&mut self, d: &Arc<VulkanDevice>) -> Result<&GpuBuffer> {
        if self.compact_tlas.is_none() {
            let tlas_bytes = (MAX_RAY_INSTANCES * std::mem::size_of::<RayInstance>()) as u64;
            self.compact_tlas = Some(GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                "CompactRayTlas_GpuOnly",
                tlas_bytes,
                BufferUsage::STORAGE_BUFFER
                    | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
                MemoryLocation::GpuOnly,
            )?);
        }
        Ok(self.compact_tlas.as_ref().unwrap())
    }
}

pub(super) fn ensure_upload_buffer<'a>(
    slot: &'a mut Option<GpuBuffer>,
    d: &Arc<VulkanDevice>,
    name: &str,
    need: u64,
    min_bytes: u64,
    usage: BufferUsage,
    location: MemoryLocation,
) -> Result<&'a mut GpuBuffer> {
    if slot.as_ref().is_none_or(|b| b.size < need) {
        *slot = Some(GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            name,
            need.max(min_bytes).next_power_of_two(),
            usage,
            location,
        )?);
    }
    Ok(slot.as_mut().unwrap())
}

pub(super) fn audit_pool_buffers(
    rdg: &mut GpuSystemGraph,
    gpu: &RayGpuBuffers,
    upload: &SlotUpload,
    extra_rw: &[BufferHandle],
    extra_ro: &[BufferHandle],
) -> Result<()> {
    let Some(frame) = rdg.resources_mut() else {
        return Ok(());
    };
    let site = ResourceSiteDesc::new("RayScene", "PersistentRayPool", "Graphics");
    frame.audit_buffer(gpu.tlas.handle, site, true)?;
    frame.audit_buffer(gpu.bindings.handle, site, true)?;
    for &h in extra_rw {
        frame.audit_buffer(h, site, true)?;
    }
    for b in [&upload.patches, &upload.clears, &upload.motion]
        .into_iter()
        .flatten()
    {
        frame.audit_buffer(b.handle, site, false)?;
    }
    for &h in extra_ro {
        frame.audit_buffer(h, site, false)?;
    }
    Ok(())
}
