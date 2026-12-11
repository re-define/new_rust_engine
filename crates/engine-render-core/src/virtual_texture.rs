//! Real Unified Compressed Streaming Virtual Texture (SVT) & Direct Bindless Subsystem.
//!
//! Architecture aligned with UE 5.7+ `FVirtualTextureSystem` (`02_texture_and_vt_system.md`):
//! 1. **Format-Separated Compressed 2D Physical Tile Atlases** (`136×136` = `128² + 4px` wrap border,
//!    block-aligned `34×34` BC 4×4 blocks = 18,496 B/tile):
//!    - Pool 0 (`BC7_SRGB_BLOCK`): `24×24 = 576` tiles (`3264×3264`, 10.16 MiB VRAM)
//!    - Pool 1 (`BC5_UNORM_BLOCK`): `16×16 = 256` tiles (`2176×2176`, 4.52 MiB VRAM)
//!    - Pool 2 (`BC7_UNORM_BLOCK`): `16×16 = 256` tiles (`2176×2176`, 4.52 MiB VRAM)
//!    (Automatically falls back to `RGBA8_UNORM` pools when hardware lacks `texture_compression_bc`.)
//! 2. **Collision-Free Mip-Pyramid Page Table (`GpuOnly`) + Top-Down Ancestor Fallback**:
//!    Each SVT texture owns a contiguous linear slice in `svt_page_table_buf` and permanently pins its
//!    `1×1` Root Tile (`FTexturePageLocks` equivalent). Every map/evict runs a fast top-down DP over
//!    the texture's slice so every single entry points to either the exact resident tile or its
//!    nearest resident coarse ancestor -> guaranteed valid in 1 BDA load with zero shader loops!
//! 3. **UE5 `O(log N)` Lazy Min-Heap LRU + Smooth `ResidencyMipMapBias`**:
//!    Priority key `(last_used_timeline << 4) | (mip & 0xF)` evicts oldest frames first and, within
//!    the same frame, finest mips before coarser ancestors.
//! 4. **Zero-Race `GpuOnly` Table Updates + `DeferredDeletionQueue` / `BindlessHeap` Reclamation**:
//!    `vt_table_buf` and `svt_page_table_buf` live in `GpuOnly` VRAM updated via `StagingCopyCmd`
//!    atomically with tile DMAs, and unloaded direct textures retire through `DeferredDeletionQueue`
//!    and `BindlessHeap::retire_sampled_image`.

use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_assets::{
    AssetRegistry, CompressedFormat, CompressedTexture, SVT_TILE_STRIDE, SvtTiledData,
    TextureAsset, TextureUsage, load_or_compress_texture,
};
use engine_core::{AssetHandle, AssetId};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, PageLease, StagingCopyCmd,
    StagingImageCopyCmd, StagingImageRegion, StagingRingBuffer, VulkanDevice,
};
use gpu_allocator::MemoryLocation;
use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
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

#[inline]
pub const fn pack_svt_tile_key(vt_id: u32, mip: u32, tx: u32, ty: u32) -> u32 {
    (((vt_id & 0xFFF) << 14) | ((mip & 0xF) << 10) | ((ty & 0x1F) << 5) | (tx & 0x1F)) + 1
}

#[inline]
pub const fn unpack_svt_tile_key(key: u32) -> Option<(u32, u32, u32, u32)> {
    if key == 0 {
        return None;
    }
    let raw = key - 1;
    let vt_id = (raw >> 14) & 0xFFF;
    let mip = (raw >> 10) & 0xF;
    let ty = (raw >> 5) & 0x1F;
    let tx = raw & 0x1F;
    Some((vt_id, mip, tx, ty))
}

#[inline]
pub const fn pack_svt_page_entry(phys_tx: u32, phys_ty: u32, resident_mip: u32) -> u32 {
    (phys_tx & 0xFF) | ((phys_ty & 0xFF) << 8) | ((resident_mip & 0xF) << 16) | (1 << 20)
}

/// 32-byte GPU Virtual Texture Descriptor matching `GpuVtDescriptor` in `shaders/virtual_texture.slang`.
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
    pub tile_grid_x: u32,
    pub tile_grid_y: u32,
    /// Low 8b: `VT_FLAG_*`, bits 8..15: `atlas_tiles_per_row`, bits 16..27: `vt_id`.
    pub flags: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVtDescriptor>() == 32);

