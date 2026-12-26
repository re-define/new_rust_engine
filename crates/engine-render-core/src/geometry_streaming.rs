//! NDAG asset registration and page pool ownership.
//! Requests keep the parent chain live. Installation publishes the new cut
//! only after reserving space for the page and its dependency patches.
mod fixups;
mod install;
mod io;
mod requests;
mod shared_root;
#[cfg(test)]
mod tests;

use crate::layout::{GEOM_ROOT_BANK_PAGES, GEOM_STREAM_BANK_PAGES};
use crate::paging::{PageBudgets, PageLru};
use anyhow::Result;
use engine_assets::{
    FixupChunk, GpuClusterAsset, GpuPagedClusterGroup, PageStreamingState, PagedDagMetadata,
    ROOT_PAGE_BYTES, STREAMING_PAGE_BYTES, decode_streaming_page_blob,
};
#[cfg(test)]
use engine_jobs::io::IoRequest;
use engine_jobs::io::{IoPool, IoReceipt};
use engine_jobs::{PageStreamer, PageStreamerConfig, PageStreamerStats};
use engine_rhi::{BufferCopy, BufferUsage};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, StagingCopyCmd, StagingRingBuffer,
    VulkanDevice,
};
use engine_rhi_vulkan::{MemoryClass, MemoryLocation};
use fixups::PageFlags;
use io::PageTarget;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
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

/// Parent cut error per logical page, reduced once at registration. The
/// renderer only needs a single maximum projected scale across instances.
struct ViewHints {
    errors: Vec<f32>,
    // Streaming-page offsets that crossed a threshold but did not fit
    // the admission budget. Resident pages never enter this list.
    deferred: Vec<u32>,
    pixels_per_unit: f32,
    previous: f32,
}

impl ViewHints {
    const THRESHOLD: f32 = GeometryStreamingSystem::BASE_ERROR_PX / 1.2;
    fn projected_error(&self, index: usize) -> f32 {
        self.errors[index] * self.previous
    }

    fn still_needed(&self, index: usize) -> bool {
        self.projected_error(index) >= Self::THRESHOLD
    }
    fn new(groups: &[GpuPagedClusterGroup], roots: u32, streams: usize) -> Self {
        let mut errors = vec![0.0_f32; streams];
        for g in groups {
            let page = g.count_and_page >> 16;
            if let Some(i) = page.checked_sub(roots)
                && let Some(error) = errors.get_mut(i as usize)
                && g.parent_error.is_finite()
            {
                *error = error.max(g.parent_error);
            }
        }
        Self {
            errors,
            deferred: Vec::new(),
            pixels_per_unit: 0.,
            previous: 0.,
        }
    }
    /// A page may contain fixups for a finer cut even if its own screen
    /// error is small. Propagate projected demand up the topological order
    /// once, so all prefetch parents survive the same upload backlog.
    fn propagate(&mut self, roots: u32, pages: &[PageStreamingState], deps: &[u32]) -> Result<()> {
        let start = roots as usize;
        debug_assert_eq!(pages.len(), start + self.errors.len());
        for (i, state) in pages[start..].iter().enumerate().rev() {
            let first = state.deps_start as usize;
            let parents = deps
                .get(first..first + usize::from(state.deps_count))
                .ok_or_else(|| anyhow::anyhow!("invalid page dependency range"))?;
            for &page in parents {
                if let Some(parent) = page.checked_sub(roots) {
                    let parent = parent as usize;
                    anyhow::ensure!(parent < i, "unordered geometry page dependency");
                    self.errors[parent] = self.errors[parent].max(self.errors[i]);
                }
            }
        }
        Ok(())
    }

