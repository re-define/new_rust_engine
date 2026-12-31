//! NDAG asset registration and page pool ownership.
//! Requests keep the parent chain live. Installation publishes the new cut
//! only after reserving space for the page and its dependency patches.
mod assets;
pub(crate) mod clas_pool;
mod fixups;
mod hints;
mod install;
mod io;
mod requests;
mod shared_root;
#[cfg(test)]
mod tests;

use assets::{
    PendingDagMetadata, PendingRootUpload, ReadyStreamingPage, RegisteredDagAsset,
    ResidentStreamingPage, RootUploadPayload,
};
pub(crate) use clas_pool::{ClasPagePool, ClasPipelines, ClasSyncInput, PageClasEvent};

use crate::layout::{GEOM_ROOT_BANK_PAGES, GEOM_STREAM_BANK_PAGES};
use crate::paging::{PageBudgets, PageLru};
use anyhow::Result;
use engine_assets::{ROOT_PAGE_BYTES, STREAMING_PAGE_BYTES};
use engine_jobs::io::IoPool;
use engine_jobs::{PageStreamer, PageStreamerConfig};
use engine_rhi::BufferUsage;
use engine_rhi_vulkan::{
    GpuBuffer, MemoryClass, MemoryLocation, StagingCopyCmd, StagingRingBuffer, VulkanDevice,
};
use io::PageTarget;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

pub(crate) const GEOM_ROOT_BANKS: usize = 16;
pub(crate) const GEOM_STREAM_BANKS: usize =
    (crate::layout::GEOM_MAX_STREAM_PAGES / GEOM_STREAM_BANK_PAGES) as usize;

#[derive(Clone, Copy, Debug, Default)]
pub struct GeomStreamStats {
    pub root_pages_resident: u32,
    pub root_pages_capacity: u32,
    pub stream_pages_resident: u32,
    pub stream_pages_capacity: u32,
    pub pages_uploaded_this_frame: u32,
    pub pages_evicted_this_frame: u32,
    pub total_pages_streamed_in: u64,
    /// Resident slots reclaimed due to physical pool pressure.
    pub total_pages_evicted: u64,
    /// Slots released because their owning asset was retired or reimported.
    pub total_pages_retired: u64,
    pub feedback_requests: u32,
    pub prefetched_pages: u32,
    pub shadow_requests: u32,
    pub shadow_installs: u32,
    pub active_used_pages: u32,
    pub io_pending: u32,
    pub total_streamable_bytes: u64,
    pub resident_vram_bytes: u64,
}

/// Render-thread owner of the 64 KiB Root / 128 KiB Streaming `GpuOnly` Physical Geometry Page Pools,
/// page IO, `FFixupChunk` residency state machine, and `O(log N)` LRU page cache.
pub struct GeometryStreamingSystem {
    device: Arc<VulkanDevice>,
    streamer: PageStreamer<PageTarget, ReadyStreamingPage>,
    /// Append-only 32 MiB root slabs preserve every published physical slot and BDA.
    root_banks: Vec<GpuBuffer>,
    /// Append-only 32 MiB on-demand streaming slabs (`up to GEOM_STREAM_BANKS × 32 MiB = 256 MiB`).
    stream_banks: Vec<GpuBuffer>,
    max_stream_pages: u32,
    voxel_asset_count: u32,
    free_root_slots: Vec<u32>,
    /// O(1) residency bitmap mirroring `free_root_slots` for `is_page_resident(true, slot)`.
    root_slot_resident: Vec<bool>,
    shared_roots: shared_root::SharedRootPool,
    free_stream_slots: Vec<u32>,
    resident_stream: Vec<Option<ResidentStreamingPage>>,
    /// Exactly one entry per resident slot. The age is refreshed before eviction.
    lru: PageLru,
    lru_dirty: bool,
    assets: Vec<Option<RegisteredDagAsset>>,
    free_asset_ids: Vec<u32>,
    generation: u64,
    pending_metadata: Vec<PendingDagMetadata>,
    pending_root_uploads: VecDeque<PendingRootUpload>,
    ready_stream_pages: Vec<ReadyStreamingPage>,
    ancestors: Vec<u32>,
    requests: Vec<(u32, u16, bool)>,
    pending_parents: HashSet<u32>,
    /// Indexed by runtime asset id. Consumers can detect changes even after a skipped frame.
    pub(crate) revisions: Vec<u32>,
    /// The root-page representation and acceleration structures share this lifetime.
    pub(crate) ray_backend: crate::RayAccelBackend,
    /// True when NV CLAS hardware acceleration is active and `ClasPagePool` consumes page events.
    pub(crate) clas_tracking_enabled: bool,
    /// Coalesced per-page evictions awaiting `ClasPagePool::sync_pages` (strictly bounded by slot count).
    pending_clas_evictions: HashSet<(bool, u32)>,
    /// Coalesced per-page installs `(is_root, phys_slot, cluster_base) -> (cluster_count, has_skin)`.
    pending_clas_installs: HashMap<(bool, u32, u32), (u32, bool)>,
    frame_id: u64,
    /// Monotonic streaming tick counter (one per view) used for pending-page aging.
    frame_counter: u64,
    pub stats: GeomStreamStats,
}