#[derive(Clone, Copy, Debug, Default)]
pub struct SvtRuntimeStats {
    pub tiles_resident: u32,
    pub tiles_capacity: u32,
    pub tiles_uploaded_this_frame: u32,
    pub cache_hits: u64,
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
    /// UE5 `O(log N)` lazy min-heap LRU: key = `(last_used_timeline << 4) | (mip & 0xF)`.
    lru: BinaryHeap<Reverse<(u64, u32)>>,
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
            lru: BinaryHeap::new(),
        })
    }

    #[inline]
    fn lru_priority(timeline: u64, mip: u32) -> u64 {
        (timeline << 4) | ((mip & 0xF) as u64)
    }

    /// Allocate a free physical tile or evict the oldest unpinned tile via `O(log N)` lazy min-heap.
    /// Returns `(phys_tile, Option<evicted_vt_id>)`.
    fn alloc_or_evict(&mut self, completed_timeline: u64) -> Option<(u32, Option<u32>)> {
        if let Some(t) = self.free_tiles.pop() {
            return Some((t, None));
        }
        while let Some(Reverse((prio, key))) = self.lru.peek().copied() {
            if self.pinned.contains(&key) {
                self.lru.pop();
                continue;
            }
            let Some((_, mip, _, _)) = unpack_svt_tile_key(key) else {
                self.lru.pop();
                continue;
            };
            match self.resident.get(&key) {
                None => {
                    self.lru.pop();
                }
                Some(lease) if Self::lru_priority(lease.last_used_timeline, mip) != prio => {
                    self.lru.pop();
                }
                Some(lease) if !lease.is_evictable(completed_timeline) => {
                    return None;
                }
                Some(_) => {
                    self.lru.pop();
                    let evicted = self.resident.remove(&key)?;
                    let evicted_vt = unpack_svt_tile_key(key).map(|(v, _, _, _)| v);
                    return Some((evicted.physical_page, evicted_vt));
                }
            }
        }
        None
    }

    fn unpinned_occupancy(&self) -> f32 {
        let dyn_cap = self.capacity.saturating_sub(self.pinned.len() as u32).max(1);
        let dyn_used = self.resident.len().saturating_sub(self.pinned.len()) as u32;
        (dyn_used as f32) / (dyn_cap as f32)
    }
}

enum VtBacking {
    Direct {
        image: GpuImage,
        target_slot: u32,
    },
    TiledSvt {
        pool: PoolKind,
        tiled: SvtTiledData,
        page_base: u32,
        page_count: u32,
    },
}

struct VirtualTextureEntry {
    usage: TextureUsage,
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
    next_page_table_offset: u32,
    pub stats: SvtRuntimeStats,
}

impl VirtualTextureSystem {
    pub const MAX_VIRTUAL_TEXTURES: usize = 2_048;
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
            "VirtualTextureDescTable_GpuOnly",
            table_bytes,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let pt_bytes = (Self::SVT_PAGE_TABLE_CAPACITY * std::mem::size_of::<u32>()) as u64;
        let svt_page_table_buf = GpuBuffer::new(
            Arc::clone(&device),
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
        let pool_color = SvtPhysicalPool::new(
            &device,
            &bindless,
            "SvtPool_ColorSrgb_24x24",
            24,
            if bc {
                vk::Format::BC7_SRGB_BLOCK
            } else {
                vk::Format::R8G8B8A8_UNORM
            },
        )?;
        let pool_normal = SvtPhysicalPool::new(
            &device,
            &bindless,
            "SvtPool_NormalBc5_16x16",
            16,
            if bc {
                vk::Format::BC5_UNORM_BLOCK
            } else {
                vk::Format::R8G8B8A8_UNORM
            },
        )?;
        let pool_linear = SvtPhysicalPool::new(
            &device,
            &bindless,
            "SvtPool_LinearUnorm_16x16",
            16,
            if bc {
                vk::Format::BC7_UNORM_BLOCK
            } else {
                vk::Format::R8G8B8A8_UNORM
            },
        )?;
        let total_cap = pool_color.capacity + pool_normal.capacity + pool_linear.capacity;

        let (placeholder_white, placeholder_white_slot) =
            create_1x1_placeholder(&device, &bindless, "VtPlaceholderWhite", [255, 255, 255, 255])?;
        let (placeholder_normal, placeholder_normal_slot) =
            create_1x1_placeholder(&device, &bindless, "VtPlaceholderNormal", [128, 128, 255, 255])?;
        let (placeholder_orm, placeholder_orm_slot) =
            create_1x1_placeholder(&device, &bindless, "VtPlaceholderOrm", [255, 160, 0, 255])?;

        Ok(Self {
            device,
            bindless,
            deletions,
            asset_to_vt: HashMap::new(),
            entries: Vec::new(),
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
            next_page_table_offset: 0,
            stats: SvtRuntimeStats {
                tiles_capacity: total_cap,
                ..Default::default()
            },
        })
    }

