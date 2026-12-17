//! Real Unified Compressed Streaming Virtual Texture (SVT) & Direct Bindless Subsystem.
//!
//! Physical tile pools, mip lookup and fallback rules.
//! 1. **Format-Separated Compressed 2D Physical Tile Atlases** (`136×136` = `128² + 4px` wrap border,
//!    block-aligned `34×34` BC 4×4 blocks = 18,496 B/tile):
//!    Color BC7 sRGB, normal BC5 and linear BC7 each hold 28×28 tiles.
//!    Equal residency prevents a companion map in a smaller pool from forcing
//!    coarser mip levels on every other layer in the material stack.
//!
//!    (Automatically falls back to `RGBA8_UNORM` pools when hardware lacks `texture_compression_bc`.)
//! 2. **Collision-Free Mip-Pyramid Page Table (`GpuOnly`) + Top-Down Ancestor Fallback**:
//!    Each SVT texture owns a contiguous linear slice in `svt_page_table_buf` and permanently pins its
//!    `1×1` Root Tile (`FTexturePageLocks` equivalent). Every map/evict runs a fast top-down DP over
//!    the texture's slice so every single entry points to either the exact resident tile or its
//!    nearest resident coarse ancestor. During refinement the shader resolves
//!    the previous mip in the current table for up to seven intervening frames.
//! 3. Baked and runtime producers share a bounded, ordered LRU per pool and
//!    pressure feedback based on recently used tiles, including pinned roots.
//! 4. **Zero-Race `GpuOnly` Table Updates + `DeferredDeletionQueue` / `BindlessHeap` Reclamation**:
//!    `vt_table_buf` and `svt_page_table_buf` live in `GpuOnly` VRAM updated via `StagingCopyCmd`
//!    atomically with tile DMAs, and unloaded direct textures retire through `DeferredDeletionQueue`
//!    and `BindlessHeap::retire_sampled_image`.

use crate::paging::{PageBudgets, PageLru};
use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_assets::{
    AssetRegistry, CompressedFormat, CompressedTexture, SVT_TILE_INNER, SVT_TILE_STRIDE,
    SvtMipDesc, SvtTiledData, TextureAsset, TextureUsage, load_or_compress_texture,
};
use engine_core::{AssetHandle, AssetId};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, PageLease, StagingCopyCmd,
    StagingImageCopyCmd, StagingImageRegion, StagingRingBuffer, VulkanDevice,
};
use engine_rhi_vulkan::{MemoryClass, MemoryLocation};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

pub const VT_FLAG_SRGB: u32 = 1 << 0;
pub const VT_FLAG_NORMAL_MAP: u32 = 1 << 1;
pub const VT_FLAG_UV_LUT: u32 = 1 << 2;
pub const VT_FLAG_RESIDENT: u32 = 1 << 3;
pub const VT_FLAG_HW_SRGB: u32 = 1 << 4;
pub const VT_FLAG_BC5: u32 = 1 << 5;
pub const VT_FLAG_TILED_SVT: u32 = 1 << 6;

#[inline]
pub const fn pack_vt_flags(base_flags: u32, atlas_tiles_per_row: u32, vt_id: u32) -> u32 {
    (base_flags & 0xFF) | ((atlas_tiles_per_row & 0xFF) << 8) | ((vt_id & 0xFFF) << 16)
}

use crate::layout::svt::{COORD_BITS, MIP_BITS, MIP_SHIFT, SLOT_BITS, SLOT_SHIFT};
const _: () = assert!(
    engine_assets::SVT_MAX_DIMENSION == SVT_TILE_INNER << COORD_BITS
        && COORD_BITS < (1 << MIP_BITS)
        && MIP_BITS == 4
);

/// Zero is the empty feedback slot. Invalid inputs may not wrap around to another page.
#[inline]
pub const fn pack_svt_tile_key(vt_id: u32, mip: u32, tx: u32, ty: u32) -> u32 {
    if vt_id >= 1 << SLOT_BITS
        || mip >= 1 << MIP_BITS
        || tx >= 1 << COORD_BITS
        || ty >= 1 << COORD_BITS
    {
        return 0;
    }
    ((vt_id << SLOT_SHIFT) | (mip << MIP_SHIFT) | (ty << COORD_BITS) | tx) + 1
}

#[inline]
pub const fn unpack_svt_tile_key(key: u32) -> Option<(u32, u32, u32, u32)> {
    if key == 0 || key > 1 << (SLOT_SHIFT + SLOT_BITS) {
        return None;
    }
    let raw = key - 1;
    let coord_mask = (1 << COORD_BITS) - 1;
    Some((
        raw >> SLOT_SHIFT,
        (raw >> MIP_SHIFT) & ((1 << MIP_BITS) - 1),
        raw & coord_mask,
        (raw >> COORD_BITS) & coord_mask,
    ))
}

#[inline]
pub const fn pack_svt_page_entry(phys_tx: u32, phys_ty: u32, resident_mip: u32) -> u32 {
    (phys_tx & 0xFF) | ((phys_ty & 0xFF) << 8) | ((resident_mip & 0xF) << 16) | (1 << 20)
}

// Keep the physical binding in bits 0..20. The rest is transient, never
// serialized. A refinement records the previous *virtual mip*, not a stale
// atlas address. Slang follows that ancestor in the current page table.
const PRIOR_MIP_SHIFT: u32 = 21;
const FADE_SHIFT: u32 = 25;
const FADE_STEPS: u32 = 8;
const _: () = assert!(FADE_STEPS <= TILE_GRACE as u32 && FADE_STEPS <= 16);

fn advance_refinement(previous: u32, current: u32) -> u32 {
    if previous & (1 << 20) == 0 {
        return current;
    }
    let prev_mip = (previous >> 16) & 15;
    let mip = (current >> 16) & 15;
    let remaining = previous >> FADE_SHIFT;
    let prior = (previous >> PRIOR_MIP_SHIFT) & 15;
    let (from, left) = if mip < prev_mip {
        // Two levels can arrive in quick succession. Start at whichever
        // ancestor was contributing most before this upload.
        let from = if remaining > FADE_STEPS / 2 {
            prior
        } else {
            prev_mip
        };
        (from, FADE_STEPS - 1)
    } else if mip == prev_mip && remaining > 1 {
        (prior, remaining - 1)
    } else {
        return current;
    };
    current | (from << PRIOR_MIP_SHIFT) | (left << FADE_SHIFT)
}

