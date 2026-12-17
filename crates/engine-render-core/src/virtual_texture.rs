//! Bindless direct textures and tiled virtual textures. A descriptor owns a
//! linear page-table slice. Every logical tile resolves to a resident page
//! or its closest resident ancestor in the same physical format pool.
//!
//! Registration retains a pinned root and a file directory for baked data,
//! or a callback for a runtime producer. `reads` owns worker tickets and
//! decoded bytes. `upload` publishes tiles and table changes in the same
//! transfer batch. Refinement resolves the old mip through the live table.
mod reads;
mod upload;
pub use reads::TileIoStats;
use reads::TileReads;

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

/// Retired GPU demand and the consuming simulation frame.
pub struct TileFeedback<'a> {
    pub keys: &'a [(u32, u32)],
    /// Registration serial saved when the GPU produced these requests.
    pub serial: u64,
    /// Consumer frame, independent of the GPU submission timeline.
    pub frame: u64,
}

/// Render-thread owner of descriptors, physical leases and upload publication.
pub struct VirtualTextureSystem {
    device: Arc<VulkanDevice>,
    bindless: Arc<BindlessHeap>,
    deletions: Arc<DeferredDeletionQueue>,
    asset_to_vt: HashMap<(AssetId, TextureUsage), u32>,
    entries: Vec<Option<VirtualTextureEntry>>,
    free_vt_ids: Vec<u32>,
    pending_direct: VecDeque<PendingDirectUpload>,
    /// Pinned roots, runtime invalidations and optional coarse prefetch.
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
    reads: TileReads,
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
        io: &engine_jobs::io::IoPool,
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
            reads: TileReads::new(io),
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

    pub fn io_stats(&self) -> TileIoStats {
        self.reads.stats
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
        if let TileSource::Baked(t) = &source {
            self.reads.stats.source_bytes += t.resident_bytes();
            self.reads.stats.full_tile_bytes +=
                u64::from(t.total_tiles) * u64::from(t.tile_byte_size);
            self.reads.stats.startup_bytes += t.startup_bytes();
        }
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

    /// Resolve a logical image and role. Palettes and images fitting in
    /// one tile use a dedicated texture. Larger images share an atlas and
    /// retain a pinned root even when optional detail cannot be read.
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
        if let VtBacking::Tiled {
            source: TileSource::Baked(t),
            ..
        } = &entry.backing
        {
            self.reads.retire(entry.registered);
            self.reads.stats.source_bytes -= t.resident_bytes();
            self.reads.stats.full_tile_bytes -=
                u64::from(t.total_tiles) * u64::from(t.tile_byte_size);
        }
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

    /// Walk coarse to fine. A missing child inherits the nearest live
    /// ancestor including its refinement state in one page-table lookup.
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
mod tests;
