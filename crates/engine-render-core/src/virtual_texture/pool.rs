//! SVT physical atlas pools, tile sources, descriptor backing entries, and 1x1 placeholders.

use super::encoding::{GpuVtDescriptor, TILE_GRACE, next_bias, unpack_svt_tile_key};
use crate::paging::PageLru;
use anyhow::Result;
use engine_assets::{
    CompressedFormat, CompressedTexture, SVT_TILE_STRIDE, SvtMipDesc, SvtTiledData,
};
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferImageCopy, BufferUsage, Format, ImageAspect, ImageBarrierDesc,
    ImageHandle, ImageLayout, ImageUsage, StageFlags,
};
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, GpuImage, MemoryClass, MemoryLocation, PageLease, VulkanDevice,
};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PoolKind {
    ColorSrgb = 0,
    NormalBc5 = 1,
    LinearUnorm = 2,
}

pub(super) struct SvtPhysicalPool {
    pub(super) atlas: GpuImage,
    pub(super) atlas_slot: u32,
    pub(super) tiles_per_row: u32,
    pub(super) capacity: u32,
    pub(super) free_tiles: Vec<u32>,
    pub(super) resident: HashMap<u32, PageLease>,
    /// Locked Root Tiles (`FTexturePageLocks` equivalent) — never evicted.
    pub(super) pinned: HashSet<u32>,
    /// Pinned tiles never enter the timeline queue.
    pub(super) lru: PageLru,
    mip_bias: f32,
}

impl SvtPhysicalPool {
    pub(super) fn new(
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        name: &str,
        tiles_per_row: u32,
        vk_format: Format,
    ) -> Result<Self> {
        let dim = tiles_per_row * SVT_TILE_STRIDE;
        let capacity = tiles_per_row * tiles_per_row;
        let atlas = GpuImage::new_2d(
            Arc::clone(device),
            MemoryClass::TexturePool,
            name,
            dim,
            dim,
            vk_format,
            ImageUsage::TRANSFER_DST | ImageUsage::SAMPLED,
            ImageAspect::COLOR,
            1,
        )?;
        device.immediate_submit(|enc| {
            let plan = BarrierPlan {
                image_barriers: vec![ImageBarrierDesc::full_range(
                    atlas.handle,
                    ImageAspect::COLOR,
                    StageFlags::TOP_OF_PIPE,
                    AccessFlags::NONE,
                    StageFlags::COMPUTE_SHADER | StageFlags::FRAGMENT_SHADER,
                    AccessFlags::SHADER_SAMPLED_READ,
                    ImageLayout::Undefined,
                    ImageLayout::ShaderReadOnlyOptimal,
                )],
                ..Default::default()
            };
            enc.pipeline_barrier(&plan);
        })?;
        let atlas_slot =
            bindless.register_sampled_image(atlas.view, ImageLayout::ShaderReadOnlyOptimal);
        let mut free_tiles = Vec::with_capacity(capacity as usize);
        for t in (0..capacity).rev() {
            free_tiles.push(t);
        }
        Ok(Self {
            atlas,
            atlas_slot,
            tiles_per_row,
            capacity,
            free_tiles,
            resident: HashMap::new(),
            pinned: HashSet::new(),
            lru: PageLru::default(),
            mip_bias: 0.0,
        })
    }

    pub(super) fn alloc_or_evict(&mut self, completed: u64) -> Option<(u32, Option<u32>)> {
        if let Some(t) = self.free_tiles.pop() {
            return Some((t, None));
        }
        let key = self.lru.take_oldest(completed, |_| true)?;
        let evicted = self.resident.remove(&key)?;
        Some((
            evicted.physical_page,
            unpack_svt_tile_key(key).map(|(v, _, _, _)| v),
        ))
    }

    pub(super) fn update_residency(&mut self, frame: u64) -> f32 {
        let recent = frame.saturating_sub(TILE_GRACE);
        let visible = self
            .resident
            .iter()
            .filter(|(key, lease)| lease.last_used_timeline >= recent || self.pinned.contains(*key))
            .count();
        self.mip_bias = next_bias(self.mip_bias, visible, self.pinned.len(), self.capacity);
        self.mip_bias
    }
}

/// Render-thread request for one bordered 136x136 tile, in the target atlas format.
/// A producer should return immediately. Returning None keeps the parent visible.
#[derive(Clone, Copy, Debug)]
pub struct RuntimeTileRequest {
    pub mip: u32,
    pub x: u32,
    pub y: u32,
    pub format: CompressedFormat,
}

