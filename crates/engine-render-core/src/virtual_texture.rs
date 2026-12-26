//! Bindless direct textures and tiled virtual textures. A descriptor owns a
//! linear page-table slice. Every logical tile resolves to a resident page
//! or its closest resident ancestor in the same physical format pool.
//!
//! Registration retains a pinned root and a file directory for baked data,
//! or a callback for a runtime producer. `reads` owns worker tickets and
//! decoded bytes. `upload` publishes tiles and table changes in the same
//! transfer batch. Refinement resolves the old mip through the live table.

mod pool;
mod reads;
pub use engine_render_api::rvt;
pub mod rvt_gpu;
mod upload;
pub use engine_render_api::vt as encoding;

pub use encoding::{
    GpuVtDescriptor, SvtRuntimeStats, VT_FLAG_BC5, VT_FLAG_HW_SRGB, VT_FLAG_NORMAL_MAP,
    VT_FLAG_RESIDENT, VT_FLAG_SRGB, VT_FLAG_TILED_SVT, VT_FLAG_UV_LUT, pack_svt_page_entry,
    pack_svt_tile_key, pack_vt_flags, unpack_svt_tile_key,
};
pub use pool::{RuntimeTileProducer, RuntimeTileRequest, TileFeedback};
pub use reads::TileIoStats;
pub use rvt::{
    GpuRvtStamp, GpuRvtVolume, GpuRvtVolumeTable, RuntimeVirtualTexture, RvtBakeJob, RvtConfig,
    RvtDirtyRect, RvtFramePacket, RvtMaterialType, RvtPageKey, RvtPreloadRequest, RvtStampKind,
    RvtStats, RvtVolumeDesc, RvtVolumeId, RvtWorld,
};
pub use rvt_gpu::{RvtGpuRuntime, RvtScheduledBake, RvtScratchTargets, RvtWriterDraw};

use encoding::{FADE_SHIFT, TILE_GRACE, advance_refinement};
#[cfg(test)]
use encoding::{FADE_STEPS, PRIOR_MIP_SHIFT, next_bias};
use pool::{
    PendingDirectUpload, PoolKind, SvtPhysicalPool, TileSource, VirtualTextureEntry, VtBacking,
    create_1x1_placeholder,
};
use reads::TileReads;