    fn pause(&mut self) {
        // Do not acknowledge a finer cut until the dispatcher has room.
        self.previous = self.previous.min(std::mem::take(&mut self.pixels_per_unit));
        if self.previous == 0. {
            self.deferred.clear();
        }
    }
    fn collect(
        &mut self,
        aid: u32,
        resident: &[Option<u32>],
        pending: &[bool],
        out: &mut Vec<(u32, u32)>,
    ) {
        let current = std::mem::take(&mut self.pixels_per_unit);
        let previous = std::mem::replace(&mut self.previous, current);
        let threshold = Self::THRESHOLD;
        let wanted = |i: usize, error: f32| {
            error * current >= threshold && resident[i].is_none() && !pending[i]
        };
        // Retry unmet work while the view still needs it. Any page that
        // crossed the threshold again is handled by the main scan below.
        for index in self.deferred.drain(..) {
            let i = index as usize;
            let error = self.errors[i];
            if error * previous >= threshold && wanted(i, error) {
                out.push((index, aid));
            }
        }
        // Lead the GPU cut by 20%. Never pin or refresh resident pages.
        if current > previous {
            for (i, &error) in self.errors.iter().enumerate() {
                if error * previous < threshold && wanted(i, error) {
                    out.push((i as u32, aid));
                }
            }
        }
    }
}

struct RegisteredDagAsset {
    hints: ViewHints,
    generation: u64,
    accept_requests_at: u64,
    bvh_buf: GpuBuffer,
    groups_buf: GpuBuffer,
    asset_desc_buf: GpuBuffer,
    group_count: usize,
    page_states: Vec<PageStreamingState>,
    page_dependencies: Vec<u32>,
    num_root_pages: u32,
    num_streaming_pages: u32,
    has_voxel_bricks: bool,
    file_path: Option<PathBuf>,
    in_memory_streaming_blobs: Option<Vec<Vec<u8>>>,
    roots: Vec<RootPage>,
    /// Maps streaming page `(page_idx - num_root_pages)` -> physical slot in `stream_pool_buf`.
    stream_to_phys: Vec<Option<u32>>,
    /// Prevents duplicate page IO requests for the same streaming page while in flight.
    stream_pending_io: Vec<bool>,
    /// Last streaming tick (`frame_counter`) at which GPU feedback (or a dependent child) requested each
    /// streaming page; ready-but-uninstalled pages that stop being requested are dropped (UE `PendingPages` aging).
    stream_last_request_frame: Vec<u64>,
    stream_priority: Vec<u16>,
}

impl RegisteredDagAsset {
    fn streaming_parents(&self, page: u32) -> impl Iterator<Item = u32> + '_ {
        let state = self.page_states[page as usize];
        let start = state.deps_start as usize;
        self.page_dependencies[start..start + state.deps_count as usize]
            .iter()
            .copied()
            .filter(|&parent| parent >= self.num_root_pages)
    }

    fn stream_slot(&self, page: u32) -> Option<u32> {
        let index = page.checked_sub(self.num_root_pages)? as usize;
        self.stream_to_phys.get(index).copied().flatten()
    }

    fn orphaned(&self, page: u32) -> bool {
        self.streaming_parents(page).any(|parent| {
            let i = (parent - self.num_root_pages) as usize;
            self.stream_to_phys[i].is_none() && !self.stream_pending_io[i]
        })
    }

    fn parent_slots(&self, page: u32) -> impl Iterator<Item = Option<u32>> + '_ {
        self.streaming_parents(page).map(|p| self.stream_slot(p))
    }
}

struct RootPage {
    slot: u32,
    shared_bin: Option<u32>,
    flags: PageFlags,
}

struct ResidentStreamingPage {
    runtime_asset_id: u32,
    resource_page_idx: u32,
    lod_level: u8,
    last_used_timeline: u64,
    /// A page cannot be evicted while any of its children are resident.
    child_resident_count: u32,
    fixup: FixupChunk,
    flags: PageFlags,
}

enum RootUploadPayload {
    Full(Vec<u8>),
    Slices(Vec<shared_root::SharedSliceUpload>),
}

impl RootUploadPayload {
    fn byte_len(&self) -> u64 {
        match self {
            Self::Full(bytes) => bytes.len() as u64,
            Self::Slices(slices) => slices.iter().map(|s| s.bytes.len() as u64 + 16).sum(),
        }
    }
}

