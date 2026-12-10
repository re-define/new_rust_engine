//! GPU 64 KiB Virtual Resource Page Streamer (Cluster LOD `.pages` & Streaming Virtual Textures).
//!
//! P0/P1 Upgrades:
//! 1. **Real 2D SVT Physical Tile Atlas (`2176 × 2176`, 256 × `136×136` bordered tiles)**:
//!    Extracts genuine 128² + 4px wrap-border RGBA8 tiles from `AssetRegistry` textures and
//!    DMA-patches them onto the GPU Physical Tile Atlas via `StagingImageCopyCmd`!
//! 2. **Mipped Indirection Page Table with Ancestor Fallback**:
//!    Updates `svt_page_table` with `(tile_x, tile_y, resident_mip, valid)` and falls back to
//!    the nearest resident coarse parent mip whenever a fine page is evicted or pending!
//! 3. **`O(log N)` Lazy-Deletion Min-Heap LRU + Dynamic `ResidencyMipMapBias`**:
//!    Eliminates `O(N)` eviction scans and gracefully biases requested mip levels upward when
//!    pool utilization exceeds 85% to prevent tile thrashing!

use crate::virtual_texture::VirtualTextureSystem;
use anyhow::Result;
use ash::vk;
use engine_assets::{AssetRegistry, DiskIoService, PAGE_BYTES, PageReadRequest, PageTarget, TextureAsset};
use engine_core::AssetHandle;
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, GpuImage, PageLease, StagingCopyCmd, StagingImageCopyCmd,
    StagingImageRegion, StagingRingBuffer, VulkanDevice,
};
use gpu_allocator::MemoryLocation;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub struct VirtualStreamBudget {
    pub pool_pages: u32,
    pub max_disk_requests_per_frame: u32,
    pub max_upload_pages_per_frame: u32,
}

