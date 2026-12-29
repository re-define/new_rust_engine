//! Lazy GPU Runtime Virtual Texture (RVT) physical tile pools, page table SSBOs,
//! shared `136×136` top-down orthographic scratch MRT, and per-frame bake scheduling.
//!
//! Zero-overhead when unused: allocates 0 bytes of VRAM and records 0 RDG passes on scenes
//! that do not register an `RvtWorld` resource.

mod resources;

pub use resources::RvtScratchTargets;

use super::rvt::{GpuRvtVolumeTable, RvtBakeJob, RvtFramePacket, RvtPageKey, RvtStats};
use crate::layout::rvt::{FEEDBACK_SLOT_BASE, MAX_STAMPS, MAX_VOLUMES};
use crate::{
    GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgImageAccess, RdgImageId, RdgUsage,
    RenderImageResource,
};
use anyhow::Result;
use engine_rhi::{BufferHandle, ImageLayout, IndexType, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, StagingCopyCmd, StagingRingBuffer,
    VulkanDevice,
};
use resources::RvtGpuVolume;
use std::sync::Arc;

/// Traditional indexed mesh instance tagged with `MaterialFlags::RVT_WRITER` to be rasterized
/// top-down orthographically into baked RVT physical tiles.
#[derive(Clone, Copy, Debug)]
pub struct RvtWriterDraw {
    pub instance_slot: u32,
    pub index_buffer: BufferHandle,
    pub index_type: IndexType,
    pub index_count: u32,
    pub world_center_xz: [f64; 2],
    pub world_radius: f32,
}

/// One scheduled GPU RVT tile bake consumed by `render-material`'s `RvtBakeStage`.
#[derive(Clone, Copy, Debug)]
pub struct RvtScheduledBake {
    pub volume_idx: usize,
    pub job: RvtBakeJob,
    pub height_bounds_y: [f32; 2],
    pub color_storage_slot: u32,
    pub normal_storage_slot: u32,
    pub height_storage_slot: u32,
    pub stamps_bda: u64,
    pub stamp_count: u32,
}

/// Frame inputs for [`RvtGpuRuntime::tick_and_upload`].
pub(crate) struct RvtTickInput<'a> {
    pub device: &'a Arc<VulkanDevice>,
    pub bindless: &'a BindlessHeap,
    pub deletions: &'a DeferredDeletionQueue,
    pub packet: &'a RvtFramePacket,
    pub feedback_requests: &'a [(u32, u32)],
    pub surface_edits: u32,
    pub svt_tiles_uploaded: u32,
    pub frame_id: u64,
    pub staging: &'a mut StagingRingBuffer,
    pub cur_tl: u64,
    pub completed_tl: u64,
    pub rvt_stamps_buf: &'a mut GpuBuffer,
    pub rvt_table_buf: &'a mut GpuBuffer,
    pub copies: &'a mut Vec<StagingCopyCmd>,
}

/// GPU Runtime Virtual Texture manager owned by `GpuSceneCache`.
/// Lazily allocates physical tile atlases and scratch MRTs only when a scene registers RVT volumes.
#[derive(Default)]
pub struct RvtGpuRuntime {
    volumes: Vec<RvtGpuVolume>,
    scratch: Option<RvtScratchTargets>,
    pending_bakes: Vec<RvtScheduledBake>,
    writers: Vec<RvtWriterDraw>,
    active_stamp_count: u32,
}

impl RvtGpuRuntime {
    #[inline]
    pub fn volume_count(&self) -> u32 {
        self.volumes.len() as u32
    }

    #[inline]
    pub fn has_pending_bakes(&self) -> bool {
        !self.pending_bakes.is_empty() && self.scratch.is_some()
    }

    #[inline]
    pub fn pending_bakes(&self) -> &[RvtScheduledBake] {
        &self.pending_bakes
    }

    #[inline]
    pub fn scratch(&self) -> Option<&RvtScratchTargets> {
        self.scratch.as_ref()
    }

    #[inline]
    pub fn writers(&self) -> &[RvtWriterDraw] {
        &self.writers
    }

    pub(crate) fn set_writers(&mut self, writers: Vec<RvtWriterDraw>) {
        self.writers = writers;
    }

