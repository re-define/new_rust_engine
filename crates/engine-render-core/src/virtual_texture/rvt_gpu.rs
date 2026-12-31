//! Lazy GPU Runtime Virtual Texture (RVT) physical tile pools, page table SSBOs,
//! shared `8×4` (`1088×544`) batched top-down orthographic scratch MRT, and per-frame bake scheduling.
//!
//! Zero-overhead when unused: allocates 0 bytes of VRAM and records 0 RDG passes on scenes
//! that do not register an `RvtWorld` resource.

mod resources;

pub use resources::RvtScratchTargets;

use super::rvt::{
    GpuRvtStamp, GpuRvtVolumeTable, RvtBakeJob, RvtFramePacket, RvtPageKey, RvtStampKind, RvtStats,
};
use crate::layout::rvt::{FEEDBACK_SLOT_BASE, MAX_STAMPS, MAX_VOLUMES};
use crate::{
    GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgImageAccess, RdgImageId, RdgUsage,
    RenderImageResource,
};
use anyhow::{Result, ensure};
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

/// GPU descriptor for one tile in a batched `cs_rvt_finalize` compute dispatch (`48 B`).
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GpuRvtFinalizeJob {
    pub tile_bounds: [f32; 4], // xy = bordered_min_xz, zw = bordered_span_xz
    pub dst_color_u: u32,
    pub dst_normal_u: u32,
    pub dst_height_u: u32,
    pub phys_origin_x: u32,
    pub phys_origin_y: u32,
    pub scratch_origin_x: u32,
    pub scratch_origin_y: u32,
    pub stamp_count_and_vol: u32, // low 16: stamp_count (0 if culled), high 16: volume_bit
}
const _: () = assert!(size_of::<GpuRvtFinalizeJob>() == 48);

/// One scheduled GPU RVT tile bake consumed by `render-material`'s `RvtBakeStage`.
#[derive(Clone, Copy, Debug)]
pub struct RvtScheduledBake {
    pub volume_idx: usize,
    pub job: RvtBakeJob,
    pub height_bounds_y: [f32; 2],
    pub color_storage_slot: u32,
    pub normal_storage_slot: u32,
    pub height_storage_slot: u32,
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
    pub staging: &'a mut StagingRingBuffer,
    /// Next submission on the same graphics timeline as completed_tl, including after scene switches.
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

    /// Track the `8×4` (`1088×544`) batched scratch MRT images in RDG for `RvtRasterTiles` & `RvtFinalizeTiles`.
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
        if let Some(scratch) = &self.scratch {
            frame.audit_buffer(scratch.finalize_jobs_buf.handle, site, false)?;
        }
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
    pub(crate) fn tick_and_upload(&mut self, mut input: RvtTickInput<'_>) -> Result<()> {
        self.pending_bakes.clear();
        // World tick runs before the RHI reserves the next submission. A failed
        // tick must never rely on that submission to make room for its retry.
        let last_submitted = input.cur_tl.saturating_sub(1);

        if input.packet.volumes.is_empty() {
            self.retire_all(input.bindless, input.deletions, last_submitted);
            let empty = GpuRvtVolumeTable::default();
            input
                .rvt_table_buf
                .write_mapped(0, bytemuck::bytes_of(&empty))?;
            return Ok(());
        }

        let stamp_count = input.packet.stamps.len().min(MAX_STAMPS as usize);
        if stamp_count > 0 {
            input
                .rvt_stamps_buf
                .write_mapped(0, bytemuck::cast_slice(&input.packet.stamps[..stamp_count]))?;
        }

        let scratch_tl = if self.scratch.is_some() {
            last_submitted
        } else {
            0
        };
        let volumes_tl = self.reconcile_volumes(
            input.device,
            input.bindless,
            input.deletions,
            input.packet,
            input.surface_edits,
            last_submitted,
        )?;

        self.ingest_feedback_and_invalidations(
            input.packet,
            input.feedback_requests,
            input.surface_edits,
            input.svt_tiles_uploaded,
            input.cur_tl,
        );

        let prior_copies = input.copies.len();
        self.schedule_bakes_and_stage_tables(&mut input, stamp_count)
            .and_then(|table| {
                input
                    .rvt_table_buf
                    .write_mapped(0, bytemuck::bytes_of(&table))
            })
            .inspect_err(|_| {
                // No submission will consume this partial batch. The CPU page table
                // has already reassigned slots, so restart at pinned roots on retry.
                input.copies.truncate(prior_copies);
                self.retire_set(input.bindless, input.deletions, volumes_tl, scratch_tl);
                input.deletions.collect(0);
            })
    }

    pub(crate) fn retire_all(
        &mut self,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        retire_tl: u64,
    ) {
        self.retire_set(bindless, deletions, retire_tl, retire_tl);
    }

    fn retire_set(
        &mut self,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        volumes_tl: u64,
        scratch_tl: u64,
    ) {
        self.pending_bakes.clear();
        for old in self.volumes.drain(..) {
            old.retire_slots(bindless, volumes_tl);
            deletions.push(volumes_tl, old);
        }
        if let Some(old_scratch) = self.scratch.take() {
            old_scratch.retire_slots(bindless, scratch_tl);
            deletions.push(scratch_tl, old_scratch);
        }
    }

