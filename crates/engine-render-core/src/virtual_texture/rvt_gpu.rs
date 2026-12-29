//! Lazy GPU Runtime Virtual Texture (RVT) physical tile pools, page table SSBOs,
//! shared `136×136` top-down orthographic scratch MRT, and per-frame bake scheduling.
//!
//! Zero-overhead when unused: allocates 0 bytes of VRAM and records 0 RDG passes on scenes
//! that do not register an `RvtWorld` resource.

use super::rvt::{
    GpuRvtVolume, GpuRvtVolumeTable, RuntimeVirtualTexture, RvtBakeJob, RvtFramePacket, RvtPageKey,
    RvtStats, RvtVolumeDesc,
};
use crate::layout::rvt::{FEEDBACK_SLOT_BASE, MAX_STAMPS, MAX_VOLUMES};
use crate::{
    GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgImageAccess, RdgImageId, RdgUsage,
    RenderImageResource,
};
use anyhow::Result;
use engine_assets::SVT_TILE_STRIDE;
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferHandle, BufferUsage, Format, ImageAspect, ImageBarrierDesc,
    ImageLayout, ImageUsage, IndexType, ResourceAuditFrame, ResourceSiteDesc, StageFlags,
};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, MemoryClass, MemoryLocation,
    StagingCopyCmd, StagingRingBuffer, VulkanDevice,
};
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

/// Shared `136×136` scratch MRT used by `RvtBakeStage` when rasterizing RVT writer meshes
/// top-down before `cs_rvt_finalize` composites dynamic stamps into persistent physical atlases.
pub struct RvtScratchTargets {
    pub color: GpuImage,
    pub color_sampled_slot: u32,
    pub normal_rough: GpuImage,
    pub normal_sampled_slot: u32,
    pub height: GpuImage,
    pub height_sampled_slot: u32,
    pub depth: GpuImage,
}

impl RvtScratchTargets {
    fn new(device: &Arc<VulkanDevice>, bindless: &BindlessHeap) -> Result<Self> {
        let dim = SVT_TILE_STRIDE;
        let color = GpuImage::new_2d(
            Arc::clone(device),
            MemoryClass::Target,
            "RvtScratch_Color",
            dim,
            dim,
            Format::R8G8B8A8Unorm,
            ImageUsage::COLOR_ATTACHMENT | ImageUsage::SAMPLED,
            ImageAspect::COLOR,
            1,
        )?;
        let normal_rough = GpuImage::new_2d(
            Arc::clone(device),
            MemoryClass::Target,
            "RvtScratch_NormalRough",
            dim,
            dim,
            Format::R8G8B8A8Unorm,
            ImageUsage::COLOR_ATTACHMENT | ImageUsage::SAMPLED,
            ImageAspect::COLOR,
            1,
        )?;
        let height = GpuImage::new_2d(
            Arc::clone(device),
            MemoryClass::Target,
            "RvtScratch_Height",
            dim,
            dim,
            Format::R16G16B16A16Sfloat,
            ImageUsage::COLOR_ATTACHMENT | ImageUsage::SAMPLED,
            ImageAspect::COLOR,
            1,
        )?;
        let depth = GpuImage::new_2d(
            Arc::clone(device),
            MemoryClass::Target,
            "RvtScratch_Depth",
            dim,
            dim,
            Format::D32Sfloat,
            ImageUsage::DEPTH_STENCIL_ATTACHMENT,
            ImageAspect::DEPTH,
            1,
        )?;
        let color_sampled_slot =
            bindless.register_sampled_image(color.view, ImageLayout::ShaderReadOnlyOptimal);
        let normal_sampled_slot =
            bindless.register_sampled_image(normal_rough.view, ImageLayout::ShaderReadOnlyOptimal);
        let height_sampled_slot =
            bindless.register_sampled_image(height.view, ImageLayout::ShaderReadOnlyOptimal);
        Ok(Self {
            color,
            color_sampled_slot,
            normal_rough,
            normal_sampled_slot,
            height,
            height_sampled_slot,
            depth,
        })
    }

    fn retire_slots(&self, bindless: &BindlessHeap, retire_tl: u64) {
        bindless.retire_sampled_image(self.color_sampled_slot, retire_tl);
        bindless.retire_sampled_image(self.normal_sampled_slot, retire_tl);
        bindless.retire_sampled_image(self.height_sampled_slot, retire_tl);
    }
}

