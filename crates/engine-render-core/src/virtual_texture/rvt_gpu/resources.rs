//! GPU allocations for Runtime Virtual Texture scratch MRTs and persistent physical atlas volumes.

use crate::layout::rvt::FEEDBACK_SLOT_BASE;
use crate::virtual_texture::rvt::{GpuRvtVolume, RuntimeVirtualTexture, RvtVolumeDesc};
use anyhow::{Context, Result};
use engine_assets::SVT_TILE_STRIDE;
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferUsage, Format, ImageAspect, ImageBarrierDesc, ImageLayout,
    ImageUsage, RhiImageBinding, StageFlags,
};
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, GpuImage, MemoryClass, MemoryLocation, VulkanDevice,
};
use std::sync::Arc;

/// Shared `8×4` tile grid (`1088×544`) scratch MRT used by `RvtBakeStage` to batch up to
/// 32 RVT tiles into a single Graphics render pass and a single Compute finalize dispatch.
pub struct RvtScratchTargets {
    pub color: GpuImage,
    pub color_sampled_slot: u32,
    pub normal_rough: GpuImage,
    pub normal_sampled_slot: u32,
    pub height: GpuImage,
    pub height_sampled_slot: u32,
    pub depth: GpuImage,
    pub finalize_jobs_buf: GpuBuffer,
}

impl RvtScratchTargets {
    pub const GRID_COLS: u32 = 8;
    pub const GRID_ROWS: u32 = 4;
    pub const MAX_BATCH_TILES: usize = (Self::GRID_COLS * Self::GRID_ROWS) as usize;
    pub const MAX_PENDING_JOBS: usize = crate::layout::rvt::MAX_VOLUMES as usize
        * crate::virtual_texture::rvt::RVT_MAX_BAKES_PER_VOLUME;

    pub(super) fn new(device: &Arc<VulkanDevice>) -> Result<Self> {
        let width = Self::GRID_COLS * SVT_TILE_STRIDE;
        let height_px = Self::GRID_ROWS * SVT_TILE_STRIDE;
        let make = |name, format, usage, aspect| {
            GpuImage::new_2d(
                Arc::clone(device),
                engine_rhi::RhiImageDesc {
                    name,
                    width,
                    height: height_px,
                    format,
                    usage,
                    aspect,
                    mip_levels: 1,
                    memory_class: MemoryClass::Target as u8,
                },
            )
        };
        let mrt = ImageUsage::COLOR_ATTACHMENT | ImageUsage::SAMPLED;
        let color = make(
            "RvtScratch_Color",
            Format::R8G8B8A8Unorm,
            mrt,
            ImageAspect::COLOR,
        )?;
        let normal_rough = make(
            "RvtScratch_NormalRough",
            Format::R8G8B8A8Unorm,
            mrt,
            ImageAspect::COLOR,
        )?;
        let height = make(
            "RvtScratch_Height",
            Format::R16G16B16A16Sfloat,
            mrt,
            ImageAspect::COLOR,
        )?;
        let depth = make(
            "RvtScratch_Depth",
            Format::D32Sfloat,
            ImageUsage::DEPTH_STENCIL_ATTACHMENT,
            ImageAspect::DEPTH,
        )?;
        let finalize_jobs_buf = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Target,
            "RvtFinalizeJobs",
            (Self::MAX_PENDING_JOBS * std::mem::size_of::<super::GpuRvtFinalizeJob>()) as u64,
            BufferUsage::TRANSFER_DST | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        Ok(Self {
            color,
            color_sampled_slot: u32::MAX,
            normal_rough,
            normal_sampled_slot: u32::MAX,
            height,
            height_sampled_slot: u32::MAX,
            depth,
            finalize_jobs_buf,
        })
    }

    pub(super) fn retire_slots(&self, bindless: &BindlessHeap, retire_tl: u64) {
        bindless.retire_sampled_image(self.color_sampled_slot, retire_tl);
        bindless.retire_sampled_image(self.normal_sampled_slot, retire_tl);
        bindless.retire_sampled_image(self.height_sampled_slot, retire_tl);
    }
}

pub(super) struct RvtGpuVolume {
    pub(super) desc: RvtVolumeDesc,
    pub(super) cpu: RuntimeVirtualTexture,
    pub(super) page_table_buf: GpuBuffer,
    color_atlas: Option<GpuImage>,
    color_sampled_slot: u32,
    pub(super) color_storage_slot: u32,
    normal_atlas: Option<GpuImage>,
    normal_sampled_slot: u32,
    pub(super) normal_storage_slot: u32,
    height_atlas: Option<GpuImage>,
    height_sampled_slot: u32,
    pub(super) height_storage_slot: u32,
    /// Tracks `SurfacePool::edits` so live material palette edits auto-invalidate baked tiles.
    pub(super) last_surface_edits: u32,
    /// Tracks SVT tile uploads so multi-layer terrain tiles refresh once crisp BC7/BC5 SVT mips arrive.
    pub(super) pending_svt_refresh_frames: u32,
}