impl GeometryStreamingSystem {
    pub(crate) fn declare_resources(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
    ) -> Result<()> {
        let site = engine_rhi::ResourceSiteDesc::new(
            "GeometryStreaming",
            "NDAG descriptor table",
            "Graphics",
        );
        for asset in self.assets.iter().flatten() {
            for buf in [&asset.asset_desc_buf, &asset.bvh_buf, &asset.groups_buf] {
                frame.audit_buffer(buf.handle, site, false)?;
            }
        }
        for bank in &self.root_banks {
            frame.audit_buffer(bank.handle, site, false)?;
        }
        for bank in &self.stream_banks {
            frame.audit_buffer(bank.handle, site, false)?;
        }
        Ok(())
    }

    // Geometric tolerance in screen pixels before feedback pressure. Keep
    // prefetch and the primary view on the same scale when cuts have no
    // material-dependent bias.
    pub const BASE_ERROR_PX: f32 = 0.375;
    const PREFETCH_PRIORITY: u16 = 0;
    const MAIN_PRIORITY: u16 = 1 << 15;
    pub const MAX_ROOT_PAGES: u32 = GEOM_ROOT_BANK_PAGES * GEOM_ROOT_BANKS as u32;
    pub const MAX_STREAMING_PAGES: u32 = crate::layout::GEOM_MAX_STREAM_PAGES;
    pub const MAX_REGISTERED_ASSETS: usize = 4_096;
    /// Per-frame GPU keep-alive bitmask, one bit per physical slot.
    pub const USED_BITS_WORDS: usize = (Self::MAX_STREAMING_PAGES as usize) / 32;
    /// Maximum outstanding (in-flight disk reads + decoded-but-uninstalled) streaming pages.
    pub const MAX_PENDING_PAGES: u32 = 128;
    /// Ready pages not re-requested by GPU feedback within this many streaming ticks (frames) are dropped.
    pub const PENDING_PAGE_MAX_AGE_FRAMES: u64 = 6;

    pub fn new(device: Arc<VulkanDevice>, pool: &IoPool) -> Result<Self> {
        Self::with_ray_backend(device, pool, crate::RayAccelBackend::Auto)
    }