impl Default for VirtualStreamBudget {
    fn default() -> Self {
        Self {
            pool_pages: 512, // 32 MiB device-local 64 KiB page pool
            max_disk_requests_per_frame: 64,
            max_upload_pages_per_frame: 48,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GpuStreamStats {
    pub pool_pages_total: u32,
    pub pages_resident: u32,
    pub pages_uploaded_this_frame: u32,
    pub total_pages_uploaded: u64,
    pub disk_reads_in_flight: u32,
    /// Streaming Virtual Texture (SVT) 2D Physical Tile Atlas & Mipped Page Table telemetry
    pub svt_tiles_resident: u32,
    pub svt_tiles_uploaded_this_frame: u32,
    pub svt_cache_hits: u64,
    pub svt_feedback_requests: u32,
    pub svt_residency_mip_bias: f32,
    /// GPU Two-Pass Hi-Z Occlusion & Virtual Shadow Map (VSM) clipmap streaming telemetry
    pub frustum_visible: u32,
    pub hiz_culled_pass1: u32,
    pub hiz_recovered_pass2: u32,
    pub vsm_pages_requested: u32,
    pub vsm_cache_hits: u32,
    pub vsm_dirty_updates: u32,
    pub vsm_pool_used: u32,
    /// Nanite-Grade Cluster DAG + 8-Way BVH + `VK_EXT_mesh_shader` + Sparse `4×4×4` Voxel Brick telemetry
    pub mesh_shader_active: bool,
    pub dag_assets_baked: u32,
    pub dag_cache_hits: u32,
    pub dag_cache_misses: u32,
    pub dag_instances_active: u32,
    pub bvh_nodes_visited: u32,
    pub dag_groups_selected: u32,
    pub tri_clusters_pass1: u32,
    pub tri_clusters_hiz_culled: u32,
    pub tri_clusters_recovered: u32,
    pub soft_tri_clusters_rendered: u32,
    pub bvh_nodes_hiz_culled: u32,
    pub gpu_scene_dirty_patches: u32,
    pub voxel_bricks_rendered: u32,
    pub soft_bricks_rendered: u32,
    pub shadow_far_bricks: u32,
    pub voxel_clusters_visible: u32,
    pub proxy_root_voxel_clusters: u32,
    pub sw_bricks_early_z_rejected: u32,
    pub sw_bricks_traced_pixels: u32,
    pub effective_cluster_tris_main: u32,
    pub effective_cluster_tris_shadow: u32,
    pub shadow_near_clusters: u32,
    pub shadow_far_clusters: u32,
    /// Decoupled Visibility Buffer + Official UE Per-Pixel Material Shading Binning telemetry
    pub vis64_deferred_material_active: bool,
    pub material_pixels_binned: u32,
    pub material_bin_pixels: [u32; 6],
    pub virtual_textures_registered: u32,
}

#[derive(Clone, Debug)]
pub struct RegisteredVirtualPackage {
    pub unit_id: u32,
    pub pages_path: PathBuf,
    pub page_count: u32,
}

pub struct GpuVirtualPageStreamer {
    pub budget: VirtualStreamBudget,
    pub page_pool: GpuBuffer,
    /// Real 2D SVT Physical Tile Atlas (`2176 × 2176` = `16×16` tiles of `136×136` = `128² + 4px border`)!
    pub svt_atlas: GpuImage,
    pub svt_atlas_slot: u32,
    /// Mipped SVT Indirection Page Table (`uint[65536]`: `(tile_x << 24) | (tile_y << 16) | (mip << 8) | 1`)!
    pub svt_page_table: GpuBuffer,
    svt_page_table_cpu: Vec<u32>,
    /// Live streaming `.pages` unit residency bitmask (`uint[1024]`, 32,768 units) read by `cluster_bvh.slang`
    /// for `FFixupChunk`-style ancestor-closed DAG gating!
    pub page_residency_buf: GpuBuffer,
    page_residency_cpu: Vec<u32>,
    pub staging: StagingRingBuffer,
    io: DiskIoService,
    packages: HashMap<u32, RegisteredVirtualPackage>,
    resident: HashMap<(u32, u16), PageLease>,
    /// `O(log N)` lazy-deletion min-heap LRU for geometry virtual pages!
    page_lru: BinaryHeap<Reverse<(u64, (u32, u16))>>,
    in_flight: HashSet<(u32, u16)>,
    free_physical_pages: Vec<u32>,
    /// SVT physical tile leases keyed by packed `(vt_id << 10) | (mip << 4) | (ty << 2) | tx`
    svt_resident: HashMap<u32, PageLease>,
    /// `O(log N)` lazy-deletion min-heap LRU for SVT physical atlas tiles!
    svt_lru: BinaryHeap<Reverse<(u64, u32)>>,
    svt_free_tiles: Vec<u32>,
    /// Dynamic UE-style `ResidencyMipMapBias` smoothly throttling mip demand above 85% pool occupancy.
    pub residency_mip_bias: f32,
    /// Reusable scratch buffer for bordered `136×136` RGBA8 SVT tile extraction (zero per-tile alloc!).
    tile_scratch: Vec<u8>,
    pub stats: GpuStreamStats,
}

impl GpuVirtualPageStreamer {
    pub const SVT_TILES_PER_ROW: u32 = 16;
    pub const SVT_POOL_TILES: u32 = Self::SVT_TILES_PER_ROW * Self::SVT_TILES_PER_ROW; // 256 physical tiles
    pub const SVT_TILE_INNER: u32 = 128;
    pub const SVT_TILE_BORDER: u32 = 4;
    pub const SVT_TILE_STRIDE: u32 = Self::SVT_TILE_INNER + Self::SVT_TILE_BORDER * 2; // 136 px
    pub const SVT_ATLAS_DIM: u32 = Self::SVT_TILES_PER_ROW * Self::SVT_TILE_STRIDE; // 2176 px
    pub const SVT_TABLE_ENTRIES: usize = 65_536;

    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        budget: VirtualStreamBudget,
    ) -> Result<Self> {
        let pool_bytes = (budget.pool_pages.max(16) as u64) * (PAGE_BYTES as u64);
        let page_pool = GpuBuffer::new(
            Arc::clone(&device),
            "GpuVirtualPagePool_64KiB",
            pool_bytes,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let svt_atlas = GpuImage::new_2d(
            Arc::clone(&device),
            "GpuSvtPhysicalAtlas_2176",
            Self::SVT_ATLAS_DIM,
            Self::SVT_ATLAS_DIM,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::COLOR,
            1,
        )?;
        device.immediate_submit(|cmd| {
            let b = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .image(svt_atlas.handle)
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
        let svt_atlas_slot = bindless.register_sampled_image(
            svt_atlas.view,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        );

        let mut svt_page_table = GpuBuffer::new(
            Arc::clone(&device),
            "GpuSvtIndirectionTable",
            (Self::SVT_TABLE_ENTRIES * std::mem::size_of::<u32>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        let svt_page_table_cpu = vec![0u32; Self::SVT_TABLE_ENTRIES];
        svt_page_table.write_mapped(0, bytemuck::cast_slice(&svt_page_table_cpu))?;

        // Default all non-registered unit bits to 1 (resident); registered `.pages` units start at 0
        // and flip to 1 atomically as soon as page 0 completes Transfer Queue DMA into `page_pool`!
        let mut page_residency_buf = GpuBuffer::new(
            Arc::clone(&device),
            "GpuPageResidencyMask",
            1024 * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        let page_residency_cpu = vec![u32::MAX; 1024];
        page_residency_buf.write_mapped(0, bytemuck::cast_slice(&page_residency_cpu))?;

        // 64 MiB staging ring comfortably handles async BC7/BC5 bursts + 136² SVT tiles + 64 KiB pages
        let staging = StagingRingBuffer::new(device, 64 * 1024 * 1024)?;
        let io = DiskIoService::spawn()?;
        let mut free_physical_pages = Vec::with_capacity(budget.pool_pages as usize);
        for p in (0..budget.pool_pages).rev() {
            free_physical_pages.push(p);
        }
        let mut svt_free_tiles = Vec::with_capacity(Self::SVT_POOL_TILES as usize);
        for t in (0..Self::SVT_POOL_TILES).rev() {
            svt_free_tiles.push(t);
        }
        Ok(Self {
            budget,
            page_pool,
            svt_atlas,
            svt_atlas_slot,
            svt_page_table,
            svt_page_table_cpu,
            page_residency_buf,
            page_residency_cpu,
            staging,
            io,
            packages: HashMap::new(),
            resident: HashMap::new(),
            page_lru: BinaryHeap::new(),
            in_flight: HashSet::new(),
            free_physical_pages,
            svt_resident: HashMap::new(),
            svt_lru: BinaryHeap::new(),
            svt_free_tiles,
            residency_mip_bias: 0.0,
            tile_scratch: vec![0u8; (Self::SVT_TILE_STRIDE * Self::SVT_TILE_STRIDE * 4) as usize],
            stats: GpuStreamStats {
                pool_pages_total: budget.pool_pages,
                ..Default::default()
            },
        })
    }

    /// Pack physical atlas tile coordinates `(tile_x, tile_y)` + `resident_mip` into a Page Table entry.
    #[inline]
    fn pack_page_table_entry(phys_tile: u32, mip: u32) -> u32 {
        let tx = phys_tile % Self::SVT_TILES_PER_ROW;
        let ty = phys_tile / Self::SVT_TILES_PER_ROW;
        ((tx & 0xFF) << 24) | ((ty & 0xFF) << 16) | ((mip & 0xF) << 8) | 1
    }

    #[inline]
    fn unpack_tile_key(key: u32) -> (u32, u32, u32, u32) {
        let vt_id = (key >> 10) & 0x3FF;
        let mip = (key >> 4) & 0x7;
        let ty = (key >> 2) & 0x3;
        let tx = key & 0x3;
        (vt_id, mip, tx, ty)
    }

    #[inline]
    fn pack_tile_key(vt_id: u32, mip: u32, tx: u32, ty: u32) -> u32 {
        ((vt_id & 0x3FF) << 10) | ((mip & 0x7) << 4) | ((ty & 0x3) << 2) | (tx & 0x3)
    }

    /// Extract a genuine `136 × 136` RGBA8 physical tile (`128×128` + `4px` wrap border on all 4 sides)
    /// from the source `TextureAsset` at requested `(mip, tx, ty)`.
    fn extract_bordered_tile(&mut self, tex: &TextureAsset, mip: u32, tx: u32, ty: u32) {
        let stride = Self::SVT_TILE_STRIDE as i32;
        let border = Self::SVT_TILE_BORDER as i32;
        let inner = Self::SVT_TILE_INNER as i32;
        let tw = tex.width.max(1) as i32;
        let th = tex.height.max(1) as i32;
        let step = 1i32 << mip.min(6);
        let grid_x = (tw / (inner * step)).max(1);
        let grid_y = (th / (inner * step)).max(1);
        let base_x = ((tx as i32) % grid_x) * inner * step;
        let base_y = ((ty as i32) % grid_y) * inner * step;
        let src = &tex.rgba8;

        for py in 0..stride {
            let sy = (base_y + (py - border) * step).rem_euclid(th) as usize;
            let row_off = sy * (tw as usize) * 4;
            let dst_row = (py as usize) * (stride as usize) * 4;
            for px in 0..stride {
                let sx = (base_x + (px - border) * step).rem_euclid(tw) as usize;
                let s = row_off + sx * 4;
                let d = dst_row + (px as usize) * 4;
                if s + 4 <= src.len() {
                    self.tile_scratch[d..d + 4].copy_from_slice(&src[s..s + 4]);
                } else {
                    self.tile_scratch[d..d + 4].copy_from_slice(&[128, 128, 128, 255]);
                }
            }
        }
    }

    /// Find the nearest resident coarse ancestor page-table entry for `(vt_id, mip, tx, ty)` so
    /// evicted or non-resident fine pages fall back smoothly instead of returning empty!
    fn find_ancestor_entry(&self, vt_id: u32, mip: u32, tx: u32, ty: u32) -> u32 {
        let mut cur_tx = tx;
        let mut cur_ty = ty;
        for m in (mip + 1)..=7 {
            cur_tx >>= 1;
            cur_ty >>= 1;
            let pkey = Self::pack_tile_key(vt_id, m, cur_tx, cur_ty);
            if let Some(lease) = self.svt_resident.get(&pkey) {
                return Self::pack_page_table_entry(lease.physical_page, m);
            }
        }
        0
    }

    /// Process GPU-deduplicated Streaming Virtual Texture (SVT) tile feedback (`N-2` retired),
    /// uploading genuine `136×136` bordered tiles into the 2D Physical Tile Atlas (`svt_atlas`) via
    /// Dedicated Transfer Queue DMA + updating the mipped Page Table with ancestor fallback and
    /// dynamic `ResidencyMipMapBias`!
    #[allow(clippy::too_many_arguments)]
    pub fn tick_svt_feedback(
        &mut self,
        tile_keys: &[u32],
        raw_feedback_count: u32,
        assets: &AssetRegistry,
        vt: &VirtualTextureSystem,
        current_timeline: u64,
        completed_timeline: u64,
        max_tile_uploads: u32,
    ) -> Result<Vec<StagingImageCopyCmd>> {
        self.stats.svt_feedback_requests = raw_feedback_count;
        let mut img_copies = Vec::new();
        let mut uploaded = 0u32;
        let mut pending_regions: Vec<StagingImageRegion> = Vec::new();

        for &key in tile_keys {
            if key == 0 {
                continue;
            }
            if let Some(lease) = self.svt_resident.get_mut(&key) {
                lease.last_used_timeline = current_timeline;
                self.svt_lru.push(Reverse((current_timeline, key)));
                self.stats.svt_cache_hits += 1;
                continue;
            }
            if uploaded >= max_tile_uploads {
                // Ensure unmapped requested tile inherits its nearest coarse resident ancestor!
                let (vt_id, mip, tx, ty) = Self::unpack_tile_key(key);
                let fallback = self.find_ancestor_entry(vt_id, mip, tx, ty);
                let idx = (key as usize) % Self::SVT_TABLE_ENTRIES;
                if fallback != 0 && self.svt_page_table_cpu[idx] == 0 {
                    self.svt_page_table_cpu[idx] = fallback;
                    let _ = self
                        .svt_page_table
                        .write_mapped(idx * 4, bytemuck::bytes_of(&fallback));
                }
                continue;
            }
            let Some(phys_tile) = self.alloc_or_evict_svt_tile(completed_timeline) else {
                continue;
            };

            let (vt_id, mip, tx, ty) = Self::unpack_tile_key(key);
            if let Some(asset_id) = vt.asset_id_for_vt(vt_id)
                && let Some(tex) = assets.get(AssetHandle::<TextureAsset>::new(asset_id))
            {
                self.extract_bordered_tile(&tex, mip, tx, ty);
            } else {
                self.tile_scratch.fill(0x80);
            }

            let Some(alloc) = self.staging.allocate_and_write(&self.tile_scratch, 16)? else {
                self.svt_free_tiles.push(phys_tile);
                break;
            };

            let atlas_x = ((phys_tile % Self::SVT_TILES_PER_ROW) * Self::SVT_TILE_STRIDE) as i32;
            let atlas_y = ((phys_tile / Self::SVT_TILES_PER_ROW) * Self::SVT_TILE_STRIDE) as i32;
            pending_regions.push(StagingImageRegion {
                buffer_offset: alloc.offset,
                mip_level: 0,
                dst_offset: [atlas_x, atlas_y, 0],
                extent: vk::Extent3D {
                    width: Self::SVT_TILE_STRIDE,
                    height: Self::SVT_TILE_STRIDE,
                    depth: 1,
                },
            });

            let entry_val = Self::pack_page_table_entry(phys_tile, mip);
            let table_idx = (key as usize) % Self::SVT_TABLE_ENTRIES;
            self.svt_page_table_cpu[table_idx] = entry_val;
            let _ = self
                .svt_page_table
                .write_mapped(table_idx * 4, bytemuck::bytes_of(&entry_val));

            self.svt_resident.insert(
                key,
                PageLease {
                    physical_page: phys_tile,
                    unit_id: key,
                    last_used_timeline: current_timeline,
                },
            );
            self.svt_lru.push(Reverse((current_timeline, key)));
            uploaded += 1;
        }

        if !pending_regions.is_empty() {
            img_copies.push(StagingImageCopyCmd {
                src_buffer: self.staging.buffer.handle,
                dst_image: self.svt_atlas.handle,
                mip_levels: 1,
                old_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                regions: pending_regions,
            });
            self.staging.mark_submitted(current_timeline);
        }

        // Dynamic UE-style `ResidencyMipMapBias`: smoothly raise mip bias above 85% pool occupancy!
        let occ = (self.svt_resident.len() as f32) / (Self::SVT_POOL_TILES as f32);
        let target_bias = if occ > 0.85 {
            ((occ - 0.85) / 0.15).clamp(0.0, 1.0) * 2.0
        } else {
            0.0
        };
        self.residency_mip_bias = self.residency_mip_bias * 0.90 + target_bias * 0.10;

        self.stats.svt_tiles_resident = self.svt_resident.len() as u32;
        self.stats.svt_tiles_uploaded_this_frame = uploaded;
        self.stats.svt_residency_mip_bias = self.residency_mip_bias;
        Ok(img_copies)
    }

    /// `O(log N)` lazy-deletion min-heap LRU eviction for SVT physical tiles with ancestor fallback!
    fn alloc_or_evict_svt_tile(&mut self, completed_timeline: u64) -> Option<u32> {
        if let Some(t) = self.svt_free_tiles.pop() {
            return Some(t);
        }
        while let Some(Reverse((stamp, key))) = self.svt_lru.peek().copied() {
            match self.svt_resident.get(&key) {
                None => {
                    self.svt_lru.pop();
                }
                Some(lease) if lease.last_used_timeline != stamp => {
                    // Stale heap entry from an earlier access -> discard lazily!
                    self.svt_lru.pop();
                }
                Some(lease) if !lease.is_evictable(completed_timeline) => {
                    // Oldest live entry is still in-flight on the GPU -> cannot evict any entry!
                    return None;
                }
                Some(_) => {
                    self.svt_lru.pop();
                    let evicted = self.svt_resident.remove(&key)?;
                    let (vt_id, mip, tx, ty) = Self::unpack_tile_key(key);
                    let fallback = self.find_ancestor_entry(vt_id, mip, tx, ty);
                    let table_idx = (key as usize) % Self::SVT_TABLE_ENTRIES;
                    self.svt_page_table_cpu[table_idx] = fallback;
                    let _ = self
                        .svt_page_table
                        .write_mapped(table_idx * 4, bytemuck::bytes_of(&fallback));
                    return Some(evicted.physical_page);
                }
            }
        }
        None
    }

    pub fn page_residency_bda(&self) -> u64 {
        self.page_residency_buf.device_address
    }

    fn set_unit_resident(&mut self, unit_id: u32, resident: bool) {
        let word_idx = ((unit_id >> 5) & 1023) as usize;
        let bit = 1u32 << (unit_id & 31);
        let prev = self.page_residency_cpu[word_idx];
        let next = if resident { prev | bit } else { prev & !bit };
        if next != prev {
            self.page_residency_cpu[word_idx] = next;
            let _ = self
                .page_residency_buf
                .write_mapped(word_idx * 4, bytemuck::bytes_of(&next));
        }
    }

    /// Register a `.pages` file (e.g. from Citadel `.clod` v2 assets) for demand-driven streaming.
    pub fn register_package(&mut self, unit_id: u32, pages_path: PathBuf) {
        if let Ok(meta) = std::fs::metadata(&pages_path) {
            let page_count = (meta.len() / PAGE_BYTES as u64) as u32;
            if page_count > 0 {
                self.packages.insert(
                    unit_id,
                    RegisteredVirtualPackage {
                        unit_id,
                        pages_path,
                        page_count,
                    },
                );
                // Gate fine streaming groups until page 0 is DMA-resident in `page_pool`!
                self.set_unit_resident(unit_id, false);
            }
        }
    }

    /// Advance one streaming frame:
    /// 1. Reclaim staging ring slots retired by `completed_transfer_timeline`.
    /// 2. Enqueue missing requested `(unit_id, page_in_unit)` reads up to `max_disk_requests_per_frame`.
    /// 3. Drain completed 64 KiB disk reads -> allocate physical page (`O(log N)` LRU) ->
    ///    stage into `StagingRingBuffer` -> return `StagingCopyCmd`s for the Dedicated Transfer Queue.
    pub fn tick(
        &mut self,
        requested_units: &[u32],
        current_timeline: u64,
        completed_timeline: u64,
    ) -> Result<Vec<StagingCopyCmd>> {
        self.staging.reclaim(completed_timeline);

        let mut issued = 0u32;
        for &unit_id in requested_units {
            if issued >= self.budget.max_disk_requests_per_frame {
                break;
            }
            let Some(pkg) = self.packages.get(&unit_id) else {
                continue;
            };
            let cap = pkg.page_count.min(4) as u16;
            for page_idx in 0..cap {
                let key = (unit_id, page_idx);
                if let Some(lease) = self.resident.get_mut(&key) {
                    lease.last_used_timeline = current_timeline;
                    self.page_lru.push(Reverse((current_timeline, key)));
                    continue;
                }
                if self.in_flight.contains(&key) {
                    continue;
                }
                self.in_flight.insert(key);
                self.io.submit(PageReadRequest {
                    priority: 100u16.saturating_sub(page_idx),
                    path: pkg.pages_path.clone(),
                    offset: (page_idx as u64) * (PAGE_BYTES as u64),
                    len: PAGE_BYTES,
                    expected_crc32: None,
                    target: PageTarget::GpuVirtualPage {
                        unit_id,
                        page_in_unit: page_idx,
                    },
                });
                issued += 1;
                if issued >= self.budget.max_disk_requests_per_frame {
                    break;
                }
            }
        }

        let completed = self
            .io
            .poll_completed(self.budget.max_upload_pages_per_frame as usize);
        let mut copies = Vec::new();
        for item in completed {
            let PageTarget::GpuVirtualPage {
                unit_id,
                page_in_unit,
            } = item.target
            else {
                continue;
            };
            let key = (unit_id, page_in_unit);
            self.in_flight.remove(&key);
            let Ok(bytes) = item.data else {
                continue;
            };
            let Some(phys_page) = self.alloc_or_evict_physical_page(completed_timeline) else {
                continue;
            };
            let Some(alloc) = self.staging.allocate_and_write(&bytes, 64)? else {
                self.free_physical_pages.push(phys_page);
                continue;
            };
            copies.push(StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer: self.page_pool.handle,
                dst_offset: (phys_page as u64) * (PAGE_BYTES as u64),
                size: alloc.size,
            });
            self.resident.insert(
                key,
                PageLease {
                    physical_page: phys_page,
                    unit_id,
                    last_used_timeline: current_timeline,
                },
            );
            self.page_lru.push(Reverse((current_timeline, key)));
            if page_in_unit == 0 {
                self.set_unit_resident(unit_id, true);
            }
        }

        if !copies.is_empty() {
            self.staging.mark_submitted(current_timeline);
        }

        self.stats.pages_resident = self.resident.len() as u32;
        self.stats.pages_uploaded_this_frame = copies.len() as u32;
        self.stats.total_pages_uploaded += copies.len() as u64;
        self.stats.disk_reads_in_flight = self.in_flight.len() as u32;
        Ok(copies)
    }

    /// `O(log N)` lazy-deletion min-heap LRU eviction for 64 KiB geometry virtual pages!
    fn alloc_or_evict_physical_page(&mut self, completed_timeline: u64) -> Option<u32> {
        if let Some(p) = self.free_physical_pages.pop() {
            return Some(p);
        }
        while let Some(Reverse((stamp, key))) = self.page_lru.peek().copied() {
            match self.resident.get(&key) {
                None => {
                    self.page_lru.pop();
                }
                Some(lease) if lease.last_used_timeline != stamp => {
                    self.page_lru.pop();
                }
                Some(lease) if !lease.is_evictable(completed_timeline) => {
                    return None;
                }
                Some(_) => {
                    self.page_lru.pop();
                    let evicted = self.resident.remove(&key)?;
                    if key.1 == 0 {
                        self.set_unit_resident(key.0, false);
                    }
                    return Some(evicted.physical_page);
                }
            }
        }
        None
    }
}