    /// Return the last possible submission using the resulting volume set.
    fn reconcile_volumes(
        &mut self,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        packet: &RvtFramePacket,
        surface_edits: u32,
        last_submitted: u64,
    ) -> Result<u64> {
        if self.volumes.len() == packet.volumes.len()
            && self
                .volumes
                .iter()
                .zip(&packet.volumes)
                .all(|(cur, desc)| cur.desc == *desc)
        {
            return Ok(last_submitted);
        }

        // Validate the entire packet before touching the currently resident set.
        ensure!(
            packet.volumes.len() <= MAX_VOLUMES as usize,
            "RVT packet has {} volumes, maximum {MAX_VOLUMES}",
            packet.volumes.len()
        );
        for (idx, desc) in packet.volumes.iter().enumerate() {
            let side = desc.config.physical_tiles_per_row;
            ensure!(
                side <= super::rvt::RvtConfig::MAX_PHYSICAL_TILES_PER_ROW,
                "RVT volume {idx} physical_tiles_per_row={side} exceeds packed coordinates"
            );
        }
        let mut scratch = self
            .scratch
            .is_none()
            .then(|| RvtScratchTargets::new(device))
            .transpose()?;
        let mut next: Vec<RvtGpuVolume> = Vec::with_capacity(packet.volumes.len());
        for (idx, desc) in packet.volumes.iter().enumerate() {
            let mut vol = RvtGpuVolume::new(idx as u16, desc.clone(), device)?;
            vol.last_surface_edits = surface_edits;
            next.push(vol);
        }
        resources::register_images(bindless, scratch.as_mut(), &mut next)?;
        if scratch.is_some() {
            self.scratch = scratch;
        }
        for old in std::mem::replace(&mut self.volumes, next) {
            old.retire_slots(bindless, last_submitted);
            deletions.push(last_submitted, old);
        }
        Ok(0)
    }