struct RvtGpuVolume {
    desc: RvtVolumeDesc,
    cpu: RuntimeVirtualTexture,
    page_table_buf: GpuBuffer,
    color_atlas: Option<GpuImage>,
    color_sampled_slot: u32,
    color_storage_slot: u32,
    normal_atlas: Option<GpuImage>,
    normal_sampled_slot: u32,
    normal_storage_slot: u32,
    height_atlas: Option<GpuImage>,
    height_sampled_slot: u32,
    height_storage_slot: u32,
    /// Tracks `SurfacePool::edits` so live material palette edits auto-invalidate baked tiles.
    last_surface_edits: u32,
    /// Tracks SVT tile uploads so multi-layer terrain tiles refresh once crisp BC7/BC5 SVT mips arrive.
    pending_svt_refresh_frames: u32,
}

impl RvtGpuVolume {
    fn new(
        idx: u16,
        desc: RvtVolumeDesc,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
    ) -> Result<Self> {
        let cpu = RuntimeVirtualTexture::new(idx, desc.config);
        let pt_bytes = std::mem::size_of_val(cpu.page_table_slice()) as u64;
        let page_table_buf = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::TexturePool,
            &format!("RvtPageTable_{idx}"),
            pt_bytes.max(16),
            BufferUsage::TRANSFER_DST | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;

        let dim = desc.config.physical_tiles_per_row.max(1) * SVT_TILE_STRIDE;
        let mut init_barriers = Vec::with_capacity(3);
        let mut make_atlas = |label: &str, format: Format| -> Result<GpuImage> {
            let img = GpuImage::new_2d(
                Arc::clone(device),
                MemoryClass::TexturePool,
                label,
                dim,
                dim,
                format,
                ImageUsage::SAMPLED | ImageUsage::STORAGE,
                ImageAspect::COLOR,
                1,
            )?;
            init_barriers.push(ImageBarrierDesc::full_range(
                img.handle,
                ImageAspect::COLOR,
                StageFlags::TOP_OF_PIPE,
                AccessFlags::NONE,
                StageFlags::COMPUTE_SHADER | StageFlags::FRAGMENT_SHADER,
                AccessFlags::SHADER_SAMPLED_READ,
                ImageLayout::Undefined,
                ImageLayout::ShaderReadOnlyOptimal,
            ));
            Ok(img)
        };

        let (color_atlas, normal_atlas) = if desc.material_type.has_surface() {
            let ca = make_atlas(&format!("RvtAtlas_Color_{idx}"), Format::R8G8B8A8Unorm)?;
            let na = make_atlas(
                &format!("RvtAtlas_NormalRough_{idx}"),
                Format::R8G8B8A8Unorm,
            )?;
            (Some(ca), Some(na))
        } else {
            (None, None)
        };

        let height_atlas = if desc.material_type.has_height() {
            Some(make_atlas(
                &format!("RvtAtlas_HeightDisp_{idx}"),
                Format::R16G16B16A16Sfloat,
            )?)
        } else {
            None
        };

        if !init_barriers.is_empty() {
            device.immediate_submit(|enc| {
                enc.pipeline_barrier(&BarrierPlan {
                    image_barriers: init_barriers,
                    ..Default::default()
                });
            })?;
        }

        // Register bindless slots only after all fallible allocations & init barriers succeed.
        let register_pair = |img: &Option<GpuImage>| -> (u32, u32) {
            match img {
                Some(i) => (
                    bindless.register_sampled_image(i.view, ImageLayout::ShaderReadOnlyOptimal),
                    bindless.register_storage_image(i.view),
                ),
                None => (u32::MAX, u32::MAX),
            }
        };
        let (color_sampled_slot, color_storage_slot) = register_pair(&color_atlas);
        let (normal_sampled_slot, normal_storage_slot) = register_pair(&normal_atlas);
        let (height_sampled_slot, height_storage_slot) = register_pair(&height_atlas);

        Ok(Self {
            desc,
            cpu,
            page_table_buf,
            color_atlas,
            color_sampled_slot,
            color_storage_slot,
            normal_atlas,
            normal_sampled_slot,
            normal_storage_slot,
            height_atlas,
            height_sampled_slot,
            height_storage_slot,
            last_surface_edits: 0,
            pending_svt_refresh_frames: 0,
        })
    }