    /// Aggregate stats across all active RVT volumes for telemetry & testing.
    pub fn aggregate_stats(&self) -> RvtStats {
        let mut out = RvtStats::default();
        for v in &self.volumes {
            let s = v.cpu.stats();
            out.physical_capacity += s.physical_capacity;
            out.pages_resident += s.pages_resident;
            out.pages_dirty_pending += s.pages_dirty_pending;
            out.pages_baked_this_frame += s.pages_baked_this_frame;
            out.pages_evicted_this_frame += s.pages_evicted_this_frame;
            out.dirty_invalidations_total += s.dirty_invalidations_total;
        }
        out
    }

    fn track_gpu_image(
        rdg: &mut GpuSystemGraph,
        img: &GpuImage,
        sampled_slot: u32,
        storage_slot: u32,
        initial_layout: ImageLayout,
    ) -> RdgImageId {
        rdg.track_image(
            RenderImageResource {
                image: img.handle,
                view: img.view,
                format: img.format,
                aspect: img.aspect,
                extent: img.extent,
                mip_levels: img.mip_levels,
                array_layers: 1,
                sampled_slot,
                storage_slot,
            },
            initial_layout,
        )
    }

    /// Track all persistent physical atlas images of volume `vol_idx` for RDG Compute write during `RvtFinalizeTile`.
    pub fn track_volume_write_images(
        &self,
        vol_idx: usize,
        rdg: &mut GpuSystemGraph,
        images: &mut Vec<RdgImageAccess>,
    ) {
        let Some(vol) = self.volumes.get(vol_idx) else {
            return;
        };
        for (img, s_slot, u_slot) in vol.atlases().into_iter().flatten() {
            let id =
                Self::track_gpu_image(rdg, img, s_slot, u_slot, ImageLayout::ShaderReadOnlyOptimal);
            images.push(RdgImageAccess::all(id, RdgUsage::ComputeStorageWrite));
            rdg.mark_external_output_with_usage(id, RdgUsage::ShaderSampledRead);
        }
    }

    /// Track the `136×136` scratch MRT images in RDG for `RvtRasterTile` & `RvtFinalizeTile`.
    pub fn track_scratch_images(&self, rdg: &mut GpuSystemGraph) -> Option<[RdgImageId; 4]> {
        let s = self.scratch.as_ref()?;
        let c = Self::track_gpu_image(
            rdg,
            &s.color,
            s.color_sampled_slot,
            u32::MAX,
            ImageLayout::Undefined,
        );
        let n = Self::track_gpu_image(
            rdg,
            &s.normal_rough,
            s.normal_sampled_slot,
            u32::MAX,
            ImageLayout::Undefined,
        );
        let h = Self::track_gpu_image(
            rdg,
            &s.height,
            s.height_sampled_slot,
            u32::MAX,
            ImageLayout::Undefined,
        );
        let d = Self::track_gpu_image(rdg, &s.depth, u32::MAX, u32::MAX, ImageLayout::Undefined);
        Some([c, n, h, d])
    }

    /// Track all active RVT physical atlases & page tables for read-only shader sampling
    /// in `HardwareRaster` (`geometry_vis`) and `MaterialShadeBin_*` (`material_resolve`).
    pub fn track_read_accesses(
        &self,
        rdg: &mut GpuSystemGraph,
        rvt_table_handle: BufferHandle,
        images: &mut Vec<RdgImageAccess>,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
        buf_usage: RdgBufferUsage,
    ) {
        if self.volumes.is_empty() {
            return;
        }
        buffers.push((rdg.track_buffer(rvt_table_handle), buf_usage));
        for vol in &self.volumes {
            buffers.push((rdg.track_buffer(vol.page_table_buf.handle), buf_usage));
            for (img, s_slot, u_slot) in vol.atlases().into_iter().flatten() {
                let id = Self::track_gpu_image(
                    rdg,
                    img,
                    s_slot,
                    u_slot,
                    ImageLayout::ShaderReadOnlyOptimal,
                );
                images.push(RdgImageAccess::all(id, RdgUsage::ShaderSampledRead));
            }
        }
    }