    pub fn with_ray_backend(
        device: Arc<VulkanDevice>,
        pool: &IoPool,
        ray_backend: crate::RayAccelBackend,
    ) -> Result<Self> {
        let lane = pool.lane("GeometryPage", Self::MAX_PENDING_PAGES as usize, 32 << 20);
        let streamer = PageStreamer::new(
            lane,
            PageStreamerConfig {
                max_resident_pages: 0,
                max_resident_bytes: 0,
                max_in_flight: Self::MAX_PENDING_PAGES as usize,
                max_installs_per_tick: Self::MAX_PENDING_PAGES as usize,
            },
        );
        let mut resident_stream = Vec::with_capacity(Self::MAX_STREAMING_PAGES as usize);
        resident_stream.resize_with(Self::MAX_STREAMING_PAGES as usize, || None);

        let clas_tracking_enabled =
            engine_rhi::RayTracingBackend::supports_cluster_acceleration(device.as_ref())
                && ray_backend != crate::RayAccelBackend::StandardKhr;
        Ok(Self {
            device,
            streamer,
            root_banks: Vec::new(),
            stream_banks: Vec::new(),
            max_stream_pages: Self::MAX_STREAMING_PAGES,
            voxel_asset_count: 0,
            free_root_slots: Vec::new(),
            root_slot_resident: Vec::new(),
            shared_roots: shared_root::SharedRootPool::default(),
            free_stream_slots: Vec::new(),
            resident_stream,
            lru: PageLru::default(),
            lru_dirty: false,
            assets: Vec::with_capacity(128),
            free_asset_ids: Vec::new(),
            generation: 0,
            pending_metadata: Vec::new(),
            pending_root_uploads: VecDeque::new(),
            ready_stream_pages: Vec::new(),
            ancestors: Vec::new(),
            requests: Vec::new(),
            pending_parents: HashSet::new(),
            revisions: vec![0; Self::MAX_REGISTERED_ASSETS],
            ray_backend,
            clas_tracking_enabled,
            pending_clas_evictions: HashSet::new(),
            pending_clas_installs: HashMap::new(),
            frame_id: 0,
            frame_counter: 0,
            stats: GeomStreamStats::default(),
        })
    }

    #[inline]
    pub fn has_voxel_bricks(&self) -> bool {
        self.voxel_asset_count > 0
    }

    #[inline]
    fn pending_stream_count(&self) -> usize {
        self.streamer.in_flight_count() + self.ready_stream_pages.len()
    }

    #[inline]
    fn can_grow_stream_pool(&self) -> bool {
        self.stats.stream_pages_capacity < self.max_stream_pages
            && self.stream_banks.len() < GEOM_STREAM_BANKS
    }

    #[inline]
    fn stream_unallocated_slots(&self) -> usize {
        self.max_stream_pages
            .saturating_sub(self.stats.stream_pages_capacity) as usize
    }