    fn ingest_feedback_and_invalidations(
        &mut self,
        packet: &RvtFramePacket,
        feedback_requests: &[(u32, u32)],
        surface_edits: u32,
        svt_tiles_uploaded: u32,
        cur_tl: u64,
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
                        cur_tl,
                    );
                }
            }
        }

        // Apply full invalidations, surface-edit refreshes, SVT-streaming warm-up refreshes,
        // world-space dirty rects, and proactive camera/actor preload requests.
        for &vol_id in &packet.full_invalidations {
            if let Some(vol) = self.volumes.get_mut(vol_id.0 as usize) {
                vol.cpu.invalidate_all(cur_tl);
            }
        }
        for vol in &mut self.volumes {
            if vol.last_surface_edits != surface_edits {
                vol.last_surface_edits = surface_edits;
                vol.cpu.invalidate_all(cur_tl);
            }
            if svt_tiles_uploaded > 0 && vol.desc.material_type.has_surface() {
                vol.pending_svt_refresh_frames = 3;
            } else if vol.pending_svt_refresh_frames > 0 {
                vol.pending_svt_refresh_frames -= 1;
                if vol.pending_svt_refresh_frames == 0 {
                    // Underlying SVT terrain textures finished streaming a burst -> refresh RVT tiles once!
                    vol.cpu.invalidate_all(cur_tl);
                }
            }
        }
        for &(vol_id, rect) in &packet.dirty_rects {
            if let Some(vol) = self.volumes.get_mut(vol_id.0 as usize) {
                vol.cpu.invalidate_world_rect(rect, cur_tl);
            }
        }
        for preload in &packet.preloads {
            if let Some(vol) = self.volumes.get_mut(preload.volume.0 as usize) {
                vol.cpu.request_preload(
                    preload.center_xz,
                    preload.radius_m,
                    preload.min_mip,
                    cur_tl,
                );
            }
        }
    }

    fn schedule_bakes_and_stage_tables(
        &mut self,
        input: &mut RvtTickInput<'_>,
        stamp_count: usize,
    ) -> Result<GpuRvtVolumeTable> {
        let stamps = &input.packet.stamps[..stamp_count];
        let active_stamps = stamp_count as u32;
        let stamps_bda = input.rvt_stamps_buf.device_address;
        let cur_tl = input.cur_tl;
        let completed_tl = input.completed_tl;
        let staging = &mut *input.staging;
        let copies = &mut *input.copies;
        let mut table = GpuRvtVolumeTable {
            volume_count: self.volumes.len() as u32,
            ..Default::default()
        };
        for (idx, vol) in self.volumes.iter_mut().enumerate() {
            let jobs = vol.cpu.begin_frame_bakes(cur_tl, completed_tl);
            let vol_bit = 1u32 << idx;
            let mut height_updates = Vec::with_capacity(jobs.len());
            // Admission is bounded in the CPU page table before slots are assigned.
            debug_assert!(
                self.pending_bakes.len() + jobs.len() <= RvtScratchTargets::MAX_PENDING_JOBS
            );
            for job in jobs {
                // CPU per-tile stamp AABB cull: ~90% of terrain tiles overlap zero stamps,
                // letting `cs_rvt_finalize` skip the stamp loop & sRGB round-trip completely,
                // and setting bit 21 (`RVT_PAGE_FLAG_HAS_HEIGHT_DETAIL`) only on height-stamped tiles.
                let (tile_has_stamp, tile_has_height_detail) =
                    tile_stamp_overlap(stamps, vol_bit, &job);
                height_updates.push((job.key, tile_has_height_detail));
                self.pending_bakes.push(RvtScheduledBake {
                    volume_idx: idx,
                    job,
                    height_bounds_y: vol.desc.height_bounds_y,
                    color_storage_slot: vol.color_storage_slot,
                    normal_storage_slot: vol.normal_storage_slot,
                    height_storage_slot: vol.height_storage_slot,
                    stamp_count: if tile_has_stamp { active_stamps } else { 0 },
                });
            }
            if !height_updates.is_empty() {
                vol.cpu.update_baked_height_details(&height_updates);
            }
            if vol.cpu.take_page_table_dirty() {
                staging.stage_required(
                    vol.page_table_buf.handle,
                    bytemuck::cast_slice(vol.cpu.page_table_slice()),
                    cur_tl,
                    input.deletions,
                    copies,
                )?;
            }
            if table.active_surface_vol == u32::MAX && vol.desc.material_type.has_surface() {
                table.active_surface_vol = idx as u32;
            }
            if table.active_height_vol == u32::MAX && vol.desc.material_type.has_height() {
                table.active_height_vol = idx as u32;
            }
            table.volumes[idx] = vol.gpu_descriptor(idx, stamps_bda, active_stamps);
        }
        self.stage_finalize_jobs(staging, cur_tl, input.deletions, copies)?;
        Ok(table)
    }

    fn stage_finalize_jobs(
        &self,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        deletions: &DeferredDeletionQueue,
        copies: &mut Vec<StagingCopyCmd>,
    ) -> Result<()> {
        let Some(scratch) = &self.scratch else {
            return Ok(());
        };
        if self.pending_bakes.is_empty() {
            return Ok(());
        }
        let tile_px = engine_assets::SVT_TILE_STRIDE;
        let gpu_jobs: Vec<GpuRvtFinalizeJob> = self
            .pending_bakes
            .iter()
            .enumerate()
            .map(|(i, bake)| {
                let local = (i % RvtScratchTargets::MAX_BATCH_TILES) as u32;
                let col = local % RvtScratchTargets::GRID_COLS;
                let row = local / RvtScratchTargets::GRID_COLS;
                let min_xz = bake.job.bordered_min_xz;
                let max_xz = bake.job.bordered_max_xz;
                let span_x = (max_xz[0] - min_xz[0]).max(1e-3) as f32;
                let span_z = (max_xz[1] - min_xz[1]).max(1e-3) as f32;
                let vol_bit = 1u32 << bake.volume_idx;
                GpuRvtFinalizeJob {
                    tile_bounds: [min_xz[0] as f32, min_xz[1] as f32, span_x, span_z],
                    dst_color_u: bake.color_storage_slot,
                    dst_normal_u: bake.normal_storage_slot,
                    dst_height_u: bake.height_storage_slot,
                    phys_origin_x: u32::from(bake.job.phys_tx) * tile_px,
                    phys_origin_y: u32::from(bake.job.phys_ty) * tile_px,
                    scratch_origin_x: col * tile_px,
                    scratch_origin_y: row * tile_px,
                    stamp_count_and_vol: (bake.stamp_count & 0xFFFF) | ((vol_bit & 0xFFFF) << 16),
                }
            })
            .collect();
        staging.stage_required(
            scratch.finalize_jobs_buf.handle,
            bytemuck::cast_slice(&gpu_jobs),
            cur_tl,
            deletions,
            copies,
        )
    }
}

fn tile_stamp_overlap(stamps: &[GpuRvtStamp], vol_bit: u32, job: &RvtBakeJob) -> (bool, bool) {
    let mut any_stamp = false;
    let mut any_height = false;
    for st in stamps {
        let mask = (st.meta[1] + 0.5) as u32;
        if (mask & vol_bit) == 0 {
            continue;
        }
        let max_r = f64::from(st.center_extents[2].max(st.center_extents[3]) * 2.0) + 1e-3;
        let cx = f64::from(st.center_extents[0]);
        let cz = f64::from(st.center_extents[1]);
        if cx + max_r >= job.bordered_min_xz[0]
            && cx - max_r <= job.bordered_max_xz[0]
            && cz + max_r >= job.bordered_min_xz[1]
            && cz - max_r <= job.bordered_max_xz[1]
        {
            any_stamp = true;
            let kind = (st.meta[0] + 0.5) as u32;
            // `ColorDecal` only modifies albedo/roughness, never `disp_y` or `cav_ao`.
            if kind != RvtStampKind::ColorDecal as u32 {
                any_height = true;
                break;
            }
        }
    }
    (any_stamp, any_height)
}