    /// Declare all active RVT persistent GPU buffers & bindless atlas slots for `--validate-resources`.
    /// (Transient `RvtScratchTargets` are imported & validated automatically by `RvtBakeStage` via
    /// `rdg.track_image` only on frames with pending tile bakes.)
    pub(crate) fn declare_resources(&self, frame: &mut dyn ResourceAuditFrame) -> Result<()> {
        if self.volumes.is_empty() {
            return Ok(());
        }
        let site = ResourceSiteDesc::new("RvtBake", "RVT physical cache & page tables", "Graphics");
        for vol in &self.volumes {
            frame.audit_buffer(vol.page_table_buf.handle, site, false)?;
            for (img, s_slot, u_slot) in vol.atlases().into_iter().flatten() {
                frame.import_image(img.handle, img.view, None);
                frame.image_slot(img.handle, 0, s_slot);
                frame.image_slot(img.handle, 1, u_slot);
                frame.audit_sampled_slot(s_slot, site)?;
            }
        }
        Ok(())
    }

    /// Synchronize scene RVT volumes, consume retired GPU feedback keys (`vt_id >= FEEDBACK_SLOT_BASE`),
    /// process dirty rects & preloads, schedule budgeted GPU tile bakes, stage page table updates,
    /// and populate `rvt_stamps_buf` + `rvt_table_buf` for the current frame slot.
    pub(crate) fn tick_and_upload(&mut self, input: RvtTickInput<'_>) -> Result<()> {
        self.pending_bakes.clear();

        if input.packet.volumes.is_empty() {
            self.retire_all(input.bindless, input.deletions, input.cur_tl);
            let empty = GpuRvtVolumeTable::default();
            input
                .rvt_table_buf
                .write_mapped(0, bytemuck::bytes_of(&empty))?;
            return Ok(());
        }

        self.reconcile_volumes(
            input.device,
            input.bindless,
            input.deletions,
            input.packet,
            input.surface_edits,
            input.cur_tl,
        )?;

        let stamp_count = input.packet.stamps.len().min(MAX_STAMPS as usize);
        self.active_stamp_count = stamp_count as u32;
        if stamp_count > 0 {
            input
                .rvt_stamps_buf
                .write_mapped(0, bytemuck::cast_slice(&input.packet.stamps[..stamp_count]))?;
        }
        let stamps_bda = input.rvt_stamps_buf.device_address;

        self.ingest_feedback_and_invalidations(
            input.packet,
            input.feedback_requests,
            input.surface_edits,
            input.svt_tiles_uploaded,
            input.frame_id,
        );

        let table = self.schedule_bakes_and_stage_tables(
            stamps_bda,
            input.frame_id,
            input.staging,
            input.cur_tl,
            input.completed_tl,
            input.copies,
        )?;
        input
            .rvt_table_buf
            .write_mapped(0, bytemuck::bytes_of(&table))
    }

    fn retire_all(
        &mut self,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
    ) {
        for old in self.volumes.drain(..) {
            old.retire_slots(bindless, retire_tl);
            deletions.push(retire_tl, old);
        }
        if let Some(old_scratch) = self.scratch.take() {
            old_scratch.retire_slots(bindless, retire_tl);
            deletions.push(retire_tl, old_scratch);
        }
    }

    fn reconcile_volumes(
        &mut self,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        packet: &RvtFramePacket,
        surface_edits: u32,
        cur_tl: u64,
    ) -> Result<()> {
        if self.scratch.is_none() {
            self.scratch = Some(RvtScratchTargets::new(device, bindless)?);
        }
        let need_rebuild = self.volumes.len() != packet.volumes.len()
            || self
                .volumes
                .iter()
                .zip(&packet.volumes)
                .any(|(cur, desc)| cur.desc != *desc);
        if need_rebuild {
            for old in self.volumes.drain(..) {
                old.retire_slots(bindless, cur_tl);
                deletions.push(cur_tl, old);
            }
            for (idx, desc) in packet.volumes.iter().take(MAX_VOLUMES as usize).enumerate() {
                let mut vol = RvtGpuVolume::new(idx as u16, desc.clone(), device, bindless)?;
                vol.last_surface_edits = surface_edits;
                self.volumes.push(vol);
            }
        }
        Ok(())
    }

