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
mod registry;
pub use engine_render_api::rvt;
pub mod rvt_gpu;
mod upload;
pub use engine_render_api::vt as encoding;

pub use encoding::{
    GpuVtDescriptor, SvtRuntimeStats, VT_FLAG_BC5, VT_FLAG_HW_SRGB, VT_FLAG_NORMAL_MAP,
    VT_FLAG_RESIDENT, VT_FLAG_SRGB, VT_FLAG_TILED_SVT, pack_svt_page_entry, pack_svt_tile_key,
    pack_vt_flags, unpack_svt_tile_key,
};
pub use pool::{RuntimeTileProducer, RuntimeTileRequest, TileFeedback};
pub use reads::TileIoStats;
pub use rvt::{
    GpuRvtStamp, GpuRvtVolume, GpuRvtVolumeTable, RuntimeVirtualTexture, RvtBakeJob, RvtConfig,
    RvtDirtyRect, RvtFramePacket, RvtMaterialType, RvtPageKey, RvtPreloadRequest, RvtStampKind,
    RvtStats, RvtVolumeDesc, RvtVolumeId, RvtWorld,
};
pub use rvt_gpu::{RvtGpuRuntime, RvtScheduledBake, RvtScratchTargets, RvtWriterDraw};

use anyhow::Result;
use engine_assets::TextureUsage;
use engine_core::AssetId;
use engine_rhi::{BufferUsage, Format};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, MemoryClass, MemoryLocation,
    VulkanDevice,
};
use pool::{
    PendingDirectUpload, SvtPhysicalPool, VirtualTextureEntry, init_pools_and_placeholders,
};
use reads::TileReads;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

/// Render-thread owner of descriptors, physical leases and upload publication.
/// The scene owner drains submitted GPU work before dropping its images and tables.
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
    vtex_dirs: engine_assets::ArchiveDirs,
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

impl Drop for VirtualTextureSystem {
    fn drop(&mut self) {
        // The heap can outlive this scene, including when scene construction fails.
        // Unloaded entries have already relinquished their slots. A pending direct
        // image still owns its target even while its descriptor names a placeholder.
        let last = self.device.reserved_graphics_timeline();
        for entry in self.entries.iter().flatten() {
            if let pool::VtBacking::Direct { target_slot, .. } = &entry.backing {
                self.bindless.retire_sampled_image(*target_slot, last);
            }
        }
        for pool in &self.pools {
            self.bindless.retire_sampled_image(pool.atlas_slot, last);
        }
        for slot in [
            self.placeholder_white_slot,
            self.placeholder_normal_slot,
            self.placeholder_orm_slot,
        ] {
            self.bindless.retire_sampled_image(slot, last);
        }
    }
}

impl VirtualTextureSystem {
    /// Reserve top `RVT_MAX_VOLUMES` VT slots for unified RVT GPU feedback routing.
    pub const MAX_VIRTUAL_TEXTURES: usize = crate::layout::rvt::FEEDBACK_SLOT_BASE as usize;
    pub const SVT_PAGE_TABLE_CAPACITY: usize = 65_536;

    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: Arc<BindlessHeap>,
        deletions: Arc<DeferredDeletionQueue>,
        vtex_dirs: engine_assets::ArchiveDirs,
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

        let bc = device.supports_bc_compression;
        let pool = |name, format| {
            SvtPhysicalPool::new_uninitialized(
                &device,
                name,
                28,
                if bc { format } else { Format::R8G8B8A8Unorm },
            )
        };
        let mut pools = [
            pool("SvtPool_ColorSrgb", Format::Bc7SrgbBlock)?,
            pool("SvtPool_NormalBc5", Format::Bc5UnormBlock)?,
            pool("SvtPool_LinearUnorm", Format::Bc7UnormBlock)?,
        ];
        let total_cap = pools.iter().map(|p| p.capacity).sum();

        let [
            (placeholder_white, placeholder_white_slot),
            (placeholder_normal, placeholder_normal_slot),
            (placeholder_orm, placeholder_orm_slot),
        ] = init_pools_and_placeholders(
            &device,
            &bindless,
            &mut pools,
            (vt_table_buf.handle, table_bytes),
            (svt_page_table_buf.handle, pt_bytes),
            [
                ("VtPlaceholderWhite", [255, 255, 255, 255]),
                ("VtPlaceholderNormal", [128, 128, 255, 255]),
                ("VtPlaceholderOrm", [255, 160, 0, 255]),
            ],
        )?;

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
            vtex_dirs,
            reads: TileReads::new(io),
            pools,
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
}

#[cfg(test)]
mod tests;