use crate::paging::PageBudgets;
use anyhow::Result;
use engine_assets::{
    AssetRegistry, CompressedFormat, SVT_TILE_STRIDE, SvtMipDesc, TextureAsset, TextureUsage,
    load_or_compress_texture,
};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::{BufferUsage, Extent3D, Format, ImageAspect, ImageLayout, ImageUsage};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, MemoryClass, MemoryLocation,
    PageLease, StagingCopyCmd, StagingImageCopyCmd, StagingImageRegion, StagingRingBuffer,
    VulkanDevice,
};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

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
    /// Reserve top `RVT_MAX_VOLUMES` VT slots for unified RVT GPU feedback routing.
    pub const MAX_VIRTUAL_TEXTURES: usize = crate::layout::rvt::FEEDBACK_SLOT_BASE as usize;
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
            BufferUsage::TRANSFER_DST | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let pt_bytes = (Self::SVT_PAGE_TABLE_CAPACITY * std::mem::size_of::<u32>()) as u64;
        let svt_page_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::TexturePool,
            "SvtPageTable_GpuOnly",
            pt_bytes,
            BufferUsage::TRANSFER_DST | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;

        // Zero-init tables cleanly on GPU at startup
        device.immediate_submit(|enc| {
            enc.fill_buffer(vt_table_buf.handle, 0, table_bytes, 0xFFFF_FFFF);
            enc.fill_buffer(svt_page_table_buf.handle, 0, pt_bytes, 0);
        })?;

        let bc = device.supports_bc_compression;
        let pool = |name, format| {
            SvtPhysicalPool::new(
                &device,
                &bindless,
                name,
                28,
                if bc { format } else { Format::R8G8B8A8Unorm },
            )
        };
        let pool_color = pool("SvtPool_ColorSrgb", Format::Bc7SrgbBlock)?;
        let pool_normal = pool("SvtPool_NormalBc5", Format::Bc5UnormBlock)?;
        let pool_linear = pool("SvtPool_LinearUnorm", Format::Bc7UnormBlock)?;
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

    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.asset_to_vt.len()
    }

    /// Shader indirection through the VT descriptor table bypasses RDG images.
    pub(crate) fn declare_resources(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
    ) -> Result<()> {
        let site = engine_rhi::ResourceSiteDesc::new(
            "TextureStreaming",
            "VT descriptor table",
            "Graphics",
        );
        for entry in self.entries.iter().flatten() {
            frame.audit_sampled_slot(entry.desc.physical_slot, site)?;
        }
        frame.audit_buffer(self.vt_table_buf.handle, site, false)?;
        frame.audit_buffer(self.svt_page_table_buf.handle, site, false)?;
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
            CompressedFormat::Rgba8Unorm => Format::R8G8B8A8Unorm,
            CompressedFormat::Bc7Srgb => Format::Bc7SrgbBlock,
            CompressedFormat::Bc7Unorm => Format::Bc7UnormBlock,
            CompressedFormat::Bc5Unorm => Format::Bc5UnormBlock,
        };
        let mip_levels = compressed.mips.len().max(1) as u32;
        let img = GpuImage::new_2d(
            Arc::clone(&self.device),
            MemoryClass::Texture,
            &tex.name,
            compressed.width,
            compressed.height,
            vk_format,
            ImageUsage::TRANSFER_DST | ImageUsage::SAMPLED,
            ImageAspect::COLOR,
            mip_levels,
        )?;
        let target_slot = self
            .bindless
            .register_sampled_image(img.view, ImageLayout::ShaderReadOnlyOptimal);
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
    /// UE 5.10 HLOD prewarm helper: enqueue non-resident coarse SVT tiles for `(id, usage)`
    /// matching `requested_pixels = min(ScreenPixels * 2.0, 2048)` without flooding the priority queue.
    pub fn prefetch_for_pixels(&mut self, id: AssetId, usage: TextureUsage, requested_pixels: f32) {
        const MAX_PREFETCH_QUEUE: usize = 128;
        if self.priority_svt_tiles.len() >= MAX_PREFETCH_QUEUE || !requested_pixels.is_finite() {
            return;
        }
        let Some(&vt_id) = self.asset_to_vt.get(&(id, usage)) else {
            return;
        };
        let Some(Some(entry)) = self.entries.get(vt_id as usize) else {
            return;
        };
        let VtBacking::Tiled { pool, source, .. } = &entry.backing else {
            return;
        };
        let mips = source.mips();
        if mips.is_empty() {
            return;
        }
        let max_dim = entry.desc.width.max(entry.desc.height).max(1) as f32;
        let root_mip = (mips.len() - 1) as u32;
        let mut target_mip = ((max_dim / requested_pixels.clamp(1.0, 2048.0))
            .log2()
            .floor()
            .max(0.0) as u32)
            .min(root_mip);
        // Step coarser until the mip grid fits inside a bounded 4x4 prewarm footprint.
        while target_mip < root_mip {
            let m = mips[target_mip as usize];
            if m.tiles_x.saturating_mul(m.tiles_y) <= 16 {
                break;
            }
            target_mip += 1;
        }
        let m = mips[target_mip as usize];
        let pool_resident = &self.pools[*pool as usize].resident;
        for ty in 0..m.tiles_y {
            for tx in 0..m.tiles_x {
                if self.priority_svt_tiles.len() >= MAX_PREFETCH_QUEUE {
                    return;
                }
                let key = pack_svt_tile_key(vt_id, target_mip, tx, ty);
                if !pool_resident.contains_key(&key) {
                    self.priority_svt_tiles.push_back(key);
                }
            }
        }
    }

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

#[cfg(test)]
mod tests;