    fn ingest_feedback_and_invalidations(
        &mut self,
        packet: &RvtFramePacket,
        feedback_requests: &[(u32, u32)],
        surface_edits: u32,
        svt_tiles_uploaded: u32,
        frame_id: u64,
    ) {
        // Route unified GPU VT feedback keys with `vt_id >= RVT_FEEDBACK_SLOT_BASE`.
        for &(raw_key, weight) in feedback_requests {
            if let Some((vt_id, mip, tx, ty)) = super::unpack_svt_tile_key(raw_key)
                && vt_id >= FEEDBACK_SLOT_BASE
            {
                let vol_idx = (vt_id - FEEDBACK_SLOT_BASE) as usize;
                if let Some(vol) = self.volumes.get_mut(vol_idx) {
                    vol.cpu.request_page(
                        RvtPageKey::new(vol_idx as u16, mip as u8, tx as u16, ty as u16),
                        weight,
                        frame_id,
                    );
                }
            }
        }

        // Apply full invalidations, surface-edit refreshes, SVT-streaming warm-up refreshes,
        // world-space dirty rects, and proactive camera/actor preload requests.
        for &vol_id in &packet.full_invalidations {
            if let Some(vol) = self.volumes.get_mut(vol_id.0 as usize) {
                vol.cpu.invalidate_all(frame_id);
            }
        }
        for vol in &mut self.volumes {
            if vol.last_surface_edits != surface_edits {
                vol.last_surface_edits = surface_edits;
                vol.cpu.invalidate_all(frame_id);
            }
            if svt_tiles_uploaded > 0 && vol.desc.material_type.has_surface() {
                vol.pending_svt_refresh_frames = 3;
            } else if vol.pending_svt_refresh_frames > 0 {
                vol.pending_svt_refresh_frames -= 1;
                if vol.pending_svt_refresh_frames == 0 {
                    // Underlying SVT terrain textures finished streaming a burst -> refresh RVT tiles once!
                    vol.cpu.invalidate_all(frame_id);
                }
            }
        }
        for &(vol_id, rect) in &packet.dirty_rects {
            if let Some(vol) = self.volumes.get_mut(vol_id.0 as usize) {
                vol.cpu.invalidate_world_rect(rect, frame_id);
            }
        }
        for preload in &packet.preloads {
            if let Some(vol) = self.volumes.get_mut(preload.volume.0 as usize) {
                vol.cpu.request_preload(
                    preload.center_xz,
                    preload.radius_m,
                    preload.min_mip,
                    frame_id,
                );
            }
        }
    }

    fn schedule_bakes_and_stage_tables(
        &mut self,
        stamps_bda: u64,
        frame_id: u64,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        completed_tl: u64,
        copies: &mut Vec<StagingCopyCmd>,
    ) -> Result<GpuRvtVolumeTable> {
        let mut table = GpuRvtVolumeTable {
            volume_count: self.volumes.len() as u32,
            ..Default::default()
        };
        for (idx, vol) in self.volumes.iter_mut().enumerate() {
            let jobs = vol.cpu.begin_frame_bakes(frame_id, completed_tl);
            for job in jobs {
                self.pending_bakes.push(RvtScheduledBake {
                    volume_idx: idx,
                    job,
                    height_bounds_y: vol.desc.height_bounds_y,
                    color_storage_slot: vol.color_storage_slot,
                    normal_storage_slot: vol.normal_storage_slot,
                    height_storage_slot: vol.height_storage_slot,
                    stamps_bda,
                    stamp_count: self.active_stamp_count,
                });
            }
            if vol.cpu.take_page_table_dirty() {
                let bytes = bytemuck::cast_slice(vol.cpu.page_table_slice());
                if let Some(alloc) = staging.allocate_and_write(bytes, 16)? {
                    copies.push(StagingCopyCmd {
                        src_buffer: alloc.buffer,
                        src_offset: alloc.offset,
                        dst_buffer: vol.page_table_buf.handle,
                        dst_offset: 0,
                        size: alloc.size,
                    });
                    staging.mark_submitted(cur_tl);
                } else {
                    // Staging ring saturated this frame: keep dirty so next frame retries upload.
                    vol.cpu.mark_page_table_dirty();
                }
            }
            if table.active_surface_vol == u32::MAX && vol.desc.material_type.has_surface() {
                table.active_surface_vol = idx as u32;
            }
            if table.active_height_vol == u32::MAX && vol.desc.material_type.has_height() {
                table.active_height_vol = idx as u32;
            }
            table.volumes[idx] = vol.gpu_descriptor(idx, stamps_bda, self.active_stamp_count);
        }
        Ok(table)
    }
}