struct PendingRootUpload {
    runtime_asset_id: u32,
    phys_slot: u32,
    shared_bin: Option<u32>,
    payload: RootUploadPayload,
    fixup: FixupChunk,
}

struct ReadyStreamingPage {
    receipt: Option<IoReceipt>,
    runtime_asset_id: u32,
    resource_page_idx: u32,
    fixup: FixupChunk,
    payload: Vec<u8>,
}

impl ReadyStreamingPage {
    fn decode(
        runtime_asset_id: u32,
        resource_page_idx: u32,
        state: PageStreamingState,
        raw: &[u8],
    ) -> Option<Self> {
        let (fixup, payload) = decode_streaming_page_blob(raw, state.fixup_size, state.page_size)?;
        Some(Self {
            receipt: None,
            runtime_asset_id,
            resource_page_idx,
            fixup,
            payload,
        })
    }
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
    shared_roots: shared_root::SharedRootPool,
    free_stream_slots: Vec<u32>,
    resident_stream: Vec<Option<ResidentStreamingPage>>,
    /// Stable order by last-use timeline, LOD and physical slot.
    lru: PageLru,
    assets: Vec<Option<RegisteredDagAsset>>,
    free_asset_ids: Vec<u32>,
    generation: u64,
    pending_root_uploads: VecDeque<PendingRootUpload>,
    ready_stream_pages: Vec<ReadyStreamingPage>,
    /// Protect parents from the time their children enter I/O, including the install frame.
    // Traversal scratch is reused across requests and frames.
    ancestors: Vec<u32>,
    requests: Vec<(u32, u16, bool)>,
    pending_parents: HashSet<u32>,
    /// Indexed by runtime asset id. Consumers can detect changes even after a skipped frame.
    pub(crate) revisions: Vec<u32>,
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
    // GPU requests always carry at least one unit of error priority.
    // CPU hints may fill free slots but must yield to either GPU view.
    const PREFETCH_PRIORITY: u16 = 0;
    const MAIN_PRIORITY: u16 = 1 << 15;
    pub const MAX_ROOT_PAGES: u32 = GEOM_ROOT_BANK_PAGES * GEOM_ROOT_BANKS as u32;
    pub const MAX_STREAMING_PAGES: u32 = crate::layout::GEOM_MAX_STREAM_PAGES;
    pub const MAX_REGISTERED_ASSETS: usize = 4_096;
    /// Per-frame GPU keep-alive bitmask, one bit per physical slot.
    pub const USED_BITS_WORDS: usize = (Self::MAX_STREAMING_PAGES as usize) / 32;
    /// Maximum outstanding (in-flight disk reads + decoded-but-uninstalled) streaming pages
    /// (UE `r.Nanite.Streaming.MaxPendingPages`): bounds CPU memory to `128 × 128 KiB = 16 MiB`.
    pub const MAX_PENDING_PAGES: u32 = 128;
    /// Ready pages not re-requested by GPU feedback within this many streaming ticks (frames) are dropped.
    pub const PENDING_PAGE_MAX_AGE_FRAMES: u64 = 6;