impl RvtGpuVolume {
    pub(super) fn new(idx: u16, desc: RvtVolumeDesc, device: &Arc<VulkanDevice>) -> Result<Self> {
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
                engine_rhi::RhiImageDesc {
                    name: label,
                    width: dim,
                    height: dim,
                    format,
                    usage: ImageUsage::SAMPLED | ImageUsage::STORAGE,
                    aspect: ImageAspect::COLOR,
                    mip_levels: 1,
                    memory_class: MemoryClass::TexturePool as u8,
                },
            )?;
            init_barriers.push(ImageBarrierDesc::full_range(
                img.handle,
                ImageAspect::COLOR,
                (
                    StageFlags::TOP_OF_PIPE,
                    AccessFlags::NONE,
                    ImageLayout::Undefined,
                ),
                (
                    StageFlags::COMPUTE_SHADER | StageFlags::FRAGMENT_SHADER,
                    AccessFlags::SHADER_SAMPLED_READ,
                    ImageLayout::ShaderReadOnlyOptimal,
                ),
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

        Ok(Self {
            desc,
            cpu,
            page_table_buf,
            color_atlas,
            color_sampled_slot: u32::MAX,
            color_storage_slot: u32::MAX,
            normal_atlas,
            normal_sampled_slot: u32::MAX,
            normal_storage_slot: u32::MAX,
            height_atlas,
            height_sampled_slot: u32::MAX,
            height_storage_slot: u32::MAX,
            last_surface_edits: 0,
            pending_svt_refresh_frames: 0,
        })
    }

    pub(super) fn atlases(&self) -> [Option<(&GpuImage, u32, u32)>; 3] {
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

    pub(super) fn retire_slots(&self, bindless: &BindlessHeap, retire_tl: u64) {
        for (_, s_slot, u_slot) in self.atlases().into_iter().flatten() {
            if s_slot != u32::MAX {
                bindless.retire_sampled_image(s_slot, retire_tl);
            }
            if u_slot != u32::MAX {
                bindless.retire_storage_image(u_slot, retire_tl);
            }
        }
    }

    pub(super) fn gpu_descriptor(
        &self,
        idx: usize,
        stamps_bda: u64,
        stamp_count: u32,
    ) -> GpuRvtVolume {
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

/// Register a replacement set only after every allocation and initialization succeeded.
/// A reused scratch set stays live and does not need new descriptors.
pub(super) fn register_images(
    bindless: &BindlessHeap,
    scratch: Option<&mut RvtScratchTargets>,
    volumes: &mut [RvtGpuVolume],
) -> Result<()> {
    let capacity = 3 + 3 * volumes.len();
    let mut bindings = Vec::with_capacity(capacity);
    let mut slots = Vec::with_capacity(capacity);
    let ro = ImageLayout::ShaderReadOnlyOptimal;
    if let Some(s) = scratch {
        for (img, sampled) in [
            (&s.color, &mut s.color_sampled_slot),
            (&s.normal_rough, &mut s.normal_sampled_slot),
            (&s.height, &mut s.height_sampled_slot),
        ] {
            bindings.push(RhiImageBinding::sampled(img.view, ro));
            slots.push((sampled, None));
        }
    }
    for v in volumes {
        for (atlas, sampled, storage) in [
            (
                &v.color_atlas,
                &mut v.color_sampled_slot,
                &mut v.color_storage_slot,
            ),
            (
                &v.normal_atlas,
                &mut v.normal_sampled_slot,
                &mut v.normal_storage_slot,
            ),
            (
                &v.height_atlas,
                &mut v.height_sampled_slot,
                &mut v.height_storage_slot,
            ),
        ] {
            if let Some(img) = atlas {
                bindings.push(RhiImageBinding::paired(img.view, ro));
                slots.push((sampled, Some(storage)));
            }
        }
    }
    bindless
        .register_images(&mut bindings)
        .context("registering RVT scratch and atlases")?;
    for ((sampled, storage), binding) in slots.into_iter().zip(bindings) {
        *sampled = binding.sampled_slot;
        if let Some(storage) = storage {
            *storage = binding.storage_slot;
        }
    }
    Ok(())
}