    /// Grow the streaming page pool by one 32 MiB bank (`GEOM_STREAM_BANK_PAGES = 256` slots)
    /// when free slots are exhausted and capacity remains below `max_stream_pages`.
    fn ensure_stream_bank(&mut self) -> Result<bool> {
        if !self.can_grow_stream_pool() {
            return Ok(false);
        }
        let first = self.stats.stream_pages_capacity;
        let end = (first + GEOM_STREAM_BANK_PAGES).min(self.max_stream_pages);
        if end <= first {
            return Ok(false);
        }
        let bank_idx = self.stream_banks.len();
        self.stream_banks.push(GpuBuffer::new(
            Arc::clone(&self.device),
            MemoryClass::GeometryPool,
            &format!("GeomStreamPagePool_{bank_idx}"),
            u64::from(GEOM_STREAM_BANK_PAGES) * STREAMING_PAGE_BYTES as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?);
        self.free_stream_slots.extend((first..end).rev());
        self.stats.stream_pages_capacity = end;
        Ok(true)
    }

    pub(crate) fn stream_addresses(&self) -> [u64; GEOM_STREAM_BANKS] {
        bank_addresses(&self.stream_banks)
    }

    fn root_bank_handle_array(&self) -> [engine_rhi::BufferHandle; GEOM_ROOT_BANKS] {
        bank_handles(&self.root_banks)
    }

    fn stream_bank_handles(&self) -> [engine_rhi::BufferHandle; GEOM_STREAM_BANKS] {
        bank_handles(&self.stream_banks)
    }

    fn can_reserve_roots(&self, count: usize) -> bool {
        let occupied = self.stats.root_pages_capacity as usize - self.free_root_slots.len();
        count <= Self::MAX_ROOT_PAGES as usize - occupied
    }

    fn reserve_roots(&mut self, count: usize) -> Result<bool> {
        if !self.can_reserve_roots(count) {
            return Ok(false);
        }
        while self.free_root_slots.len() < count {
            let first = self.stats.root_pages_capacity;
            let end = first + GEOM_ROOT_BANK_PAGES;
            self.root_banks.push(GpuBuffer::new(
                Arc::clone(&self.device),
                MemoryClass::GeometryPool,
                &format!("GeomRootPagePool_{}", self.root_banks.len()),
                u64::from(GEOM_ROOT_BANK_PAGES) * ROOT_PAGE_BYTES as u64,
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?);
            self.free_root_slots.extend((first..end).rev());
            self.root_slot_resident.resize(end as usize, false);
            self.stats.root_pages_capacity = end;
        }
        Ok(true)
    }

    pub(crate) fn root_addresses(&self) -> [u64; GEOM_ROOT_BANKS] {
        bank_addresses(&self.root_banks)
    }

    #[inline]
    fn root_pages_capacity(&self) -> u32 {
        self.stats.root_pages_capacity
    }

    #[inline]
    fn stream_pages_capacity(&self) -> u32 {
        self.stats.stream_pages_capacity
    }

    pub(crate) fn root_bank_handles(&self) -> Vec<engine_rhi::BufferHandle> {
        self.root_banks.iter().map(|b| b.handle).collect()
    }

    pub(crate) fn stream_bank_handles_live(&self) -> Vec<engine_rhi::BufferHandle> {
        self.stream_banks.iter().map(|b| b.handle).collect()
    }

    fn root_page_bda(&self, slot: u32) -> Option<u64> {
        page_bda(
            &self.root_banks,
            slot,
            GEOM_ROOT_BANK_PAGES,
            ROOT_PAGE_BYTES,
        )
    }

    fn stream_page_bda(&self, slot: u32) -> Option<u64> {
        page_bda(
            &self.stream_banks,
            slot,
            GEOM_STREAM_BANK_PAGES,
            STREAMING_PAGE_BYTES,
        )
    }

    #[inline]
    fn is_page_resident(&self, is_root: bool, phys_slot: u32) -> bool {
        if is_root {
            self.root_slot_resident
                .get(phys_slot as usize)
                .copied()
                .unwrap_or(false)
        } else {
            self.resident_stream
                .get(phys_slot as usize)
                .is_some_and(Option::is_some)
        }
    }

    fn push_clas_event(&mut self, event: PageClasEvent) {
        if !self.clas_tracking_enabled {
            return;
        }
        match event {
            PageClasEvent::Evicted { is_root, phys_slot } => {
                if !is_root {
                    self.pending_clas_installs.remove(&(false, phys_slot, 0));
                } else {
                    self.pending_clas_installs
                        .retain(|&(r, s, _), _| !(r && s == phys_slot));
                }
                self.pending_clas_evictions.insert((is_root, phys_slot));
            }
            PageClasEvent::Installed {
                is_root,
                phys_slot,
                cluster_base,
                cluster_count,
                has_skin,
            } => {
                self.pending_clas_installs.insert(
                    (is_root, phys_slot, cluster_base),
                    (cluster_count, has_skin),
                );
            }
        }
    }

    fn drain_clas_events(&mut self) -> Vec<PageClasEvent> {
        if self.pending_clas_evictions.is_empty() && self.pending_clas_installs.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(
            self.pending_clas_evictions.len() + self.pending_clas_installs.len(),
        );
        for (is_root, phys_slot) in self.pending_clas_evictions.drain() {
            out.push(PageClasEvent::Evicted { is_root, phys_slot });
        }
        for ((is_root, phys_slot, cluster_base), (cluster_count, has_skin)) in
            self.pending_clas_installs.drain()
        {
            out.push(PageClasEvent::Installed {
                is_root,
                phys_slot,
                cluster_base,
                cluster_count,
                has_skin,
            });
        }
        out
    }
}

fn bank_addresses<const N: usize>(banks: &[GpuBuffer]) -> [u64; N] {
    std::array::from_fn(|i| banks.get(i).map_or(0, |b| b.device_address))
}

fn bank_handles<const N: usize>(banks: &[GpuBuffer]) -> [engine_rhi::BufferHandle; N] {
    std::array::from_fn(|i| {
        banks
            .get(i)
            .map_or(engine_rhi::BufferHandle::null(), |b| b.handle)
    })
}

fn page_bda(banks: &[GpuBuffer], slot: u32, bank_pages: u32, page_bytes: usize) -> Option<u64> {
    let bank = (slot / bank_pages) as usize;
    let local = u64::from(slot % bank_pages);
    banks
        .get(bank)
        .map(|b| b.device_address + local * page_bytes as u64)
}