    pub fn new(device: Arc<VulkanDevice>, pool: &IoPool) -> Result<Self> {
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

        Ok(Self {
            device,
            streamer,
            root_banks: Vec::new(),
            stream_banks: Vec::new(),
            max_stream_pages: Self::MAX_STREAMING_PAGES,
            voxel_asset_count: 0,
            free_root_slots: Vec::new(),
            shared_roots: shared_root::SharedRootPool::default(),
            free_stream_slots: Vec::new(),
            resident_stream,
            lru: PageLru::default(),
            assets: Vec::with_capacity(128),
            free_asset_ids: Vec::new(),
            generation: 0,
            pending_root_uploads: VecDeque::new(),
            ready_stream_pages: Vec::new(),
            ancestors: Vec::new(),
            requests: Vec::new(),
            pending_parents: HashSet::new(),
            revisions: vec![0; Self::MAX_REGISTERED_ASSETS],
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
    pub(crate) fn can_grow_stream_pool(&self) -> bool {
        self.stats.stream_pages_capacity < self.max_stream_pages
            && self.stream_banks.len() < GEOM_STREAM_BANKS
    }

    #[inline]
    pub(crate) fn stream_unallocated_slots(&self) -> usize {
        self.max_stream_pages
            .saturating_sub(self.stats.stream_pages_capacity) as usize
    }

    /// Grow the streaming page pool by one 32 MiB bank (`GEOM_STREAM_BANK_PAGES = 256` slots)
    /// when free slots are exhausted and capacity remains below `max_stream_pages`.
    pub(crate) fn ensure_stream_bank(&mut self) -> Result<bool> {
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
        std::array::from_fn(|i| self.stream_banks.get(i).map_or(0, |b| b.device_address))
    }

    pub(crate) fn stream_bank_handles(&self) -> [engine_rhi::BufferHandle; GEOM_STREAM_BANKS] {
        std::array::from_fn(|i| {
            self.stream_banks
                .get(i)
                .map_or(engine_rhi::BufferHandle::null(), |b| b.handle)
        })
    }

    pub fn io_streamer_stats(&self) -> PageStreamerStats {
        self.streamer.stats()
    }

    fn reserve_roots(&mut self, count: usize) -> Result<bool> {
        let occupied = self.stats.root_pages_capacity as usize - self.free_root_slots.len();
        if occupied + count > Self::MAX_ROOT_PAGES as usize {
            return Ok(false);
        }
        // Grow in 32 MiB steps. Existing frames keep their bank table, even
        // if the next view registers enough meshes to add several banks.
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
            self.stats.root_pages_capacity = end;
        }
        Ok(true)
    }

    pub(crate) fn root_addresses(&self) -> [u64; GEOM_ROOT_BANKS] {
        std::array::from_fn(|i| self.root_banks.get(i).map_or(0, |b| b.device_address))
    }

    /// Upload immutable metadata, then queue root pages for the next transfer batch.
    /// Returns the runtime asset index and descriptor address.
    pub fn register_asset(
        &mut self,
        mesh_name: &str,
        meta: PagedDagMetadata,
    ) -> Result<Option<(u32, u64)>> {
        if self.free_asset_ids.is_empty() && self.assets.len() >= Self::MAX_REGISTERED_ASSETS {
            return Ok(None);
        }
        let nr = meta.num_root_pages as usize;
        anyhow::ensure!(
            meta.root_pages.len() == nr && meta.page_states.len() >= nr,
            "Invalid root metadata for {mesh_name}"
        );
        let ns = meta.num_streaming_pages as usize;
        anyhow::ensure!(
            nr + ns == meta.page_states.len(),
            "Invalid page count for {mesh_name}"
        );
        let mut hints = ViewHints::new(&meta.groups, meta.num_root_pages, ns);
        hints.propagate(
            meta.num_root_pages,
            &meta.page_states,
            &meta.page_dependencies,
        )?;
        // Check if this small single-root, zero-streaming, non-voxel asset qualifies for dense
        // packing into a shared 64 KiB `RootPage` (zero-race fixed-offset append).
        let shared_candidate = if nr == 1
            && ns == 0
            && !meta.has_voxel_bricks
            && meta.voxel_cluster_count == 0
        {
            shared_root::ParsedSmallRoot::try_parse(&meta.root_pages[0].1)
        } else {
            None
        };
        let slots_needed = match &shared_candidate {
            Some(parsed) if self.shared_roots.fits_open_bin(parsed) => 0,
            Some(_) => 1,
            None => nr,
        };
        if nr == 0 || (slots_needed > 0 && !self.reserve_roots(slots_needed)?) {
            return Ok(None);
        }
        let reuse = self.free_asset_ids.last().copied();
        let runtime_asset_id = reuse.unwrap_or(self.assets.len() as u32);

        let allocate = |name: &str, data: &[u8]| {
            GpuBuffer::new(
                Arc::clone(&self.device),
                MemoryClass::Geometry,
                &format!("{name}_{mesh_name}"),
                data.len().max(16) as u64,
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )
        };
        let bvh_bytes = bytemuck::cast_slice(&meta.bvh_nodes);
        let group_bytes = bytemuck::cast_slice(&meta.groups);
        let bvh_buf = allocate("DagBvh", bvh_bytes)?;
        let groups_buf = allocate("DagGrp", group_bytes)?;
        let desc = GpuClusterAsset {
            bvh_bda: bvh_buf.device_address,
            groups_bda: groups_buf.device_address,
            bvh_node_count: meta.bvh_nodes.len() as u32,
            group_count: meta.groups.len() as u32,
            meshlet_count: meta.total_meshlets,
            bvh_depth: meta.bvh_depth,
            voxel_cluster_count: meta.voxel_cluster_count,
            root_group_start: meta.root_group_start,
            root_group_count: meta.root_group_count,
            root_max_error: meta.root_max_error,
            runtime_asset_id,
            num_root_pages: meta.num_root_pages,
            num_streaming_pages: meta.num_streaming_pages,
            flags: u32::from(meta.has_voxel_bricks) | (u32::from(meta.has_skin_stream) << 1),
        };
        let desc_bytes = bytemuck::bytes_of(&desc);
        let asset_desc_buf = allocate("DagDesc", desc_bytes)?;
        // One staging allocation backs disjoint copies into the three new buffers.
        let uploads = [
            (&bvh_buf, bvh_bytes),
            (&groups_buf, group_bytes),
            (&asset_desc_buf, desc_bytes),
        ];
        let mut staging = GpuBuffer::new(
            Arc::clone(&self.device),
            MemoryClass::Upload,
            "StageDagMetadata",
            uploads.iter().map(|(_, bytes)| bytes.len() as u64).sum(),
            BufferUsage::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        let mut offset = 0;
        for (_, bytes) in uploads {
            if !bytes.is_empty() {
                staging.write_mapped(offset, bytes)?;
                offset += bytes.len();
            }
        }
        self.device.immediate_transfer_submit(|enc| {
            let mut src_offset = 0;
            for (buffer, bytes) in uploads {
                if bytes.is_empty() {
                    continue;
                }
                let size = bytes.len() as u64;
                enc.copy_buffer(
                    staging.handle,
                    buffer.handle,
                    &[BufferCopy {
                        src_offset,
                        dst_offset: 0,
                        size,
                    }],
                );
                src_offset += size;
            }
        })?;

        let mut roots = Vec::with_capacity(nr);
        if let Some(parsed) = shared_candidate {
            let (mut fixup, _raw_payload) = meta.root_pages.into_iter().next().unwrap();
            let free_slots = &mut self.free_root_slots;
            let (place, allocated_new) = self
                .shared_roots
                .allocate(parsed, &mut fixup, || free_slots.pop())
                .expect("reserved root slot for shared bin");
            if allocated_new {
                self.stats.root_pages_resident += 1;
            }
            roots.push(RootPage {
                slot: place.phys_slot,
                shared_bin: Some(place.bin_id),
                flags: PageFlags::default(),
            });
            self.pending_root_uploads.push_back(PendingRootUpload {
                runtime_asset_id,
                phys_slot: place.phys_slot,
                shared_bin: Some(place.bin_id),
                payload: RootUploadPayload::Slices(place.slices),
                fixup,
            });
        } else {
            for (fixup, mut payload) in meta.root_pages {
                let slot = self.free_root_slots.pop().unwrap();
                roots.push(RootPage {
                    slot,
                    shared_bin: None,
                    flags: PageFlags::prepare(&mut payload, runtime_asset_id),
                });
                self.pending_root_uploads.push_back(PendingRootUpload {
                    runtime_asset_id,
                    phys_slot: slot,
                    shared_bin: None,
                    payload: RootUploadPayload::Full(payload),
                    fixup,
                });
            }
            self.stats.root_pages_resident += nr as u32;
        }

        let streamable_bytes: u64 = meta.page_states[nr..]
            .iter()
            .map(|s| s.page_size as u64)
            .sum();
        self.stats.total_streamable_bytes += streamable_bytes;

        let has_voxel_bricks = meta.has_voxel_bricks || meta.voxel_cluster_count > 0;
        if has_voxel_bricks {
            self.voxel_asset_count += 1;
        }
        let asset_bda = asset_desc_buf.device_address;
        self.generation += 1;
        let asset = RegisteredDagAsset {
            generation: self.generation,
            // GPU feedback only carries the numerical ID. Wait for all slots
            // that may still contain a request for its old occupant.
            accept_requests_at: if reuse.is_some() {
                self.frame_counter + MAX_FRAMES_IN_FLIGHT as u64 + 1
            } else {
                0
            },
            bvh_buf,
            groups_buf,
            asset_desc_buf,
            hints,
            group_count: meta.groups.len(),
            page_states: meta.page_states,
            page_dependencies: meta.page_dependencies,
            num_root_pages: meta.num_root_pages,
            num_streaming_pages: meta.num_streaming_pages,
            has_voxel_bricks,
            file_path: meta.file_path,
            in_memory_streaming_blobs: meta.in_memory_streaming_blobs,
            roots,
            stream_to_phys: vec![None; ns],
            stream_pending_io: vec![false; ns],
            stream_last_request_frame: vec![0u64; ns],
            stream_priority: vec![0; ns],
        };
        if let Some(reused) = self.free_asset_ids.pop() {
            self.assets[reused as usize] = Some(asset);
        } else {
            self.assets.push(Some(asset));
        }

        Ok(Some((runtime_asset_id, asset_bda)))
    }

    /// Release a whole asset, including pending roots and every descendant. No
    /// survivor can reference its layer of the page DAG. Reusing a GPU page
    /// is ordered by the transfer queue's previous-frame timeline wait.
    pub(crate) fn unregister_asset(
        &mut self,
        id: u32,
        retire: u64,
        deferred: &DeferredDeletionQueue,
    ) {
        let Some(asset) = self.assets.get_mut(id as usize).and_then(Option::take) else {
            return;
        };
        if asset.has_voxel_bricks {
            self.voxel_asset_count = self.voxel_asset_count.saturating_sub(1);
        }
        self.pending_root_uploads
            .retain(|r| r.runtime_asset_id != id || r.shared_bin.is_some());
        self.streamer.cancel_where(|key| key.unit_id == id);
        self.ready_stream_pages.retain(|r| {
            if r.runtime_asset_id != id {
                return true;
            }
            if let Some(receipt) = &r.receipt {
                receipt.finish("PageDiscard", self.frame_id)
            }
            false
        });
        for &slot in asset.stream_to_phys.iter().flatten() {
            let page = self.resident_stream[slot as usize].take().unwrap();
            debug_assert_eq!(page.runtime_asset_id, id);
            self.lru
                .remove(slot, page.lod_level.into(), page.last_used_timeline);
            self.pending_parents.remove(&slot);
            self.free_stream_slots.push(slot);
            self.stats.total_pages_retired += 1;
        }
        self.stats.total_streamable_bytes -= asset.page_states[asset.num_root_pages as usize..]
            .iter()
            .map(|s| u64::from(s.page_size))
            .sum::<u64>();
        for r in asset.roots {
            if let Some(bin_id) = r.shared_bin {
                if let Some(reclaimed_slot) = self.shared_roots.release(bin_id) {
                    self.free_root_slots.push(reclaimed_slot);
                    self.stats.root_pages_resident -= 1;
                }
            } else {
                self.free_root_slots.push(r.slot);
                self.stats.root_pages_resident -= 1;
            }
        }
        self.free_asset_ids.push(id);
        self.revisions[id as usize] = self.revisions[id as usize].wrapping_add(1);
        deferred.push(
            retire,
            (asset.bvh_buf, asset.groups_buf, asset.asset_desc_buf),
        );
    }
}