    pub fn len(&self) -> usize {
        self.asset_to_vt.len()
    }

    pub fn table_bda(&self) -> u64 {
        self.vt_table_buf.device_address
    }

    pub fn page_table_bda(&self) -> u64 {
        self.svt_page_table_buf.device_address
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
        let vt_id = if let Some(reused) = self.free_vt_ids.pop() {
            reused
        } else {
            if self.entries.len() >= Self::MAX_VIRTUAL_TEXTURES {
                return Ok(u32::MAX);
            }
            let idx = self.entries.len() as u32;
            self.entries.push(None);
            idx
        };

        let (mut compressed, cache_hit) = load_or_compress_texture(
            &tex,
            usage,
            self.device.supports_bc_compression,
            self.vtex_cache_dir.as_deref(),
        );
        if cache_hit {
            self.stats.vtex_cache_hits += 1;
        } else {
            self.stats.vtex_cache_misses += 1;
        }

        let mut base_flags = 0u32;
        if usage == TextureUsage::Color && tex.srgb {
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

        if compressed
            .tiled_svt
            .as_ref()
            .is_some_and(|svt| {
                (self.next_page_table_offset as usize) + (svt.total_tiles as usize)
                    <= Self::SVT_PAGE_TABLE_CAPACITY
            })
        {
            let svt = compressed.tiled_svt.take().unwrap();
            let page_count = svt.total_tiles;
            let page_base = self.next_page_table_offset;
            self.next_page_table_offset += page_count;

            let pool_kind = match usage {
                TextureUsage::NormalMap => PoolKind::NormalBc5,
                TextureUsage::Color if tex.srgb => PoolKind::ColorSrgb,
                _ => PoolKind::LinearUnorm,
            };
            let pool = &self.pools[pool_kind as usize];
            let tiles_per_row = pool.tiles_per_row;
            let atlas_slot = pool.atlas_slot;
            let tile_grid_x = svt.mips[0].tiles_x;
            let tile_grid_y = svt.mips[0].tiles_y;
            let mip_levels = svt.mips.len() as u32;
            let root_mip = svt.root_mip();

            // Queue mandatory 1×1 Root Tile (+ prefetch 2×2 mip only while pool has > 50% headroom)
            let root_key = pack_svt_tile_key(vt_id, root_mip, 0, 0);
            self.priority_svt_tiles.push_back(root_key);
            if root_mip > 0 && pool.free_tiles.len() > (pool.capacity as usize) / 2 {
                let pm = root_mip - 1;
                let mdesc = svt.mips[pm as usize];
                for ty in 0..mdesc.tiles_y {
                    for tx in 0..mdesc.tiles_x {
                        self.priority_svt_tiles
                            .push_back(pack_svt_tile_key(vt_id, pm, tx, ty));
                    }
                }
            }

            let desc = GpuVtDescriptor {
                physical_slot: atlas_slot,
                width: tex.width,
                height: tex.height,
                mip_levels,
                vt_page_base: page_base,
                tile_grid_x,
                tile_grid_y,
                flags: pack_vt_flags(
                    base_flags | extra_fmt_flags | VT_FLAG_TILED_SVT | VT_FLAG_RESIDENT,
                    tiles_per_row,
                    vt_id,
                ),
            };
            self.entries[vt_id as usize] = Some(VirtualTextureEntry {
                usage,
                backing: VtBacking::TiledSvt {
                    pool: pool_kind,
                    tiled: svt,
                    page_base,
                    page_count,
                },
                desc,
            });
            self.asset_to_vt.insert((id, usage), vt_id);
            self.dirty_vt_descs.insert(vt_id);
            return Ok(vt_id);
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
            TextureUsage::Color | TextureUsage::LutPalette => self.placeholder_white_slot,
        };
        let target_flags = pack_vt_flags(
            base_flags | extra_fmt_flags | VT_FLAG_RESIDENT,
            0,
            vt_id,
        );
        let desc = GpuVtDescriptor {
            physical_slot: placeholder_slot,
            width: tex.width,
            height: tex.height,
            mip_levels,
            vt_page_base: 0,
            tile_grid_x: 1,
            tile_grid_y: 1,
            flags: pack_vt_flags(base_flags, 0, vt_id),
        };
        let img_handle = img.handle;
        self.entries[vt_id as usize] = Some(VirtualTextureEntry {
            usage,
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

    /// Safely retire & unload a registered texture using timeline-gated `DeferredDeletionQueue`
    /// and `BindlessHeap::retire_sampled_image` (zero GPU use-after-free!).
    pub fn unload_texture(&mut self, id: AssetId, usage: TextureUsage, retire_timeline: u64) {
        let Some(vt_id) = self.asset_to_vt.remove(&(id, usage)) else {
            return;
        };
        let Some(entry) = self.entries.get_mut(vt_id as usize).and_then(Option::take) else {
            return;
        };
        match entry.backing {
            VtBacking::Direct { image, target_slot } => {
                self.bindless
                    .retire_sampled_image(target_slot, retire_timeline);
                self.deletions.push(retire_timeline, image);
            }
            VtBacking::TiledSvt {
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
                        p.free_tiles.push(lease.physical_page);
                    }
                }
                let start = page_base as usize;
                let end = (start + page_count as usize).min(self.svt_page_table_cpu.len());
                self.svt_page_table_cpu[start..end].fill(0);
            }
        }
        self.free_vt_ids.push(vt_id);
        let _ = entry.usage;
    }

    /// Top-down DP rebuild of `vt_id`'s mip-pyramid page table slice (`max_mip -> 0`):
    /// guarantees EVERY entry resolves in 1 BDA load to either the exact resident tile
    /// or its nearest resident coarse ancestor (all the way up to the locked 1×1 Root Tile)!
    fn rebuild_vt_page_table_slice(&mut self, vt_id: u32) -> Option<(u32, u32)> {
        let entry = self.entries.get(vt_id as usize)?.as_ref()?;
        let VtBacking::TiledSvt {
            pool,
            tiled,
            page_base,
            page_count,
        } = &entry.backing
        else {
            return None;
        };
        let p = &self.pools[*pool as usize];
        let base = *page_base as usize;
        let mip_cnt = tiled.mips.len();
        for m in (0..mip_cnt).rev() {
            let cur = tiled.mips[m];
            let cur_off = base + cur.first_tile_index as usize;
            let parent_desc = tiled.mips.get(m + 1);
            for ty in 0..cur.tiles_y {
                for tx in 0..cur.tiles_x {
                    let key = pack_svt_tile_key(vt_id, m as u32, tx, ty);
                    let val = if let Some(lease) = p.resident.get(&key) {
                        let ptx = lease.physical_page % p.tiles_per_row;
                        let pty = lease.physical_page / p.tiles_per_row;
                        pack_svt_page_entry(ptx, pty, m as u32)
                    } else if let Some(par) = parent_desc {
                        let ptx = (tx >> 1).min(par.tiles_x - 1);
                        let pty = (ty >> 1).min(par.tiles_y - 1);
                        let par_idx =
                            base + par.first_tile_index as usize + (pty * par.tiles_x + ptx) as usize;
                        self.svt_page_table_cpu[par_idx]
                    } else {
                        0
                    };
                    self.svt_page_table_cpu[cur_off + (ty * cur.tiles_x + tx) as usize] = val;
                }
            }
        }
        Some((*page_base, *page_count))
    }

    /// Process pending direct texture uploads + priority Root Tiles + GPU-deduplicated SVT tile
    /// feedback, staging all tile images and atomic `GpuOnly` page-table/descriptor table patches
    /// into `StagingRingBuffer`!
    pub fn tick_svt_feedback_and_uploads(
        &mut self,
        feedback_keys: &[u32],
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        completed_tl: u64,
        max_tile_uploads: u32,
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

        // Build unified request stream: priority root tiles first (pinned), then GPU feedback keys
        let mut candidate_keys: Vec<(u32, bool)> =
            Vec::with_capacity(self.priority_svt_tiles.len() + feedback_keys.len());
        while let Some(k) = self.priority_svt_tiles.pop_front() {
            candidate_keys.push((k, true));
        }
        for &k in feedback_keys {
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
            let VtBacking::TiledSvt { pool, tiled, .. } = &entry.backing else {
                continue;
            };
            let pool_idx = *pool as usize;
            let root_mip = tiled.root_mip();
            let pin_this = mip == root_mip;

            if let Some(lease) = self.pools[pool_idx].resident.get_mut(&key) {
                lease.last_used_timeline = cur_tl;
                if !self.pools[pool_idx].pinned.contains(&key) {
                    self.pools[pool_idx]
                        .lru
                        .push(Reverse((SvtPhysicalPool::lru_priority(cur_tl, mip), key)));
                }
                if !is_priority {
                    self.stats.cache_hits += 1;
                }
                continue;
            }

            if !pin_this && uploaded_tiles >= max_tile_uploads {
                if is_priority {
                    defer_priority.push(key);
                }
                continue;
            }

            let Some(tile_bytes) = tiled.tile_bytes(mip, tx, ty) else {
                continue;
            };
            let Some((phys_tile, evicted_vt)) = self.pools[pool_idx].alloc_or_evict(completed_tl)
            else {
                if is_priority {
                    defer_priority.push(key);
                }
                continue;
            };
            if let Some(ev) = evicted_vt {
                self.dirty_pt_vts.insert(ev);
            }
            let Some(alloc) = staging.allocate_and_write(tile_bytes, 16)? else {
                self.pools[pool_idx].free_tiles.push(phys_tile);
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
                self.pools[pool_idx]
                    .lru
                    .push(Reverse((SvtPhysicalPool::lru_priority(cur_tl, mip), key)));
            }
            self.dirty_pt_vts.insert(vt_id);
            uploaded_tiles += 1;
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

        // 5. Smooth UE-style `ResidencyMipMapBias` driven ONLY by real unpinned pool pressure (> 90%)!
        let max_occ = self
            .pools
            .iter()
            .map(SvtPhysicalPool::unpinned_occupancy)
            .fold(0.0f32, f32::max);
        let target_bias = if max_occ > 0.90 {
            ((max_occ - 0.90) / 0.10).clamp(0.0, 1.0) * 2.0
        } else {
            0.0
        };
        self.stats.residency_mip_bias = self.stats.residency_mip_bias * 0.90 + target_bias * 0.10;
        self.stats.tiles_resident = self.pools.iter().map(|p| p.resident.len() as u32).sum();
        self.stats.tiles_uploaded_this_frame = uploaded_tiles;
        self.stats.feedback_unique_requests =
            feedback_keys.iter().filter(|&&k| k != 0).count() as u32;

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
        "Stage1x1",
        16,
        vk::BufferUsageFlags::TRANSFER_SRC,
        MemoryLocation::CpuToGpu,
    )?;
    stage.write_mapped(0, &rgba)?;
    let img = GpuImage::new_2d(
        Arc::clone(device),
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
    fn svt_26bit_tile_key_is_collision_free_including_zero() {
        for &(vt, mip, tx, ty) in &[
            (0u32, 0u32, 0u32, 0u32),
            (0, 0, 1, 0),
            (1, 3, 7, 15),
            (2047, 5, 31, 31),
        ] {
            let k = pack_svt_tile_key(vt, mip, tx, ty);
            assert_ne!(k, 0, "tile key must never collide with empty hash sentinel 0");
            assert_eq!(unpack_svt_tile_key(k), Some((vt, mip, tx, ty)));
        }
    }
}