pub type RuntimeTileProducer = Box<dyn Fn(RuntimeTileRequest) -> Option<Vec<u8>> + Send + Sync>;

pub(super) enum TileSource {
    Baked(SvtTiledData),
    Runtime {
        mips: Vec<SvtMipDesc>,
        format: CompressedFormat,
        produce: RuntimeTileProducer,
    },
}

impl TileSource {
    pub(super) fn mips(&self) -> &[SvtMipDesc] {
        match self {
            Self::Baked(t) => &t.mips,
            Self::Runtime { mips, .. } => mips,
        }
    }

    pub(super) fn tile(&self, mip: u32, x: u32, y: u32) -> Option<Cow<'_, [u8]>> {
        let m = self.mips().get(mip as usize)?;
        if x >= m.tiles_x || y >= m.tiles_y {
            return None;
        }
        match self {
            Self::Baked(t) => t.tile_bytes(mip, x, y).map(Cow::Borrowed),
            Self::Runtime {
                format, produce, ..
            } => {
                let data = produce(RuntimeTileRequest {
                    mip,
                    x,
                    y,
                    format: *format,
                })?;
                (data.len() == format.svt_tile_bytes()).then_some(Cow::Owned(data))
            }
        }
    }
}

pub(super) enum VtBacking {
    Direct {
        image: GpuImage,
        target_slot: u32,
    },
    Tiled {
        pool: PoolKind,
        source: TileSource,
        page_base: u32,
        page_count: u32,
    },
}

pub(super) struct VirtualTextureEntry {
    pub(super) registered: u64,
    pub(super) backing: VtBacking,
    pub(super) desc: GpuVtDescriptor,
}

pub(super) struct PendingDirectUpload {
    pub(super) vt_id: u32,
    pub(super) target_slot: u32,
    pub(super) image: ImageHandle,
    pub(super) target_flags: u32,
    pub(super) compressed: CompressedTexture,
}

/// Retired GPU demand and the consuming simulation frame.
pub struct TileFeedback<'a> {
    pub keys: &'a [(u32, u32)],
    /// Registration serial saved when the GPU produced these requests.
    pub serial: u64,
    /// Consumer frame, independent of the GPU submission timeline.
    pub frame: u64,
}

pub(super) fn create_1x1_placeholder(
    device: &Arc<VulkanDevice>,
    bindless: &BindlessHeap,
    name: &str,
    rgba: [u8; 4],
) -> Result<(GpuImage, u32)> {
    let mut stage = GpuBuffer::new(
        Arc::clone(device),
        MemoryClass::Upload,
        "Stage1x1",
        16,
        BufferUsage::TRANSFER_SRC,
        MemoryLocation::CpuToGpu,
    )?;
    stage.write_mapped(0, &rgba)?;
    let img = GpuImage::new_2d(
        Arc::clone(device),
        MemoryClass::Texture,
        name,
        1,
        1,
        Format::R8G8B8A8Unorm,
        ImageUsage::TRANSFER_DST | ImageUsage::SAMPLED,
        ImageAspect::COLOR,
        1,
    )?;
    device.immediate_submit(|enc| {
        enc.pipeline_barrier(&BarrierPlan {
            image_barriers: vec![ImageBarrierDesc::full_range(
                img.handle,
                ImageAspect::COLOR,
                StageFlags::TOP_OF_PIPE,
                AccessFlags::NONE,
                StageFlags::COPY,
                AccessFlags::TRANSFER_WRITE,
                ImageLayout::Undefined,
                ImageLayout::TransferDstOptimal,
            )],
            ..Default::default()
        });
        enc.copy_buffer_to_image(
            stage.handle,
            img.handle,
            ImageLayout::TransferDstOptimal,
            &[BufferImageCopy::color_2d(0, 1, 1)],
        );
        enc.pipeline_barrier(&BarrierPlan {
            image_barriers: vec![ImageBarrierDesc::full_range(
                img.handle,
                ImageAspect::COLOR,
                StageFlags::COPY,
                AccessFlags::TRANSFER_WRITE,
                StageFlags::COMPUTE_SHADER | StageFlags::FRAGMENT_SHADER,
                AccessFlags::SHADER_SAMPLED_READ,
                ImageLayout::TransferDstOptimal,
                ImageLayout::ShaderReadOnlyOptimal,
            )],
            ..Default::default()
        });
    })?;
    let slot = bindless.register_sampled_image(img.view, ImageLayout::ShaderReadOnlyOptimal);
    Ok((img, slot))
}