    fn atlases(&self) -> [Option<(&GpuImage, u32, u32)>; 3] {
        [
            self.color_atlas
                .as_ref()
                .map(|img| (img, self.color_sampled_slot, self.color_storage_slot)),
            self.normal_atlas
                .as_ref()
                .map(|img| (img, self.normal_sampled_slot, self.normal_storage_slot)),
            self.height_atlas
                .as_ref()
                .map(|img| (img, self.height_sampled_slot, self.height_storage_slot)),
        ]
    }

    fn retire_slots(&self, bindless: &BindlessHeap, retire_tl: u64) {
        for (img_opt, s_slot, u_slot) in self.atlases().into_iter().flatten() {
            let _ = img_opt;
            if s_slot != u32::MAX {
                bindless.retire_sampled_image(s_slot, retire_tl);
            }
            if u_slot != u32::MAX {
                bindless.retire_storage_image(u_slot, retire_tl);
            }
        }
    }

    fn gpu_descriptor(&self, idx: usize, stamps_bda: u64, stamp_count: u32) -> GpuRvtVolume {
        let cfg = &self.desc.config;
        let span = cfg.world_size_m.max(1e-3);
        let mut flags = 1u32; // RVT_VOL_FLAG_ACTIVE
        if self.desc.material_type.has_surface() {
            flags |= 1u32 << 1;
        }
        if self.desc.material_type.has_height() {
            flags |= 1u32 << 2;
        }
        GpuRvtVolume {
            world_bounds: [
                cfg.world_origin_xz[0] as f32,
                cfg.world_origin_xz[1] as f32,
                1.0 / span,
                span,
            ],
            dims_and_id: [
                cfg.virtual_resolution,
                u32::from(cfg.mip_count()),
                cfg.physical_tiles_per_row.max(1),
                FEEDBACK_SLOT_BASE + idx as u32,
            ],
            atlas_slots_flags: [
                self.color_sampled_slot,
                self.normal_sampled_slot,
                self.height_sampled_slot,
                flags,
            ],
            height_and_blend: [
                self.desc.height_bounds_y[0],
                self.desc.height_bounds_y[1],
                self.desc.surface_blend_height_m,
                stamp_count as f32,
            ],
            page_table_bda: self.page_table_buf.device_address,
            stamps_bda,
            reserved0: 0,
            reserved1: 0,
        }
    }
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
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tick_and_upload(
        &mut self,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        packet: &RvtFramePacket,
        feedback_requests: &[(u32, u32)],
        surface_edits: u32,
        svt_tiles_uploaded: u32,
        frame_id: u64,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        completed_tl: u64,
        rvt_stamps_buf: &mut GpuBuffer,
        rvt_table_buf: &mut GpuBuffer,
        copies: &mut Vec<StagingCopyCmd>,
    ) -> Result<()> {
        self.pending_bakes.clear();

        if packet.volumes.is_empty() {
            if !self.volumes.is_empty() {
                for old in self.volumes.drain(..) {
                    old.retire_slots(bindless, cur_tl);
                    deletions.push(cur_tl, old);
                }
            }
            if let Some(old_scratch) = self.scratch.take() {
                old_scratch.retire_slots(bindless, cur_tl);
                deletions.push(cur_tl, old_scratch);
            }
            let empty = GpuRvtVolumeTable::default();
            rvt_table_buf.write_mapped(0, bytemuck::bytes_of(&empty))?;
            return Ok(());
        }

        // 1. Lazily create scratch MRT & reconcile registered volumes.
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

        // 2. Upload dynamic/static stamps into per-frame-slot SSBO.
        let stamp_count = packet.stamps.len().min(MAX_STAMPS as usize);
        self.active_stamp_count = stamp_count as u32;
        if stamp_count > 0 {
            rvt_stamps_buf.write_mapped(0, bytemuck::cast_slice(&packet.stamps[..stamp_count]))?;
        }
        let stamps_bda = rvt_stamps_buf.device_address;

        // 3. Route unified GPU VT feedback keys with `vt_id >= RVT_FEEDBACK_SLOT_BASE`.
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

        // 4. Apply full invalidations, surface-edit refreshes, SVT-streaming warm-up refreshes,
        //    world-space dirty rects, and proactive camera/actor preload requests.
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

        // 5. Schedule budgeted GPU tile bakes & stage updated page tables.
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

        rvt_table_buf.write_mapped(0, bytemuck::bytes_of(&table))?;
        Ok(())
    }
}