/// 64-byte GPU Virtual Texture Descriptor matching `GpuVtDescriptor` in `shaders/virtual_texture.slang`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVtDescriptor {
    /// Bindless `gTextures[]` slot: direct `GpuImage` slot OR SVT physical pool atlas slot.
    pub physical_slot: u32,
    pub width: u32,
    pub height: u32,
    /// Direct mip count OR SVT pyramid mip count (`root_mip + 1`).
    pub mip_levels: u32,
    /// Collision-free base index into `svt_page_table_buf` (`0` for direct textures).
    pub vt_page_base: u32,
    pub cutoff: u32,
    pub _pad: u32,
    /// Low 8b: `VT_FLAG_*`, bits 8..15: `atlas_tiles_per_row`, bits 16..27: `vt_id`.
    pub flags: u32,
    /// Per-mip response packed in pairs, little endian.
    pub response: [u16; 16],
}
const _: () = assert!(std::mem::size_of::<GpuVtDescriptor>() == 64);

#[derive(Clone, Copy, Debug, Default)]
pub struct SvtRuntimeStats {
    pub tiles_resident: u32,
    pub tiles_capacity: u32,
    pub tiles_uploaded_this_frame: u32,
    pub runtime_tiles_uploaded: u32,
    pub cache_hits: u64,
    pub misses: u32,
    pub evicted: u32,
    pub feedback_unique_requests: u32,
    pub residency_mip_bias: f32,
    pub vtex_cache_hits: u32,
    pub vtex_cache_misses: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PoolKind {
    ColorSrgb = 0,
    NormalBc5 = 1,
    LinearUnorm = 2,
}

struct SvtPhysicalPool {
    atlas: GpuImage,
    atlas_slot: u32,
    tiles_per_row: u32,
    capacity: u32,
    free_tiles: Vec<u32>,
    resident: HashMap<u32, PageLease>,
    /// Locked Root Tiles (`FTexturePageLocks` equivalent) — never evicted.
    pinned: HashSet<u32>,
    /// Pinned tiles never enter the timeline queue.
    lru: PageLru,
    mip_bias: f32,
}

impl SvtPhysicalPool {
    fn new(
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        name: &str,
        tiles_per_row: u32,
        vk_format: vk::Format,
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
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        device.immediate_submit(|cmd| {
            let b = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                .dst_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                )
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .image(atlas.handle)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })];
            unsafe {
                device.device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&b),
                );
            }
        })?;
        let atlas_slot =
            bindless.register_sampled_image(atlas.view, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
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

    fn alloc_or_evict(&mut self, completed: u64) -> Option<(u32, Option<u32>)> {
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

    fn update_residency(&mut self, frame: u64) -> f32 {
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

const TILE_GRACE: u64 = 15;

fn next_bias(bias: f32, visible: usize, locked: usize, capacity: u32) -> f32 {
    if capacity == 0 || locked as f32 > 0.65 * capacity as f32 {
        return 0.0;
    }
    (bias + 0.2 * (visible as f32 / capacity as f32 - 0.95)).clamp(0.0, 4.0)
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

enum TileSource {
    Baked(SvtTiledData),
    Runtime {
        mips: Vec<SvtMipDesc>,
        format: CompressedFormat,
        produce: RuntimeTileProducer,
    },
}

impl TileSource {
    fn mips(&self) -> &[SvtMipDesc] {
        match self {
            Self::Baked(t) => &t.mips,
            Self::Runtime { mips, .. } => mips,
        }
    }

    fn tile(&self, mip: u32, x: u32, y: u32) -> Option<Cow<'_, [u8]>> {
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

enum VtBacking {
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

struct VirtualTextureEntry {
    registered: u64,
    backing: VtBacking,
    desc: GpuVtDescriptor,
}

struct PendingDirectUpload {
    vt_id: u32,
    target_slot: u32,
    image: vk::Image,
    target_flags: u32,
    compressed: CompressedTexture,
}

/// Decoupled Virtual Texture & Real Compressed SVT Physical Cache Manager owned by the Render Thread.
pub struct VirtualTextureSystem {
    device: Arc<VulkanDevice>,
    bindless: Arc<BindlessHeap>,
    deletions: Arc<DeferredDeletionQueue>,
    asset_to_vt: HashMap<(AssetId, TextureUsage), u32>,
    entries: Vec<Option<VirtualTextureEntry>>,
    free_vt_ids: Vec<u32>,
    pending_direct: VecDeque<PendingDirectUpload>,
    /// Mandatory priority tile queue (pinned Root Tiles + optional prefetch mip) uploaded before feedback.
    priority_svt_tiles: VecDeque<u32>,
    vtex_cache_dir: Option<PathBuf>,
    pools: [SvtPhysicalPool; 3],
    _placeholder_white: GpuImage,
    _placeholder_normal: GpuImage,
    _placeholder_orm: GpuImage,
    placeholder_white_slot: u32,
    placeholder_normal_slot: u32,
    placeholder_orm_slot: u32,
    /// `GpuOnly` descriptor table (`GpuVtDescriptor[MAX_VIRTUAL_TEXTURES]`), updated via Transfer DMA.
    pub vt_table_buf: GpuBuffer,
    dirty_vt_descs: BTreeSet<u32>,
    /// `GpuOnly` collision-free mip-pyramid SVT Page Table (`u32[SVT_PAGE_TABLE_CAPACITY]`).
    pub svt_page_table_buf: GpuBuffer,
    svt_page_table_cpu: Vec<u32>,
    dirty_pt_vts: BTreeSet<u32>,
    runtime_refresh: BTreeSet<u32>,
    page_ranges: crate::paging::TableRanges,
    pub stats: SvtRuntimeStats,
    // Snapshot this serial on submission. GPU feedback can arrive after a descriptor ID
    // has been reused, even if several reloads occurred before its slot retired.
    pub(crate) registration_serial: u64,
}

impl VirtualTextureSystem {
    pub const MAX_VIRTUAL_TEXTURES: usize = 1 << SLOT_BITS;
    pub const SVT_PAGE_TABLE_CAPACITY: usize = 65_536;

    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: Arc<BindlessHeap>,
        deletions: Arc<DeferredDeletionQueue>,
        vtex_cache_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let table_bytes =
            (Self::MAX_VIRTUAL_TEXTURES * std::mem::size_of::<GpuVtDescriptor>()) as u64;
        let vt_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Texture,
            "VirtualTextureDescTable_GpuOnly",
            table_bytes,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let pt_bytes = (Self::SVT_PAGE_TABLE_CAPACITY * std::mem::size_of::<u32>()) as u64;
        let svt_page_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::TexturePool,
            "SvtPageTable_GpuOnly",
            pt_bytes,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;

        // Zero-init tables cleanly on GPU at startup
        device.immediate_submit(|cmd| unsafe {
            device
                .device
                .cmd_fill_buffer(cmd, vt_table_buf.handle, 0, table_bytes, 0xFFFF_FFFF);
            device
                .device
                .cmd_fill_buffer(cmd, svt_page_table_buf.handle, 0, pt_bytes, 0);
        })?;

        let bc = device.supports_bc_compression;
        let pool = |name, format| {
            SvtPhysicalPool::new(
                &device,
                &bindless,
                name,
                28,
                if bc {
                    format
                } else {
                    vk::Format::R8G8B8A8_UNORM
                },
            )
        };
        let pool_color = pool("SvtPool_ColorSrgb", vk::Format::BC7_SRGB_BLOCK)?;
        let pool_normal = pool("SvtPool_NormalBc5", vk::Format::BC5_UNORM_BLOCK)?;
        let pool_linear = pool("SvtPool_LinearUnorm", vk::Format::BC7_UNORM_BLOCK)?;
        let total_cap = pool_color.capacity + pool_normal.capacity + pool_linear.capacity;

        let (placeholder_white, placeholder_white_slot) = create_1x1_placeholder(
            &device,
            &bindless,
            "VtPlaceholderWhite",
            [255, 255, 255, 255],
        )?;
        let (placeholder_normal, placeholder_normal_slot) = create_1x1_placeholder(
            &device,
            &bindless,
            "VtPlaceholderNormal",
            [128, 128, 255, 255],
        )?;
        let (placeholder_orm, placeholder_orm_slot) =
            create_1x1_placeholder(&device, &bindless, "VtPlaceholderOrm", [255, 160, 0, 255])?;

        Ok(Self {
            device,
            bindless,
            deletions,
            asset_to_vt: HashMap::new(),
            entries: Vec::new(),
            registration_serial: 0,
            free_vt_ids: Vec::new(),
            pending_direct: VecDeque::new(),
            priority_svt_tiles: VecDeque::new(),
            vtex_cache_dir,
            pools: [pool_color, pool_normal, pool_linear],
            _placeholder_white: placeholder_white,
            _placeholder_normal: placeholder_normal,
            _placeholder_orm: placeholder_orm,
            placeholder_white_slot,
            placeholder_normal_slot,
            placeholder_orm_slot,
            vt_table_buf,
            dirty_vt_descs: BTreeSet::new(),
            svt_page_table_buf,
            svt_page_table_cpu: vec![0u32; Self::SVT_PAGE_TABLE_CAPACITY],
            dirty_pt_vts: BTreeSet::new(),
            runtime_refresh: BTreeSet::new(),
            page_ranges: crate::paging::TableRanges::new(Self::SVT_PAGE_TABLE_CAPACITY as u32),
            stats: SvtRuntimeStats {
                tiles_capacity: total_cap,
                ..Default::default()
            },
        })
    }

    pub fn len(&self) -> usize {
        self.asset_to_vt.len()
    }

    pub fn is_empty(&self) -> bool {
        self.asset_to_vt.is_empty()
    }

    /// Shader indirection through the VT descriptor table bypasses RDG images.
    pub(crate) fn declare_resources(
        &self,
        frame: &mut engine_rhi_vulkan::ResourceFrame,
    ) -> Result<()> {
        let site = engine_rhi_vulkan::ResourceSite::new(
            "TextureStreaming",
            "VT descriptor table",
            "Graphics",
        );
        for entry in self.entries.iter().flatten() {
            frame.sampled_slot(entry.desc.physical_slot, site)?;
        }
        frame.buffer(self.vt_table_buf.handle, site, false)?;
        frame.buffer(self.svt_page_table_buf.handle, site, false)?;
        Ok(())
    }
    pub fn table_bda(&self) -> u64 {
        self.vt_table_buf.device_address
    }

    pub fn page_table_bda(&self) -> u64 {
        self.svt_page_table_buf.device_address
    }

    fn allocate_id(&mut self) -> Option<u32> {
        if let Some(reused) = self.free_vt_ids.pop() {
            Some(reused)
        } else {
            if self.entries.len() >= Self::MAX_VIRTUAL_TEXTURES {
                return None;
            }
            let idx = self.entries.len() as u32;
            self.entries.push(None);
            Some(idx)
        }
    }

    /// Register a generated tile source. It shares descriptors, root pinning,
    /// feedback and ancestor fallback with baked textures, with a separate budget.
    pub fn register_runtime_texture(
        &mut self,
        id: AssetId,
        width: u32,
        height: u32,
        usage: TextureUsage,
        srgb: bool,
        produce: RuntimeTileProducer,
    ) -> Result<u32> {
        let mips = SvtMipDesc::pyramid(width, height)?;
        anyhow::ensure!(
            usage != TextureUsage::LutPalette,
            "lookup tables require direct textures"
        );
        anyhow::ensure!(
            !self.asset_to_vt.contains_key(&(id, usage)),
            "texture already registered"
        );
        let mut flags = match usage {
            TextureUsage::NormalMap => VT_FLAG_NORMAL_MAP,
            role if role.is_color() && srgb => VT_FLAG_SRGB,
            _ => 0,
        };
        let format = if !self.device.supports_bc_compression {
            CompressedFormat::Rgba8Unorm
        } else if flags & VT_FLAG_NORMAL_MAP != 0 {
            flags |= VT_FLAG_BC5;
            CompressedFormat::Bc5Unorm
        } else if flags & VT_FLAG_SRGB != 0 {
            flags |= VT_FLAG_HW_SRGB;
            CompressedFormat::Bc7Srgb
        } else {
            CompressedFormat::Bc7Unorm
        };
        let vt_id = self
            .allocate_id()
            .ok_or_else(|| anyhow::anyhow!("VT descriptor table full"))?;
        let source = TileSource::Runtime {
            mips,
            format,
            produce,
        };
        self.register_tiles(id, vt_id, usage, flags, source, [0; 16])
    }

    fn register_tiles(
        &mut self,
        id: AssetId,
        vt_id: u32,
        usage: TextureUsage,
        flags: u32,
        source: TileSource,
        response: [u16; 16],
    ) -> Result<u32> {
        let mips = source.mips();
        let root_mip = mips.len() as u32 - 1;
        let page_count = mips[root_mip as usize].first_tile_index + 1;
        let Some(page_base) = self.page_ranges.reserve(page_count) else {
            self.free_vt_ids.push(vt_id);
            anyhow::bail!(
                "no contiguous slice of {page_count} VT pages ({} of {} entries in use)",
                self.page_ranges.used(),
                Self::SVT_PAGE_TABLE_CAPACITY
            );
        };
        self.dirty_pt_vts.insert(vt_id);
        let pool_kind = match usage {
            TextureUsage::NormalMap => PoolKind::NormalBc5,
            role if role.is_color() && flags & VT_FLAG_SRGB != 0 => PoolKind::ColorSrgb,
            _ => PoolKind::LinearUnorm,
        };
        let pool = &self.pools[pool_kind as usize];
        self.priority_svt_tiles
            .push_front(pack_svt_tile_key(vt_id, root_mip, 0, 0));
        if root_mip > 0 && pool.free_tiles.len() > pool.capacity as usize / 2 {
            let m = mips[root_mip as usize - 1];
            for y in 0..m.tiles_y {
                for x in 0..m.tiles_x {
                    self.priority_svt_tiles
                        .push_back(pack_svt_tile_key(vt_id, root_mip - 1, x, y));
                }
            }
        }
        let desc = GpuVtDescriptor {
            physical_slot: pool.atlas_slot,
            width: mips[0].width,
            height: mips[0].height,
            mip_levels: root_mip + 1,
            vt_page_base: page_base,
            cutoff: u32::from(usage.cutoff()),
            _pad: 0,
            response,
            flags: pack_vt_flags(
                flags | VT_FLAG_TILED_SVT | VT_FLAG_RESIDENT,
                pool.tiles_per_row,
                vt_id,
            ),
        };
        self.registration_serial += 1;
        self.entries[vt_id as usize] = Some(VirtualTextureEntry {
            registered: self.registration_serial,
            backing: VtBacking::Tiled {
                pool: pool_kind,
                source,
                page_base,
                page_count,
            },
            desc,
        });
        self.asset_to_vt.insert((id, usage), vt_id);
        self.dirty_vt_descs.insert(vt_id);
        Ok(vt_id)
    }

    /// Resolve a logical `(AssetId, TextureUsage)` into a `vt_id` (`0..MAX_VIRTUAL_TEXTURES`).
    /// - Small textures (`<= 128×128`) or `LutPalette` register as direct bindless `GpuImage`s.
    /// - Large textures (`> 128px`) register into the real compressed BC7/BC5 SVT engine with
    ///   a collision-free mip-pyramid page table slice and a permanently pinned `1×1` Root Tile!
    pub fn resolve_or_upload(
        &mut self,
        id: AssetId,
        assets: &AssetRegistry,
        usage: TextureUsage,
    ) -> Result<u32> {
        if let Some(&vt_id) = self.asset_to_vt.get(&(id, usage)) {
            return Ok(vt_id);
        }
        let Some(tex) = assets.get(AssetHandle::<TextureAsset>::new(id)) else {
            return Ok(u32::MAX);
        };

        let (mut compressed, cache_hit) = load_or_compress_texture(
            &tex,
            usage,
            self.device.supports_bc_compression,
            self.vtex_cache_dir.as_deref(),
        )?;
        let Some(vt_id) = self.allocate_id() else {
            return Ok(u32::MAX);
        };
        if cache_hit {
            self.stats.vtex_cache_hits += 1;
        } else {
            self.stats.vtex_cache_misses += 1;
        }

        let mut base_flags = 0u32;
        if usage.is_color() && tex.srgb {
            base_flags |= VT_FLAG_SRGB;
        }
        if usage == TextureUsage::NormalMap {
            base_flags |= VT_FLAG_NORMAL_MAP;
        }
        if usage == TextureUsage::LutPalette {
            base_flags |= VT_FLAG_UV_LUT;
        }
        let extra_fmt_flags = match compressed.format {
            CompressedFormat::Rgba8Unorm => 0,
            CompressedFormat::Bc7Srgb => VT_FLAG_HW_SRGB,
            CompressedFormat::Bc7Unorm => 0,
            CompressedFormat::Bc5Unorm => VT_FLAG_BC5,
        };

        if let Some(svt) = compressed.tiled_svt.take() {
            return self.register_tiles(
                id,
                vt_id,
                usage,
                base_flags | extra_fmt_flags,
                TileSource::Baked(svt),
                compressed.response,
            );
        }

        // Direct small texture (`<= 128×128` or `LutPalette`) uploaded via Transfer Queue DMA!
        let vk_format = match compressed.format {
            CompressedFormat::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
            CompressedFormat::Bc7Srgb => vk::Format::BC7_SRGB_BLOCK,
            CompressedFormat::Bc7Unorm => vk::Format::BC7_UNORM_BLOCK,
            CompressedFormat::Bc5Unorm => vk::Format::BC5_UNORM_BLOCK,
        };
        let mip_levels = compressed.mips.len().max(1) as u32;
        let img = GpuImage::new_2d(
            Arc::clone(&self.device),
            MemoryClass::Texture,
            &tex.name,
            compressed.width,
            compressed.height,
            vk_format,
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::COLOR,
            mip_levels,
        )?;
        let target_slot = self
            .bindless
            .register_sampled_image(img.view, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        let placeholder_slot = match usage {
            TextureUsage::NormalMap => self.placeholder_normal_slot,
            TextureUsage::LinearData => self.placeholder_orm_slot,
            TextureUsage::Color | TextureUsage::Cutout(_) | TextureUsage::LutPalette => {
                self.placeholder_white_slot
            }
        };
        let target_flags = pack_vt_flags(base_flags | extra_fmt_flags | VT_FLAG_RESIDENT, 0, vt_id);
        let desc = GpuVtDescriptor {
            physical_slot: placeholder_slot,
            width: tex.width,
            height: tex.height,
            mip_levels,
            vt_page_base: 0,
            cutoff: u32::from(usage.cutoff()),
            _pad: 0,
            response: compressed.response,
            flags: pack_vt_flags(base_flags, 0, vt_id),
        };
        let img_handle = img.handle;
        self.registration_serial += 1;
        self.entries[vt_id as usize] = Some(VirtualTextureEntry {
            registered: self.registration_serial,
            backing: VtBacking::Direct {
                image: img,
                target_slot,
            },
            desc,
        });
        self.asset_to_vt.insert((id, usage), vt_id);
        self.dirty_vt_descs.insert(vt_id);
        self.pending_direct.push_back(PendingDirectUpload {
            vt_id,
            target_slot,
            image: img_handle,
            target_flags,
            compressed,
        });
        Ok(vt_id)
    }

    /// Refresh resident runtime tiles in place as new data becomes available.
    /// Offscreen pages need no work until they are requested again.
    pub fn invalidate_runtime_texture(&mut self, id: AssetId, usage: TextureUsage) {
        let Some(&vt_id) = self.asset_to_vt.get(&(id, usage)) else {
            return;
        };
        let Some(entry) = &self.entries[vt_id as usize] else {
            return;
        };
        let VtBacking::Tiled {
            pool,
            source: TileSource::Runtime { .. },
            ..
        } = &entry.backing
        else {
            return;
        };
        for &key in self.pools[*pool as usize].resident.keys() {
            if unpack_svt_tile_key(key).is_some_and(|(v, _, _, _)| v == vt_id)
                && self.runtime_refresh.insert(key)
            {
                self.priority_svt_tiles.push_back(key);
            }
        }
    }

    /// Runtime producers have independent owners and may share a material binding.
    pub(crate) fn release_asset(&mut self, id: AssetId, usage: TextureUsage, timeline: u64) {
        if let Some(&vt) = self.asset_to_vt.get(&(id, usage))
            && let Some(entry) = &self.entries[vt as usize]
            && !matches!(
                entry.backing,
                VtBacking::Tiled {
                    source: TileSource::Runtime { .. },
                    ..
                }
            )
        {
            self.unload_texture(id, usage, timeline);
        }
    }

    /// Safely retire & unload a registered texture using timeline-gated `DeferredDeletionQueue`
    /// and `BindlessHeap::retire_sampled_image` (zero GPU use-after-free!).
    pub fn unload_texture(&mut self, id: AssetId, usage: TextureUsage, retire_timeline: u64) {
        let Some(vt_id) = self.asset_to_vt.remove(&(id, usage)) else {
            return;
        };
        let Some(entry) = self.entries.get_mut(vt_id as usize).and_then(Option::take) else {
            return;
        };
        self.pending_direct.retain(|p| p.vt_id != vt_id);
        let unrelated = |k: &u32| unpack_svt_tile_key(*k).is_none_or(|(v, _, _, _)| v != vt_id);
        self.priority_svt_tiles.retain(unrelated);
        self.runtime_refresh.retain(unrelated);
        self.dirty_pt_vts.remove(&vt_id);
        self.dirty_vt_descs.insert(vt_id);
        match entry.backing {
            VtBacking::Direct { image, target_slot } => {
                self.bindless
                    .retire_sampled_image(target_slot, retire_timeline);
                self.deletions.push(retire_timeline, image);
            }
            VtBacking::Tiled {
                pool,
                page_base,
                page_count,
                ..
            } => {
                let p = &mut self.pools[pool as usize];
                let keys_to_free: Vec<u32> = p
                    .resident
                    .keys()
                    .copied()
                    .filter(|&k| unpack_svt_tile_key(k).is_some_and(|(v, _, _, _)| v == vt_id))
                    .collect();
                for k in keys_to_free {
                    p.pinned.remove(&k);
                    if let Some(lease) = p.resident.remove(&k) {
                        if let Some((_, mip, _, _)) = unpack_svt_tile_key(k) {
                            p.lru.remove(k, mip, lease.last_used_timeline);
                        }
                        p.free_tiles.push(lease.physical_page);
                    }
                }
                let start = page_base as usize;
                let end = (start + page_count as usize).min(self.svt_page_table_cpu.len());
                self.svt_page_table_cpu[start..end].fill(0);
                self.page_ranges.release(page_base, page_count);
            }
        }
        self.free_vt_ids.push(vt_id);
    }

    /// Top-down DP rebuild of `vt_id`'s mip-pyramid page table slice (`max_mip -> 0`):
    /// guarantees EVERY entry resolves in 1 BDA load to either the exact resident tile
    /// or its nearest resident coarse ancestor (all the way up to the locked 1×1 Root Tile)!
    fn rebuild_vt_page_table_slice(&mut self, vt_id: u32) -> Option<(u32, u32)> {
        let entry = self.entries.get(vt_id as usize)?.as_ref()?;
        let VtBacking::Tiled {
            pool,
            source,
            page_base,
            page_count,
        } = &entry.backing
        else {
            return None;
        };
        let p = &self.pools[*pool as usize];
        let base = *page_base as usize;
        let mip_cnt = source.mips().len();
        let mut blending = false;
        for m in (0..mip_cnt).rev() {
            let cur = source.mips()[m];
            let cur_off = base + cur.first_tile_index as usize;
            let parent_desc = source.mips().get(m + 1);
            for ty in 0..cur.tiles_y {
                for tx in 0..cur.tiles_x {
                    let key = pack_svt_tile_key(vt_id, m as u32, tx, ty);
                    let dst = cur_off + (ty * cur.tiles_x + tx) as usize;
                    let val = if let Some(lease) = p.resident.get(&key) {
                        let ptx = lease.physical_page % p.tiles_per_row;
                        let pty = lease.physical_page / p.tiles_per_row;
                        let page = pack_svt_page_entry(ptx, pty, m as u32);
                        if matches!(source, TileSource::Baked(_)) {
                            let entry = advance_refinement(self.svt_page_table_cpu[dst], page);
                            blending |= (entry >> FADE_SHIFT) != 0;
                            entry
                        } else {
                            // Runtime producers replace content in place and
                            // have their own update semantics.
                            page
                        }
                    } else if let Some(par) = parent_desc {
                        let ptx = (tx >> 1).min(par.tiles_x - 1);
                        let pty = (ty >> 1).min(par.tiles_y - 1);
                        let par_idx = base
                            + par.first_tile_index as usize
                            + (pty * par.tiles_x + ptx) as usize;
                        self.svt_page_table_cpu[par_idx]
                    } else {
                        0
                    };
                    self.svt_page_table_cpu[dst] = val;
                }
            }
        }
        if blending {
            self.dirty_pt_vts.insert(vt_id);
        }
        Some((*page_base, *page_count))
    }

    /// Process pending direct texture uploads + priority Root Tiles + GPU-deduplicated SVT tile
    /// feedback, staging all tile images and atomic `GpuOnly` page-table/descriptor table patches
    /// into `StagingRingBuffer`!
    pub fn tick_svt_feedback_and_uploads(
        &mut self,
        feedback_keys: &[(u32, u32)],
        feedback_serial: u64,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        completed_tl: u64,
        budgets: PageBudgets,
    ) -> Result<(Vec<StagingCopyCmd>, Vec<StagingImageCopyCmd>)> {
        let mut buf_copies: Vec<StagingCopyCmd> = Vec::new();
        let mut img_copies: Vec<StagingImageCopyCmd> = Vec::new();
        let mut staged_any = false;

        // 1. Drain direct small textures (`old_layout = UNDEFINED` -> Dedicated Transfer Queue)
        while let Some(front) = self.pending_direct.front() {
            let Some(alloc) = staging.allocate_and_write(&front.compressed.data, 16)? else {
                break;
            };
            staged_any = true;
            let up = self.pending_direct.pop_front().unwrap();
            let regions: Vec<StagingImageRegion> = up
                .compressed
                .mips
                .iter()
                .enumerate()
                .map(|(mip_idx, m)| StagingImageRegion {
                    buffer_offset: alloc.offset + m.byte_offset,
                    mip_level: mip_idx as u32,
                    dst_offset: [0, 0, 0],
                    extent: vk::Extent3D {
                        width: m.width.max(1),
                        height: m.height.max(1),
                        depth: 1,
                    },
                })
                .collect();
            let mip_levels = regions.len().max(1) as u32;
            img_copies.push(StagingImageCopyCmd {
                src_buffer: alloc.buffer,
                dst_image: up.image,
                mip_levels,
                old_layout: vk::ImageLayout::UNDEFINED,
                regions,
            });
            if let Some(Some(entry)) = self.entries.get_mut(up.vt_id as usize) {
                entry.desc.physical_slot = up.target_slot;
                entry.desc.flags = up.target_flags;
                self.dirty_vt_descs.insert(up.vt_id);
            }
        }

        // 2. Process mandatory Root/Prefetch tiles + GPU-deduplicated feedback tile requests
        let mut pool_regions: [Vec<StagingImageRegion>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut uploaded_tiles = 0u32;
        self.stats.misses = 0;
        self.stats.evicted = 0;
        let mut runtime_tiles = 0u32;

        // Build unified request stream: priority root tiles first (pinned), then GPU feedback keys
        let mut candidate_keys: Vec<(u32, bool)> =
            Vec::with_capacity(self.priority_svt_tiles.len() + feedback_keys.len());
        while let Some(k) = self.priority_svt_tiles.pop_front() {
            candidate_keys.push((k, true));
        }
        for &(k, _) in feedback_keys {
            if k != 0 {
                candidate_keys.push((k, false));
            }
        }

        let mut defer_priority: Vec<u32> = Vec::new();
        for (key, is_priority) in candidate_keys {
            let Some((vt_id, mip, tx, ty)) = unpack_svt_tile_key(key) else {
                continue;
            };
            let Some(Some(entry)) = self.entries.get(vt_id as usize) else {
                continue;
            };
            let VtBacking::Tiled { pool, source, .. } = &entry.backing else {
                continue;
            };
            if !is_priority && entry.registered > feedback_serial {
                continue;
            }
            let pool_idx = *pool as usize;
            let root_mip = source.mips().len() as u32 - 1;
            let pin_this = mip == root_mip;

            let refresh = self.runtime_refresh.contains(&key);
            if !refresh && let Some(lease) = self.pools[pool_idx].resident.get_mut(&key) {
                let previous = std::mem::replace(&mut lease.last_used_timeline, cur_tl);
                if !pin_this {
                    self.pools[pool_idx]
                        .lru
                        .touch(key, mip, Some(previous), cur_tl);
                }
                if !is_priority {
                    self.stats.cache_hits += 1;
                }
                continue;
            }

            self.stats.misses += u32::from(!is_priority);
            let runtime = matches!(source, TileSource::Runtime { .. });
            let full = if runtime {
                runtime_tiles >= budgets.runtime_texture_uploads
            } else {
                uploaded_tiles - runtime_tiles >= budgets.texture_uploads
            };
            if (!pin_this || refresh) && full {
                if is_priority {
                    defer_priority.push(key);
                }
                continue;
            }

            let Some(tile_bytes) = source.tile(mip, tx, ty) else {
                if is_priority {
                    defer_priority.push(key);
                }
                continue;
            };
            // Leave room for all modified page tables, including alignment and one ring wrap.
            let reserve =
                (Self::SVT_PAGE_TABLE_CAPACITY * 8 + Self::MAX_VIRTUAL_TEXTURES * 64) as u64;
            if staging.available_bytes() < reserve + 2 * tile_bytes.len() as u64 {
                if is_priority {
                    defer_priority.push(key);
                }
                continue;
            }
            let oldest = if pin_this {
                completed_tl
            } else {
                completed_tl.min(cur_tl.saturating_sub(TILE_GRACE))
            };
            let existing = self.pools[pool_idx].resident.get(&key).copied();
            let Some((phys_tile, evicted_vt)) = existing
                .map(|p| (p.physical_page, None))
                .or_else(|| self.pools[pool_idx].alloc_or_evict(oldest))
            else {
                if is_priority {
                    defer_priority.push(key);
                }
                continue;
            };
            if let Some(ev) = evicted_vt {
                self.stats.evicted += 1;
                self.dirty_pt_vts.insert(ev);
            }
            let Some(alloc) = staging.allocate_and_write(&tile_bytes, 16)? else {
                if existing.is_none() {
                    self.pools[pool_idx].free_tiles.push(phys_tile);
                }
                if is_priority {
                    defer_priority.push(key);
                }
                continue;
            };
            staged_any = true;

            let tpr = self.pools[pool_idx].tiles_per_row;
            let atlas_x = ((phys_tile % tpr) * SVT_TILE_STRIDE) as i32;
            let atlas_y = ((phys_tile / tpr) * SVT_TILE_STRIDE) as i32;
            pool_regions[pool_idx].push(StagingImageRegion {
                buffer_offset: alloc.offset,
                mip_level: 0,
                dst_offset: [atlas_x, atlas_y, 0],
                extent: vk::Extent3D {
                    width: SVT_TILE_STRIDE,
                    height: SVT_TILE_STRIDE,
                    depth: 1,
                },
            });

            self.runtime_refresh.remove(&key);
            self.pools[pool_idx].resident.insert(
                key,
                PageLease {
                    physical_page: phys_tile,
                    unit_id: key,
                    last_used_timeline: cur_tl,
                },
            );
            if pin_this {
                self.pools[pool_idx].pinned.insert(key);
            } else {
                self.pools[pool_idx].lru.touch(
                    key,
                    mip,
                    existing.map(|p| p.last_used_timeline),
                    cur_tl,
                );
            }
            self.dirty_pt_vts.insert(vt_id);
            uploaded_tiles += 1;
            runtime_tiles += u32::from(runtime);
        }
        for k in defer_priority.into_iter().rev() {
            self.priority_svt_tiles.push_front(k);
        }

        for (pool_idx, regions) in pool_regions.into_iter().enumerate() {
            if !regions.is_empty() {
                img_copies.push(StagingImageCopyCmd {
                    src_buffer: staging.buffer.handle,
                    dst_image: self.pools[pool_idx].atlas.handle,
                    mip_levels: 1,
                    old_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    regions,
                });
            }
        }

        // 3. Top-down DP rebuild + atomic Transfer DMA upload of every modified VT page-table slice!
        // Persisted in `self.dirty_pt_vts` so transient staging-ring pressure can never drop a page-table update.
        let pending_pts = std::mem::take(&mut self.dirty_pt_vts);
        for vt_id in pending_pts {
            if let Some((base, count)) = self.rebuild_vt_page_table_slice(vt_id) {
                let slice = &self.svt_page_table_cpu[base as usize..(base + count) as usize];
                let bytes: &[u8] = bytemuck::cast_slice(slice);
                if let Some(alloc) = staging.allocate_and_write(bytes, 16)? {
                    staged_any = true;
                    buf_copies.push(StagingCopyCmd {
                        src_buffer: alloc.buffer,
                        src_offset: alloc.offset,
                        dst_buffer: self.svt_page_table_buf.handle,
                        dst_offset: (base as u64) * 4,
                        size: alloc.size,
                    });
                } else {
                    self.dirty_pt_vts.insert(vt_id);
                }
            }
        }

        // 4. Atomic Transfer DMA upload of dirty `GpuVtDescriptor` slots into `GpuOnly` `vt_table_buf`!
        let dirty_descs = std::mem::take(&mut self.dirty_vt_descs);
        for vt_id in dirty_descs {
            let desc = self
                .entries
                .get(vt_id as usize)
                .and_then(|o| o.as_ref())
                .map(|e| e.desc)
                .unwrap_or(GpuVtDescriptor {
                    physical_slot: u32::MAX,
                    ..Default::default()
                });
            if let Some(alloc) = staging.allocate_and_write(bytemuck::bytes_of(&desc), 16)? {
                staged_any = true;
                buf_copies.push(StagingCopyCmd {
                    src_buffer: alloc.buffer,
                    src_offset: alloc.offset,
                    dst_buffer: self.vt_table_buf.handle,
                    dst_offset: (vt_id as u64) * (std::mem::size_of::<GpuVtDescriptor>() as u64),
                    size: alloc.size,
                });
            } else {
                self.dirty_vt_descs.insert(vt_id);
            }
        }

        if staged_any {
            staging.mark_submitted(cur_tl);
        }

        // Full but cold caches must not force permanently blurry mips.
        self.stats.residency_mip_bias = self
            .pools
            .iter_mut()
            .map(|p| p.update_residency(cur_tl))
            .fold(0.0f32, f32::max);
        self.stats.runtime_tiles_uploaded = runtime_tiles;
        self.stats.tiles_resident = self.pools.iter().map(|p| p.resident.len() as u32).sum();
        self.stats.tiles_uploaded_this_frame = uploaded_tiles;
        self.stats.feedback_unique_requests = feedback_keys.len() as u32;

        Ok((buf_copies, img_copies))
    }
}

fn create_1x1_placeholder(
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
        vk::BufferUsageFlags::TRANSFER_SRC,
        MemoryLocation::CpuToGpu,
    )?;
    stage.write_mapped(0, &rgba)?;
    let img = GpuImage::new_2d(
        Arc::clone(device),
        MemoryClass::Texture,
        name,
        1,
        1,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
        vk::ImageAspectFlags::COLOR,
        1,
    )?;
    device.immediate_submit(|cmd| {
        let b1 = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .image(img.handle)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })];
        let reg = [vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_extent(vk::Extent3D {
                width: 1,
                height: 1,
                depth: 1,
            })];
        let b2 = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(
                vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::FRAGMENT_SHADER,
            )
            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(img.handle)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })];
        unsafe {
            device.device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&b1),
            );
            device.device.cmd_copy_buffer_to_image(
                cmd,
                stage.handle,
                img.handle,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &reg,
            );
            device.device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&b2),
            );
        }
    })?;
    let slot = bindless.register_sampled_image(img.view, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    Ok((img, slot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refinement_follows_mips_and_finishes_without_retaining_a_physical_slot() {
        let coarse = pack_svt_page_entry(15, 23, 4);
        let fine = pack_svt_page_entry(22, 1, 0);
        assert_eq!(advance_refinement(0, fine), fine);
        assert_eq!(advance_refinement(fine, coarse), coarse);
        let mut entry = coarse;
        for remaining in (0..FADE_STEPS).rev() {
            entry = advance_refinement(entry, fine);
            assert_eq!(entry & ((1 << PRIOR_MIP_SHIFT) - 1), fine);
            assert_eq!(entry >> FADE_SHIFT, remaining);
            if remaining > 0 {
                assert_eq!((entry >> PRIOR_MIP_SHIFT) & 15, 4);
            }
        }
        assert_eq!(entry, fine);
        let halfway = advance_refinement(coarse, pack_svt_page_entry(3, 4, 2));
        assert_eq!(
            advance_refinement(halfway, fine),
            advance_refinement(coarse, fine)
        );
        assert_eq!(advance_refinement(halfway, coarse), coarse);
    }

    #[test]
    fn cold_cache_recovers_detail_and_pinned_pages_do_not_add_bias() {
        assert!(next_bias(0.0, 100, 4, 100) > 0.0);
        assert!(next_bias(1.0, 30, 4, 100) < 1.0);
        assert_eq!(next_bias(1.0, 100, 70, 100), 0.0);
    }

    #[test]
    fn runtime_tiles_share_root_fallback_and_refresh_without_reallocating() -> Result<()> {
        let device = VulkanDevice::new(false)?;
        let heap = BindlessHeap::new(device.clone())?;
        let mut staging = StagingRingBuffer::new(device.clone(), 4 << 20)?;
        let mut vt = VirtualTextureSystem::new(device, heap, Default::default(), None)?;
        let id = AssetId::from_path("test/runtime");
        let usage = TextureUsage::LinearData;
        let slot = vt.register_runtime_texture(
            id,
            256,
            256,
            usage,
            false,
            Box::new(|req| Some(vec![0; req.format.svt_tile_bytes()])),
        )?;
        let mut budgets = PageBudgets {
            runtime_texture_uploads: 0,
            ..Default::default()
        };
        let tick =
            |vt: &mut VirtualTextureSystem, staging: &mut StagingRingBuffer, frame, budgets| {
                vt.tick_svt_feedback_and_uploads(
                    &[],
                    vt.registration_serial,
                    staging,
                    frame,
                    frame - 1,
                    budgets,
                )
            };
        let (_, images) = tick(&mut vt, &mut staging, 1, budgets)?;
        assert_eq!(images[0].regions.len(), 1);
        let root = vt.svt_page_table_cpu[4];
        assert_ne!(root, 0);
        assert_eq!(&vt.svt_page_table_cpu[..4], &[root; 4]);
        budgets.runtime_texture_uploads = 4;
        tick(&mut vt, &mut staging, 2, budgets)?;
        let pages = vt.svt_page_table_cpu[..5].to_vec();
        assert!(pages[..4].iter().all(|&p| p != root));
        vt.invalidate_runtime_texture(id, usage);
        budgets.runtime_texture_uploads = 5;
        let (_, images) = tick(&mut vt, &mut staging, 3, budgets)?;
        assert_eq!(images[0].regions.len(), 5);
        assert_eq!(&vt.svt_page_table_cpu[..5], &pages);
        vt.unload_texture(id, usage, 3);
        assert!(vt.entries[slot as usize].is_none());
        assert_eq!(vt.page_ranges.used(), 0);
        let retired = vt.registration_serial;
        let replacement = AssetId::from_path("test/new-owner");
        let next = vt.register_runtime_texture(
            replacement,
            8192,
            1,
            usage,
            false,
            Box::new(|req| Some(vec![0; req.format.svt_tile_bytes()])),
        )?;
        assert_eq!(next, slot);
        let wanted = [(pack_svt_tile_key(next, 0, 63, 0), 1)];
        vt.tick_svt_feedback_and_uploads(&wanted, retired, &mut staging, 4, 3, budgets)?;
        let pool = PoolKind::LinearUnorm as usize;
        assert!(!vt.pools[pool].resident.contains_key(&wanted[0].0));
        let resident = vt.svt_page_table_cpu[63];
        assert_ne!(resident, 0);
        vt.tick_svt_feedback_and_uploads(
            &wanted,
            vt.registration_serial,
            &mut staging,
            5,
            4,
            budgets,
        )?;
        assert!(vt.pools[pool].resident.contains_key(&wanted[0].0));
        assert_ne!(vt.svt_page_table_cpu[63], resident);
        assert_ne!(vt.svt_page_table_cpu[63], vt.svt_page_table_cpu[31]);

        Ok(())
    }

    #[test]
    fn svt_tile_key_covers_wide_and_tall_pages_and_reserves_zero() {
        assert_eq!(unpack_svt_tile_key(0), None);
        assert_eq!(unpack_svt_tile_key(u32::MAX), None);
        assert_eq!(pack_svt_tile_key(2048, 0, 0, 0), 0);
        assert_eq!(pack_svt_tile_key(0, 16, 0, 0), 0);
        assert_eq!(pack_svt_tile_key(0, 0, 128, 0), 0);
        assert_eq!(pack_svt_tile_key(0, 0, 0, 128), 0);
        for extent in [1, 128, 129, 4096, 4097, 8192, 16_384] {
            let mips = SvtMipDesc::pyramid(extent, extent).unwrap();
            assert!(
                mips.last().unwrap().first_tile_index
                    < VirtualTextureSystem::SVT_PAGE_TABLE_CAPACITY as u32
            );
            for (level, m) in mips.iter().enumerate() {
                for y in 0..m.tiles_y {
                    for x in 0..m.tiles_x {
                        let p = (2047, level as u32, x, y);
                        assert_eq!(
                            unpack_svt_tile_key(pack_svt_tile_key(p.0, p.1, x, y)),
                            Some(p)
                        );
                    }
                }
            }
        }
        assert!(SvtMipDesc::pyramid(16385, 1).is_err());
        assert!(SvtMipDesc::pyramid(0, 128).is_err());
        for &(vt, mip, tx, ty) in &[
            (0u32, 0u32, 0u32, 0u32),
            (0, 0, 1, 0),
            (1, 3, 7, 15),
            (2047, 5, 31, 31),
            (1, 0, 32, 0),
            (0, 0, 0, 63),
            (2047, 7, 127, 127),
        ] {
            let k = pack_svt_tile_key(vt, mip, tx, ty);
            assert_ne!(
                k, 0,
                "tile key must never collide with empty hash sentinel 0"
            );
            assert_eq!(unpack_svt_tile_key(k), Some((vt, mip, tx, ty)));
        }
    }
}
