//! Real UE 5.7+ Cluster-Page-Level On-Demand Virtual Geometry Streaming Engine (`geometry_streaming.rs`).
//!
//! Eliminates full-asset cluster/vertex/index VRAM residency via:
//! 1. **Dedicated `GpuOnly` Physical Geometry Page Pools**:
//!    - Root Page Pool (`geom_root_pool_buf`): `512 × 64 KiB = 32 MiB` (permanently pinned root cuts)
//!    - Streaming Page Pool (`geom_stream_pool_buf`): `2048 × 128 KiB = 256 MiB` (on-demand LRU managed)
//! 2. **Asynchronous Background `DiskIoService` + Dedicated Transfer Queue DMA**:
//!    - Startup reads ONLY `NDAG` v10 metadata + pinned 64 KiB Root Pages (`PagedDagMetadata::load_from_file`).
//!    - GPU BVH traversal emits deduplicated `(runtime_asset_id, resource_page_idx, priority)` requests
//!      whenever a `MESHLET_FLAG_STREAMING_LEAF` parent cluster fails `self_px <= cut_thresh`, plus
//!      a 2048-bit `geom_page_used_bits_buf` keep-alive bitmask marking resident streaming pages in use.
//!    - `DiskIoService` seeks directly to `PageStreamingState.bulk_offset` on disk (with CRC32 verification)
//!      without stalling GT or RT, and delivers `[FixupChunk || GpuGeomPagePayload]` blobs to RT.
//! 3. **Watertight `FFixupChunk` Install / Uninstall + Zero-WAW Transfer Coalescing**:
//!    - Enforces topological dependency ordering (`AddParentRequests` + `child_resident_count` refcounts)
//!      so parents ALWAYS install before children and children ALWAYS evict before parents.
//!    - Keep one ordered LRU entry per streaming slot. Check completion, resident children
//!      and pending parent references before evicting the oldest eligible page.
//!    - All page uploads and 4-byte `resident_page_cluster` / `MESHLET_FLAG_STREAMING_LEAF` fixups
//!      coalesce strictly before emitting `StagingCopyCmd`s (zero overlapping Transfer WAW hazards!).

use crate::layout::DAG_BRICK_JOINT_SHIFT;
use crate::paging::{PageBudgets, PageLru};
use anyhow::{Context, Result};
use ash::vk;
use engine_assets::{
    DiskIoService, FIXUP_FLAG_INSTALLED, FixupChunk, GpuClusterAsset, GpuGeomPageHeader,
    GpuMeshlet, GpuPagedClusterGroup, GpuVoxelBrick, MESHLET_FLAG_STREAMING_LEAF,
    MESHLET_FLAG_VOXEL_BRICKS, PHYS_PAGE_INVALID, PageReadRequest, PageStreamingState, PageTarget,
    PagedDagMetadata, ROOT_PAGE_BYTES, STREAMING_PAGE_BYTES, decode_streaming_page_blob,
    pack_page_cluster,
};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, StagingCopyCmd, StagingRingBuffer,
    VulkanDevice,
};
use gpu_allocator::MemoryLocation;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

/// Byte offset of `GpuMeshlet.flags` inside the 96-byte `GpuMeshlet` struct!
const MESHLET_FLAGS_BYTE_OFF: usize = std::mem::offset_of!(GpuMeshlet, flags);
/// Byte offset of `GpuPagedClusterGroup.resident_page_cluster` inside the 32-byte group struct!
const GROUP_RESIDENT_BYTE_OFF: usize =
    std::mem::offset_of!(GpuPagedClusterGroup, resident_page_cluster);

#[derive(Clone, Copy, Debug, Default)]
pub struct GeomStreamStats {
    pub root_pages_resident: u32,
    pub root_pages_capacity: u32,
    pub stream_pages_resident: u32,
    pub stream_pages_capacity: u32,
    pub pages_uploaded_this_frame: u32,
    pub pages_evicted_this_frame: u32,
    pub total_pages_streamed_in: u64,
    pub total_pages_evicted: u64,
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
    pages: Vec<(u32, f32)>,
    pixels_per_unit: f32,
    previous: f32,
}

impl ViewHints {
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
        // Logical page numbers are topological, coarse to fine.
        let pages = errors
            .into_iter()
            .enumerate()
            .filter(|(_, error)| *error > 0.)
            .map(|(i, error)| (roots + i as u32, error))
            .collect();
        Self {
            pages,
            pixels_per_unit: 0.,
            previous: 0.,
        }
    }

    fn collect(
        &mut self,
        aid: u32,
        resident: &[Option<u32>],
        pending: &[bool],
        roots: u32,
        out: &mut Vec<(u32, u32)>,
    ) {
        let current = std::mem::take(&mut self.pixels_per_unit);
        let previous = std::mem::replace(&mut self.previous, current);
        // Lead the GPU cut by 20%. Only crossing into a finer band creates
        // demand. Never refresh LRU for speculative, already resident pages.
        if current <= previous {
            return;
        }
        let threshold = GeometryStreamingSystem::BASE_ERROR_PX / 1.2;
        for &(page, error) in &self.pages {
            let i = (page - roots) as usize;
            if error * previous < threshold
                && error * current >= threshold
                && resident[i].is_none()
                && !pending[i]
            {
                out.push((page - roots, aid));
            }
        }
    }
}

struct RegisteredDagAsset {
    hints: ViewHints,
    generation: u64,
    accept_requests_at: u64,
    _bvh_buf: GpuBuffer,
    groups_buf: GpuBuffer,
    _asset_desc_buf: GpuBuffer,
    groups_cpu: Vec<GpuPagedClusterGroup>,
    page_states: Vec<PageStreamingState>,
    page_dependencies: Vec<u32>,
    num_root_pages: u32,
    num_streaming_pages: u32,
    file_path: Option<PathBuf>,
    in_memory_streaming_blobs: Option<Vec<Vec<u8>>>,
    /// Physical root-pool slot for each root page `0..num_root_pages`.
    root_phys_slots: Vec<u32>,
    root_fixups: Vec<FixupChunk>,
    root_meshlets_off: Vec<u32>,
    root_meshlet_flags: Vec<Vec<u32>>,
    /// Maps streaming page `(page_idx - num_root_pages)` -> physical slot in `stream_pool_buf`.
    stream_to_phys: Vec<Option<u32>>,
    /// Prevents duplicate `DiskIoService` requests for the same streaming page while in flight.
    stream_pending_io: Vec<bool>,
    /// Last streaming tick (`frame_counter`) at which GPU feedback (or a dependent child) requested each
    /// streaming page; ready-but-uninstalled pages that stop being requested are dropped (UE `PendingPages` aging).
    stream_last_request_frame: Vec<u64>,
    stream_priority: Vec<u16>,
}

struct ResidentStreamingPage {
    runtime_asset_id: u32,
    resource_page_idx: u32,
    lod_level: u8,
    last_used_timeline: u64,
    /// Number of currently-resident finer streaming pages depending on this page (UE5 `RefCount`).
    /// Never evicted while `> 0` so children always evict strictly before parents!
    child_resident_count: u32,
    fixup: FixupChunk,
    meshlets_off: u32,
    meshlet_flags: Vec<u32>,
}

struct PendingRootUpload {
    runtime_asset_id: u32,
    root_page_idx: u32,
    phys_slot: u32,
    payload: Vec<u8>,
}

struct ReadyStreamingPage {
    runtime_asset_id: u32,
    resource_page_idx: u32,
    fixup: FixupChunk,
    payload: Vec<u8>,
}

/// Render-thread owner of the 64 KiB Root / 128 KiB Streaming `GpuOnly` Physical Geometry Page Pools,
/// `DiskIoService`, `FFixupChunk` residency state machine, and `O(log N)` LRU page cache.
pub struct GeometryStreamingSystem {
    device: Arc<VulkanDevice>,
    io: DiskIoService,
    /// `GpuOnly` 64 KiB pinned Root Geometry Page Pool (`MAX_ROOT_PAGES × 64 KiB = 32 MiB`).
    pub root_pool_buf: GpuBuffer,
    /// `GpuOnly` 128 KiB on-demand Streaming Geometry Page Pool (`MAX_STREAMING_PAGES × 128 KiB = 256 MiB`,
    /// matching the scale of UE `r.Nanite.Streaming.StreamingPoolSize`).
    pub stream_pool_buf: GpuBuffer,
    free_root_slots: Vec<u32>,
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
    pending_parents: HashSet<u32>,
    /// Indexed by runtime asset id. Consumers can detect changes even after a skipped frame.
    pub(crate) revisions: Vec<u32>,
    io_in_flight: u32,
    /// Monotonic streaming tick counter (one per view) used for pending-page aging.
    frame_counter: u64,
    pub stats: GeomStreamStats,
}

impl GeometryStreamingSystem {
    pub const BASE_ERROR_PX: f32 = 1.65;
    const MAIN_PRIORITY: u16 = 1 << 15;
    pub const MAX_ROOT_PAGES: u32 = 512;
    pub const MAX_STREAMING_PAGES: u32 = 2048;
    pub const MAX_REGISTERED_ASSETS: usize = 4_096;
    /// `uint` words of the per-frame GPU streaming-page keep-alive bitmask (1 bit per physical slot),
    /// mirrored by `GEOM_MAX_STREAM_PAGES` in `shaders/common.slang`.
    pub const USED_BITS_WORDS: usize = (Self::MAX_STREAMING_PAGES as usize) / 32;
    /// Maximum outstanding (in-flight disk reads + decoded-but-uninstalled) streaming pages
    /// (UE `r.Nanite.Streaming.MaxPendingPages`): bounds CPU memory to `128 × 128 KiB = 16 MiB`.
    pub const MAX_PENDING_PAGES: u32 = 128;
    /// Ready pages not re-requested by GPU feedback within this many streaming ticks (frames) are dropped.
    pub const PENDING_PAGE_MAX_AGE_FRAMES: u64 = 6;

    pub fn new(device: Arc<VulkanDevice>) -> Result<Self> {
        let io =
            DiskIoService::spawn().context("spawn DiskIoService for GeometryStreamingSystem")?;
        let root_bytes = (Self::MAX_ROOT_PAGES as u64) * (ROOT_PAGE_BYTES as u64);
        let stream_bytes = (Self::MAX_STREAMING_PAGES as u64) * (STREAMING_PAGE_BYTES as u64);
        let usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST;
        let root_pool_buf = GpuBuffer::new(
            Arc::clone(&device),
            "GeomRootPagePool_64KiB_GpuOnly",
            root_bytes,
            usage,
            MemoryLocation::GpuOnly,
        )?;
        let stream_pool_buf = GpuBuffer::new(
            Arc::clone(&device),
            "GeomStreamPagePool_128KiB_GpuOnly",
            stream_bytes,
            usage,
            MemoryLocation::GpuOnly,
        )?;
        let mut free_root_slots = Vec::with_capacity(Self::MAX_ROOT_PAGES as usize);
        for s in (0..Self::MAX_ROOT_PAGES).rev() {
            free_root_slots.push(s);
        }
        let mut free_stream_slots = Vec::with_capacity(Self::MAX_STREAMING_PAGES as usize);
        for s in (0..Self::MAX_STREAMING_PAGES).rev() {
            free_stream_slots.push(s);
        }
        let mut resident_stream = Vec::with_capacity(Self::MAX_STREAMING_PAGES as usize);
        resident_stream.resize_with(Self::MAX_STREAMING_PAGES as usize, || None);

        Ok(Self {
            device,
            io,
            root_pool_buf,
            stream_pool_buf,
            free_root_slots,
            free_stream_slots,
            resident_stream,
            lru: PageLru::default(),
            assets: Vec::with_capacity(128),
            free_asset_ids: Vec::new(),
            generation: 0,
            pending_root_uploads: VecDeque::new(),
            ready_stream_pages: Vec::new(),
            pending_parents: HashSet::new(),
            revisions: vec![0; Self::MAX_REGISTERED_ASSETS],
            io_in_flight: 0,
            frame_counter: 0,
            stats: GeomStreamStats {
                root_pages_capacity: Self::MAX_ROOT_PAGES,
                stream_pages_capacity: Self::MAX_STREAMING_PAGES,
                ..Default::default()
            },
        })
    }

    #[inline]
    pub fn root_pool_bda(&self) -> u64 {
        self.root_pool_buf.device_address
    }

    #[inline]
    pub fn stream_pool_bda(&self) -> u64 {
        self.stream_pool_buf.device_address
    }

    /// Voxel vote weights in the archive are truncated to four influences.
    /// Culling needs the union of the joints actually used by the rasterizer.
    /// Zero denotes a heterogeneous or unrepresentable range, walked per brick.
    fn brick_joint_bits(payload: &[u8], hdr: &GpuGeomPageHeader, m: &GpuMeshlet) -> u32 {
        let stride = size_of::<GpuVoxelBrick>();
        let start = hdr.bricks_off as usize + m.vertex_offset as usize * stride;
        let Some(bytes) = payload.get(start..start + m.vertex_count as usize * stride) else {
            return 0;
        };
        let mut bits = 0;
        let mut side = 0.;
        for raw in bytes.chunks_exact(stride) {
            let brick = bytemuck::pod_read_unaligned::<GpuVoxelBrick>(raw);
            if brick.joint_idx >= 16 - DAG_BRICK_JOINT_SHIFT
                || (bits != 0 && brick.origin_size[3] != side)
            {
                return 0;
            }
            side = brick.origin_size[3];
            bits |= 1 << (DAG_BRICK_JOINT_SHIFT + brick.joint_idx);
        }
        bits
    }

    /// Patch the runtime copy only. Retain identical flags in the install and
    /// eviction cache so toggling the leaf bit cannot lose the brick joint mask.
    fn prepare_page(payload: &mut [u8], id: u32) -> (u32, Vec<u32>) {
        let Some(header) = payload.get_mut(..size_of::<GpuGeomPageHeader>()) else {
            return (0, Vec::new());
        };
        let mut hdr = bytemuck::pod_read_unaligned::<GpuGeomPageHeader>(header);
        hdr.runtime_asset_id = id;
        header.copy_from_slice(bytemuck::bytes_of(&hdr));
        let start = hdr.meshlets_off as usize;
        let stride = size_of::<GpuMeshlet>();
        let count = (hdr.cluster_count as usize).min(payload.len().saturating_sub(start) / stride);
        let mut flags = Vec::with_capacity(count);
        for c in 0..count {
            let off = start + c * stride;
            let m = bytemuck::pod_read_unaligned::<GpuMeshlet>(&payload[off..off + stride]);
            let mut word = m.flags;
            if word & MESHLET_FLAG_VOXEL_BRICKS != 0 {
                const JOINT_BITS: u32 = 0xffff & (u32::MAX << DAG_BRICK_JOINT_SHIFT);
                word = (word & !JOINT_BITS) | Self::brick_joint_bits(payload, &hdr, &m);
                let dst = off + MESHLET_FLAGS_BYTE_OFF;
                payload[dst..dst + 4].copy_from_slice(&word.to_le_bytes());
            }
            flags.push(word);
        }
        (hdr.meshlets_off, flags)
    }

    /// Register a baked `PagedDagMetadata` asset:
    /// - Uploads ONLY `bvh_buf`, initial `groups_buf`, and 64-byte `GpuClusterAsset` immediately
    ///   (brand-new buffers -> zero Frame N-1 hazard!).
    /// - Queues its pinned 64 KiB Root Page(s) onto the per-frame Transfer DMA batch (zero SyncVal hazard!)
    ///   and leaves ALL 128 KiB Streaming Pages on disk for on-demand `DiskIoService` streaming!
    ///
    /// Returns `(runtime_asset_id, cluster_asset_bda, has_voxel_bricks)`.
    pub fn register_asset(
        &mut self,
        mesh_name: &str,
        meta: PagedDagMetadata,
    ) -> Result<Option<(u32, u64, bool)>> {
        if self.free_asset_ids.is_empty() && self.assets.len() >= Self::MAX_REGISTERED_ASSETS {
            return Ok(None);
        }
        let nr = meta.num_root_pages as usize;
        if nr == 0 || self.free_root_slots.len() < nr {
            return Ok(None);
        }
        let reuse = self.free_asset_ids.last().copied();
        let runtime_asset_id = reuse.unwrap_or(self.assets.len() as u32);

        // Allocate brand-new per-asset `GpuOnly` metadata buffers (tiny: BVH + Groups + 64B Desc!)
        let bvh_bytes: &[u8] = bytemuck::cast_slice(&meta.bvh_nodes);
        let grp_bytes: &[u8] = bytemuck::cast_slice(&meta.groups);
        let usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST;
        let bvh_buf = GpuBuffer::new(
            Arc::clone(&self.device),
            &format!("DagBvh_{mesh_name}"),
            bvh_bytes.len().max(16) as u64,
            usage,
            MemoryLocation::GpuOnly,
        )?;
        let groups_buf = GpuBuffer::new(
            Arc::clone(&self.device),
            &format!("DagGrp_{mesh_name}"),
            grp_bytes.len().max(16) as u64,
            usage,
            MemoryLocation::GpuOnly,
        )?;
        let mut aflags = 0u32;
        if meta.has_voxel_bricks {
            aflags |= 1 << 0;
        }
        if meta.has_skin_stream {
            aflags |= 1 << 1;
        }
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
            flags: aflags,
        };
        let desc_bytes = bytemuck::bytes_of(&desc);
        let asset_desc_buf = GpuBuffer::new(
            Arc::clone(&self.device),
            &format!("DagDesc_{mesh_name}"),
            desc_bytes.len() as u64,
            usage,
            MemoryLocation::GpuOnly,
        )?;

        // Upload brand-new per-asset metadata buffers in ONE immediate transfer batch (never aliases live buffers!)
        let mut stg_bvh = GpuBuffer::new(
            Arc::clone(&self.device),
            "StageDagBvh",
            bvh_bytes.len().max(16) as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        if !bvh_bytes.is_empty() {
            stg_bvh.write_mapped(0, bvh_bytes)?;
        }
        let mut stg_grp = GpuBuffer::new(
            Arc::clone(&self.device),
            "StageDagGrp",
            grp_bytes.len().max(16) as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        if !grp_bytes.is_empty() {
            stg_grp.write_mapped(0, grp_bytes)?;
        }
        let mut stg_desc = GpuBuffer::new(
            Arc::clone(&self.device),
            "StageDagDesc",
            desc_bytes.len() as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        stg_desc.write_mapped(0, desc_bytes)?;

        self.device.immediate_transfer_submit(|cmd| unsafe {
            let cp = |src: vk::Buffer, dst: vk::Buffer, sz: u64| {
                self.device.device.cmd_copy_buffer(
                    cmd,
                    src,
                    dst,
                    &[vk::BufferCopy {
                        src_offset: 0,
                        dst_offset: 0,
                        size: sz,
                    }],
                );
            };
            cp(stg_bvh.handle, bvh_buf.handle, bvh_buf.size);
            cp(stg_grp.handle, groups_buf.handle, groups_buf.size);
            cp(stg_desc.handle, asset_desc_buf.handle, asset_desc_buf.size);
        })?;
        drop((stg_bvh, stg_grp, stg_desc));

        // Allocate pinned 64 KiB Root Pool slots and enqueue root page DMAs for next Transfer batch
        let mut root_phys_slots = Vec::with_capacity(nr);
        let mut root_fixups = Vec::with_capacity(nr);
        let mut root_meshlets_off = Vec::with_capacity(nr);
        let mut root_meshlet_flags = Vec::with_capacity(nr);
        for (rp_idx, (fixup, mut payload)) in meta.root_pages.into_iter().enumerate() {
            let phys_slot = self.free_root_slots.pop().unwrap();
            let (m_off, m_flags) = Self::prepare_page(&mut payload, runtime_asset_id);
            root_phys_slots.push(phys_slot);
            root_fixups.push(fixup);
            root_meshlets_off.push(m_off);
            root_meshlet_flags.push(m_flags);
            self.pending_root_uploads.push_back(PendingRootUpload {
                runtime_asset_id,
                root_page_idx: rp_idx as u32,
                phys_slot,
                payload,
            });
        }

        let streamable_bytes: u64 = meta.page_states[nr..]
            .iter()
            .map(|s| s.page_size as u64)
            .sum();
        self.stats.total_streamable_bytes += streamable_bytes;
        self.stats.root_pages_resident += nr as u32;

        let asset_bda = asset_desc_buf.device_address;
        let has_voxels = meta.has_voxel_bricks;
        let ns = meta.num_streaming_pages as usize;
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
            _bvh_buf: bvh_buf,
            groups_buf,
            _asset_desc_buf: asset_desc_buf,
            hints: ViewHints::new(&meta.groups, meta.num_root_pages, ns),
            groups_cpu: meta.groups,
            page_states: meta.page_states,
            page_dependencies: meta.page_dependencies,
            num_root_pages: meta.num_root_pages,
            num_streaming_pages: meta.num_streaming_pages,
            file_path: meta.file_path,
            in_memory_streaming_blobs: meta.in_memory_streaming_blobs,
            root_phys_slots,
            root_fixups,
            root_meshlets_off,
            root_meshlet_flags,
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

        Ok(Some((runtime_asset_id, asset_bda, has_voxels)))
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
        self.pending_root_uploads
            .retain(|r| r.runtime_asset_id != id);
        self.ready_stream_pages.retain(|r| r.runtime_asset_id != id);
        for &slot in asset.stream_to_phys.iter().flatten() {
            let page = self.resident_stream[slot as usize].take().unwrap();
            debug_assert_eq!(page.runtime_asset_id, id);
            self.lru
                .remove(slot, page.lod_level.into(), page.last_used_timeline);
            self.pending_parents.remove(&slot);
            self.free_stream_slots.push(slot);
            self.stats.total_pages_evicted += 1;
        }
        self.stats.total_streamable_bytes -= asset.page_states[asset.num_root_pages as usize..]
            .iter()
            .map(|s| u64::from(s.page_size))
            .sum::<u64>();
        self.stats.root_pages_resident -= asset.num_root_pages;
        self.free_root_slots.extend(asset.root_phys_slots);
        self.free_asset_ids.push(id);
        self.revisions[id as usize] = self.revisions[id as usize].wrapping_add(1);
        deferred.push(
            retire,
            (asset._bvh_buf, asset.groups_buf, asset._asset_desc_buf),
        );
    }

    fn accept_page_read(&mut self, target: PageTarget, data: Result<Vec<u8>>) {
        let PageTarget {
            unit_id: aid,
            generation,
            page_in_unit: p_idx,
        } = target;
        let Some(asset) = self.assets.get_mut(aid as usize).and_then(Option::as_mut) else {
            return;
        };
        if asset.generation != generation || p_idx < asset.num_root_pages {
            return;
        }
        let s_idx = (p_idx - asset.num_root_pages) as usize;
        if s_idx >= asset.num_streaming_pages as usize {
            return;
        }
        if asset.stream_to_phys[s_idx].is_some() {
            asset.stream_pending_io[s_idx] = false;
            return;
        }
        let st = asset.page_states[p_idx as usize];
        if let Ok(raw) = data
            && let Some((fixup, payload)) =
                decode_streaming_page_blob(&raw, st.fixup_size, st.page_size)
        {
            // Page stays `stream_pending_io` until installed (or aged out) -> zero duplicate reads!
            self.ready_stream_pages.push(ReadyStreamingPage {
                runtime_asset_id: aid,
                resource_page_idx: p_idx,
                fixup,
                payload,
            });
        } else {
            asset.stream_pending_io[s_idx] = false;
        }
    }

    /// Touch a resident streaming page AND recursively touch all of its streaming parent dependencies
    /// so LRU never ages a parent older than an actively rendered child page.
    fn touch_streaming_page_and_ancestors(&mut self, phys_slot: u32, cur_tl: u64) {
        let mut stack: Vec<(u32, u32)> = Vec::with_capacity(8);
        if let Some(res) = self
            .resident_stream
            .get_mut(phys_slot as usize)
            .and_then(|o| o.as_mut())
            && res.last_used_timeline < cur_tl
        {
            self.lru.touch(
                phys_slot,
                res.lod_level.into(),
                Some(res.last_used_timeline),
                cur_tl,
            );
            res.last_used_timeline = cur_tl;
            stack.push((res.runtime_asset_id, res.resource_page_idx));
        }
        while let Some((aid, pidx)) = stack.pop() {
            let Some(asset) = self.assets.get(aid as usize).and_then(Option::as_ref) else {
                continue;
            };
            let Some(&st) = asset.page_states.get(pidx as usize) else {
                continue;
            };
            let nr = asset.num_root_pages;
            let deps = &asset.page_dependencies
                [st.deps_start as usize..(st.deps_start as usize + st.deps_count as usize)];
            for &dep_p in deps {
                if dep_p < nr {
                    continue;
                }
                if let Some(dep_slot) = asset
                    .stream_to_phys
                    .get((dep_p - nr) as usize)
                    .copied()
                    .flatten()
                    && let Some(dep_res) = self
                        .resident_stream
                        .get_mut(dep_slot as usize)
                        .and_then(|o| o.as_mut())
                    && dep_res.last_used_timeline < cur_tl
                {
                    self.lru.touch(
                        dep_slot,
                        dep_res.lod_level.into(),
                        Some(dep_res.last_used_timeline),
                        cur_tl,
                    );
                    dep_res.last_used_timeline = cur_tl;
                    stack.push((aid, dep_p));
                }
            }
        }
    }

    /// Enqueue a streaming page (and recursively any missing non-root parent dependency pages FIRST,
    /// at strictly higher priority `prio + 1`, matching UE `AddParentRequests`!) onto `DiskIoService`.
    /// A page stays `stream_pending_io` from submission until it is installed or dropped, so the same
    /// page is never read twice, and total outstanding pages are bounded by `MAX_PENDING_PAGES`
    /// (UE `MaxPendingPages`): requests beyond the budget are simply re-emitted by GPU feedback later.
    fn request_streaming_page_with_parents(
        &mut self,
        aid: u32,
        req_page: u32,
        prio: u16,
        cur_tl: u64,
        limit: u32,
    ) {
        // `(page, prio, deps_expanded)`: parents are expanded and submitted before their children.
        let mut stack: Vec<(u32, u16, bool)> = vec![(req_page, prio, false)];
        let mut guard = 0u32;
        while let Some((p_idx, p_prio, expanded)) = stack.pop() {
            guard += 1;
            if guard > 4096 {
                break;
            }
            let Some(asset) = self.assets.get_mut(aid as usize).and_then(Option::as_mut) else {
                continue;
            };
            if p_idx < asset.num_root_pages {
                continue;
            }
            let s_idx = (p_idx - asset.num_root_pages) as usize;
            if s_idx >= asset.num_streaming_pages as usize {
                continue;
            }
            let old = asset.stream_priority[s_idx];
            let same_frame = asset.stream_last_request_frame[s_idx] == self.frame_counter;
            if !expanded && same_frame && old >= p_prio {
                continue;
            }
            asset.stream_priority[s_idx] = if same_frame { old.max(p_prio) } else { p_prio };
            asset.stream_last_request_frame[s_idx] = self.frame_counter;
            if let Some(phys_slot) = asset.stream_to_phys[s_idx] {
                self.touch_streaming_page_and_ancestors(phys_slot, cur_tl);
                continue;
            }
            if !expanded {
                let st = asset.page_states[p_idx as usize];
                let nr = asset.num_root_pages;
                stack.push((p_idx, p_prio, true));
                let parent_prio = if p_prio == Self::MAIN_PRIORITY {
                    // Predicted reads keep the lowest main-view priority even
                    // for deep chains. Logical page order installs parents first.
                    p_prio
                } else if p_prio < Self::MAIN_PRIORITY {
                    (p_prio + 1).min(Self::MAIN_PRIORITY - 1)
                } else {
                    p_prio.saturating_add(1)
                };
                for &dp in &asset.page_dependencies
                    [st.deps_start as usize..(st.deps_start as usize + st.deps_count as usize)]
                {
                    if dp >= nr {
                        stack.push((dp, parent_prio, false));
                    }
                }
                continue;
            }
            if asset.stream_pending_io[s_idx] {
                continue;
            }
            // Leave at least half the pending slots available to camera requests.
            let pending_limit = if p_prio < Self::MAIN_PRIORITY {
                Self::MAX_PENDING_PAGES / 2
            } else {
                Self::MAX_PENDING_PAGES
            };
            if self.io_in_flight + (self.ready_stream_pages.len() as u32)
                >= pending_limit.min(limit)
            {
                continue;
            }
            let st = asset.page_states[p_idx as usize];
            asset.stream_pending_io[s_idx] = true;
            if let Some(path) = asset.file_path.clone() {
                self.io.submit(PageReadRequest {
                    priority: p_prio,
                    path,
                    offset: st.bulk_offset,
                    len: st.bulk_size as usize,
                    expected_crc32: Some(st.page_crc32),
                    target: PageTarget {
                        unit_id: aid,
                        generation: asset.generation,
                        page_in_unit: p_idx,
                    },
                });
                self.io_in_flight += 1;
            } else if let Some(blobs) = asset.in_memory_streaming_blobs.as_ref()
                && let Some(raw) = blobs.get(s_idx)
                && let Some((fixup, payload)) =
                    decode_streaming_page_blob(raw, st.fixup_size, st.page_size)
            {
                self.ready_stream_pages.push(ReadyStreamingPage {
                    runtime_asset_id: aid,
                    resource_page_idx: p_idx,
                    fixup,
                    payload,
                });
            } else {
                asset.stream_pending_io[s_idx] = false;
            }
        }
    }

    /// Allocate a free 128 KiB streaming physical slot or evict the oldest evictable leaf page
    /// (`child_resident_count == 0` AND `last_used_timeline <= completed_tl`) via `O(log N)` LRU.
    fn alloc_or_evict_stream_slot(
        &mut self,
        completed_tl: u64,
    ) -> Option<(u32, Option<ResidentStreamingPage>)> {
        if let Some(slot) = self.free_stream_slots.pop() {
            return Some((slot, None));
        }
        let slot = self.lru.take_oldest(completed_tl, |slot| {
            self.resident_stream[slot as usize]
                .as_ref()
                .is_some_and(|res| {
                    res.child_resident_count == 0 && !self.pending_parents.contains(&slot)
                })
        })?;
        Some((slot, self.resident_stream[slot as usize].take()))
    }

    /// Coalesced 4-byte write helper: mutates `full_page_writes` in-place when targeting a page
    /// being uploaded this frame, otherwise inserts into `word_patches` (guaranteed zero WAW!).
    fn queue_u32_write(
        root_buf: vk::Buffer,
        stream_buf: vk::Buffer,
        full_page_writes: &mut BTreeMap<(vk::Buffer, u64), Vec<u8>>,
        word_patches: &mut BTreeMap<(vk::Buffer, u64), u32>,
        dst_buf: vk::Buffer,
        dst_off: u64,
        val: u32,
    ) {
        let page_stride = if dst_buf == root_buf {
            Some(ROOT_PAGE_BYTES as u64)
        } else if dst_buf == stream_buf {
            Some(STREAMING_PAGE_BYTES as u64)
        } else {
            None
        };
        if let Some(stride) = page_stride {
            let page_base = (dst_off / stride) * stride;
            let local_off = (dst_off - page_base) as usize;
            if let Some(bytes) = full_page_writes.get_mut(&(dst_buf, page_base))
                && local_off + 4 <= bytes.len()
            {
                bytes[local_off..local_off + 4].copy_from_slice(&val.to_le_bytes());
                return;
            }
        }
        word_patches.insert((dst_buf, dst_off), val);
    }

    /// Execute UE 5.10-style `FFixupChunk::ApplyFixups` for either Install (`uninstall = false`)
    /// or Eviction (`uninstall = true`), updating CPU mirrors and emitting coalesced GPU patches!
    #[allow(clippy::too_many_arguments)]
    fn apply_page_fixups(
        assets: &mut [Option<RegisteredDagAsset>],
        resident_stream: &mut [Option<ResidentStreamingPage>],
        root_buf: vk::Buffer,
        stream_buf: vk::Buffer,
        full_page_writes: &mut BTreeMap<(vk::Buffer, u64), Vec<u8>>,
        word_patches: &mut BTreeMap<(vk::Buffer, u64), u32>,
        aid: u32,
        is_root: bool,
        phys_slot: u32,
        fixup: &mut FixupChunk,
        uninstall: bool,
    ) {
        let grp_sz = std::mem::size_of::<GpuPagedClusterGroup>() as u64;
        let m_sz = std::mem::size_of::<GpuMeshlet>() as u64;
        let Some(asset) = assets.get_mut(aid as usize).and_then(Option::as_mut) else {
            return;
        };
        let groups_handle = asset.groups_buf.handle;
        let num_root = asset.num_root_pages;

        for gf in &mut fixup.group_fixups {
            let was_installed = (gf.flags & FIXUP_FLAG_INSTALLED) != 0;
            if uninstall != was_installed {
                continue;
            }
            if uninstall {
                gf.flags &= !FIXUP_FLAG_INSTALLED;
            } else {
                gf.flags |= FIXUP_FLAG_INSTALLED;
            }

            // 1. Part fixups: patch `GpuPagedClusterGroup[g].resident_page_cluster`
            let ps = gf.first_part as usize;
            let pe = (ps + gf.num_parts as usize).min(fixup.part_fixups.len());
            for pf in &fixup.part_fixups[ps..pe] {
                let g_idx = pf.group_idx as usize;
                if g_idx >= asset.groups_cpu.len() {
                    continue;
                }
                let new_val = if uninstall {
                    PHYS_PAGE_INVALID
                } else {
                    pack_page_cluster(is_root, phys_slot, pf.first_local_cluster)
                };
                asset.groups_cpu[g_idx].resident_page_cluster = new_val;
                let dst_off = (g_idx as u64) * grp_sz + (GROUP_RESIDENT_BYTE_OFF as u64);
                Self::queue_u32_write(
                    root_buf,
                    stream_buf,
                    full_page_writes,
                    word_patches,
                    groups_handle,
                    dst_off,
                    new_val,
                );
            }

            // 2. Parent fixups: toggle `MESHLET_FLAG_STREAMING_LEAF` on parent cluster(s)!
            let prs = gf.first_parent as usize;
            let pre = (prs + gf.num_parents as usize).min(fixup.parent_fixups.len());
            for par in &fixup.parent_fixups[prs..pre] {
                let pp = par.parent_page_idx;
                let pl = par.parent_local_cluster as usize;
                if pp < num_root {
                    let rp = pp as usize;
                    let r_slot = asset.root_phys_slots[rp];
                    let m_off = asset.root_meshlets_off[rp] as u64;
                    if let Some(fl) = asset.root_meshlet_flags[rp].get_mut(pl) {
                        if uninstall {
                            *fl |= MESHLET_FLAG_STREAMING_LEAF;
                        } else {
                            *fl &= !MESHLET_FLAG_STREAMING_LEAF;
                        }
                        let new_fl = *fl;
                        let dst_off = (r_slot as u64) * (ROOT_PAGE_BYTES as u64)
                            + m_off
                            + (pl as u64) * m_sz
                            + (MESHLET_FLAGS_BYTE_OFF as u64);
                        Self::queue_u32_write(
                            root_buf,
                            stream_buf,
                            full_page_writes,
                            word_patches,
                            root_buf,
                            dst_off,
                            new_fl,
                        );
                    }
                } else {
                    let s_idx = (pp - num_root) as usize;
                    if let Some(p_slot) = asset.stream_to_phys.get(s_idx).copied().flatten()
                        && let Some(pres) = resident_stream[p_slot as usize].as_mut()
                        && let Some(fl) = pres.meshlet_flags.get_mut(pl)
                    {
                        if uninstall {
                            *fl |= MESHLET_FLAG_STREAMING_LEAF;
                        } else {
                            *fl &= !MESHLET_FLAG_STREAMING_LEAF;
                        }
                        let new_fl = *fl;
                        let dst_off = (p_slot as u64) * (STREAMING_PAGE_BYTES as u64)
                            + (pres.meshlets_off as u64)
                            + (pl as u64) * m_sz
                            + (MESHLET_FLAGS_BYTE_OFF as u64);
                        Self::queue_u32_write(
                            root_buf,
                            stream_buf,
                            full_page_writes,
                            word_patches,
                            stream_buf,
                            dst_off,
                            new_fl,
                        );
                    }
                }
            }
        }
    }

    pub(crate) fn hint_view(&mut self, aid: u32, pixels_per_unit: f32) {
        if let Some(Some(asset)) = self.assets.get_mut(aid as usize) {
            asset.hints.pixels_per_unit = asset.hints.pixels_per_unit.max(pixels_per_unit);
        }
    }

    fn prefetch_view(&mut self, cur_tl: u64, installs: usize) {
        self.stats.prefetched_pages = 0;
        let mut requested = Vec::new();
        for (aid, slot) in self.assets.iter_mut().enumerate() {
            if let Some(a) = slot {
                a.hints.collect(
                    aid as u32,
                    &a.stream_to_phys,
                    &a.stream_pending_io,
                    a.num_root_pages,
                    &mut requested,
                );
            }
        }
        if installs == 0 || requested.is_empty() {
            return;
        }
        // Interleave coarse pages across assets. GPU requests already entered
        // the queue and retain higher priority. Leave half the IO slots free.
        requested.sort_unstable();
        let before = self.io_in_flight + self.ready_stream_pages.len() as u32;
        let limit =
            (Self::MAX_PENDING_PAGES / 2).min(before.saturating_add(installs.min(32) as u32));
        for (index, aid) in requested {
            if self.io_in_flight + self.ready_stream_pages.len() as u32 >= limit {
                break;
            }
            let page = self.assets[aid as usize].as_ref().unwrap().num_root_pages + index;
            self.request_streaming_page_with_parents(aid, page, Self::MAIN_PRIORITY, cur_tl, limit);
        }
        self.stats.prefetched_pages =
            self.io_in_flight + self.ready_stream_pages.len() as u32 - before;
    }

    /// Process retired `N - 2` GPU page requests + LRU active-use bitmask, poll `DiskIoService`,
    /// run `FFixupChunk` install/eviction, and emit coalesced Dedicated Transfer Queue `StagingCopyCmd`s!
    pub fn tick_streaming_and_uploads(
        &mut self,
        feedback_requests: &[(u32, u32)],
        used_bits: &[u32],
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        completed_tl: u64,
        budgets: PageBudgets,
    ) -> Result<Vec<StagingCopyCmd>> {
        self.request_view_pages(feedback_requests, used_bits, cur_tl, budgets);
        self.install_ready_pages(staging, cur_tl, completed_tl, budgets)
    }

    /// Start asynchronous reads before view, table and texture uploads.
    pub(crate) fn request_view_pages(
        &mut self,
        feedback_requests: &[(u32, u32)],
        used_bits: &[u32],
        cur_tl: u64,
        budgets: PageBudgets,
    ) {
        self.stats.pages_uploaded_this_frame = 0;
        self.stats.pages_evicted_this_frame = 0;
        self.frame_counter += 1;
        self.stats.feedback_requests = feedback_requests.len() as u32;
        self.stats.shadow_requests = 0;
        self.stats.shadow_installs = 0;

        // 1. Mark all resident streaming pages actively rendered by GPU frame `N - 2` hot in LRU!
        let mut active_used = 0u32;
        for (wi, &word) in used_bits.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let bit = w.trailing_zeros();
                w &= w - 1;
                let slot = (wi as u32) * 32 + bit;
                if slot < Self::MAX_STREAMING_PAGES {
                    active_used += 1;
                    self.touch_streaming_page_and_ancestors(slot, cur_tl);
                }
            }
        }
        self.stats.active_used_pages = active_used;

        // 2. Process GPU deduplicated streaming requests in descending priority so the bounded
        //    `MAX_PENDING_PAGES` I/O budget always serves the most visible pages first
        //    (with automatic parent dependency escalation!)
        for &(req_key, raw_prio) in feedback_requests {
            if req_key == 0 {
                continue;
            }
            let raw = req_key - 1;
            let aid = (raw >> 16) & 0xFFF;
            if self
                .assets
                .get(aid as usize)
                .and_then(Option::as_ref)
                .is_none_or(|a| self.frame_counter < a.accept_requests_at)
            {
                continue;
            }
            let req_page = raw & 0xFFFF;
            let prio = raw_prio.min(u16::MAX as u32 - 16) as u16;
            if prio < Self::MAIN_PRIORITY {
                self.stats.shadow_requests += 1;
                if budgets.shadow_geometry_installs == 0 {
                    continue;
                }
            }
            self.request_streaming_page_with_parents(
                aid,
                req_page,
                prio,
                cur_tl,
                Self::MAX_PENDING_PAGES,
            );
        }

        // Limit speculation to unclaimed pool space. Never displace a visible
        // page just to look ahead while the pool is under pressure.
        let reserved = self.io_in_flight as usize + self.ready_stream_pages.len();
        let spare = self.free_stream_slots.len().saturating_sub(reserved);
        self.prefetch_view(cur_tl, budgets.geometry_installs.min(spare));
    }

    pub(crate) fn install_ready_pages(
        &mut self,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        completed_tl: u64,
        budgets: PageBudgets,
    ) -> Result<Vec<StagingCopyCmd>> {
        // 3. Poll completed background `DiskIoService` streaming page reads!
        for comp in self.io.poll_completed(64) {
            self.io_in_flight = self.io_in_flight.saturating_sub(1);
            self.accept_page_read(comp.target, comp.data);
        }

        // Include pending I/O as well as decoded pages. A parent installed in this
        // tick is already protected by its timeline until the next tick.
        self.pending_parents.clear();
        for asset in self.assets.iter().flatten() {
            let nr = asset.num_root_pages as usize;
            for (i, &pending) in asset.stream_pending_io.iter().enumerate() {
                if !pending {
                    continue;
                }
                let state = asset.page_states[nr + i];
                let start = state.deps_start as usize;
                for &page in &asset.page_dependencies[start..start + state.deps_count as usize] {
                    if let Some(dep) = (page as usize).checked_sub(nr)
                        && let Some(slot) = asset.stream_to_phys[dep]
                    {
                        self.pending_parents.insert(slot);
                    }
                }
            }
        }
        self.ready_stream_pages.sort_unstable_by_key(|r| {
            let asset = self.assets[r.runtime_asset_id as usize].as_ref().unwrap();
            let i = (r.resource_page_idx - asset.num_root_pages) as usize;
            (
                Reverse(asset.stream_priority[i]),
                r.runtime_asset_id,
                r.resource_page_idx,
            )
        });

        let root_handle = self.root_pool_buf.handle;
        let stream_handle = self.stream_pool_buf.handle;
        let mut full_page_writes: BTreeMap<(vk::Buffer, u64), Vec<u8>> = BTreeMap::new();
        let mut word_patches = BTreeMap::new();

        // StagingRingBuffer aligns every copy to at least 16 bytes and can
        // wrap at most once in this batch. Budget for the largest possible
        // wrap and every patch before mutating residency or publishing a cut.
        let mut avail_budget = staging
            .available_bytes()
            .saturating_sub(STREAMING_PAGE_BYTES as u64);
        let patch_cost =
            |fx: &FixupChunk| (fx.part_fixups.len() + fx.parent_fixups.len()) as u64 * 16;

        // 4A. Drain mandatory pinned 64 KiB Root Pages first!
        while let Some(front) = self.pending_root_uploads.front() {
            let fx = &self.assets[front.runtime_asset_id as usize]
                .as_ref()
                .unwrap()
                .root_fixups[front.root_page_idx as usize];
            let need = front.payload.len() as u64 + 16 + patch_cost(fx);
            if avail_budget < need {
                break;
            }
            let up = self.pending_root_uploads.pop_front().unwrap();
            avail_budget = avail_budget.saturating_sub(need);
            let dst_off = (up.phys_slot as u64) * (ROOT_PAGE_BYTES as u64);
            full_page_writes.insert((root_handle, dst_off), up.payload);

            // Install Root Page via unified `apply_page_fixups`!
            let aid = up.runtime_asset_id as usize;
            let rp = up.root_page_idx as usize;
            let mut fx = std::mem::take(&mut self.assets[aid].as_mut().unwrap().root_fixups[rp]);
            Self::apply_page_fixups(
                &mut self.assets,
                &mut self.resident_stream,
                root_handle,
                stream_handle,
                &mut full_page_writes,
                &mut word_patches,
                up.runtime_asset_id,
                true,
                up.phys_slot,
                &mut fx,
                false,
            );
            self.assets[aid].as_mut().unwrap().root_fixups[rp] = fx;
            self.revisions[aid] = self.revisions[aid].wrapping_add(1);
            self.stats.pages_uploaded_this_frame += 1;
        }

        // 4B. Install ready 128 KiB Streaming Pages up to per-frame bandwidth budget!
        let mut deferred_ready: Vec<ReadyStreamingPage> = Vec::new();
        let mut stream_uploaded = 0usize;
        let incoming = std::mem::take(&mut self.ready_stream_pages);
        for mut ready in incoming {
            let aid = ready.runtime_asset_id;
            let p_idx = ready.resource_page_idx;
            let Some(asset) = self.assets.get(aid as usize).and_then(Option::as_ref) else {
                continue;
            };
            let nr = asset.num_root_pages;
            if p_idx < nr {
                continue;
            }
            let s_idx = (p_idx - nr) as usize;
            if s_idx >= asset.num_streaming_pages as usize {
                continue;
            }
            if asset.stream_to_phys[s_idx].is_some() {
                self.assets[aid as usize]
                    .as_mut()
                    .unwrap()
                    .stream_pending_io[s_idx] = false;
                continue;
            }
            // Age out ready pages GPU feedback no longer asks for (camera moved on), freeing the
            // bounded pending budget for currently visible pages (UE `PendingPages` recycling).
            if self
                .frame_counter
                .saturating_sub(asset.stream_last_request_frame[s_idx])
                > Self::PENDING_PAGE_MAX_AGE_FRAMES
            {
                self.assets[aid as usize]
                    .as_mut()
                    .unwrap()
                    .stream_pending_io[s_idx] = false;
                continue;
            }
            let shadow_only = asset.stream_priority[s_idx] < Self::MAIN_PRIORITY;
            if !self.pending_root_uploads.is_empty()
                || stream_uploaded >= budgets.geometry_installs
                || (shadow_only
                    && self.stats.shadow_installs as usize >= budgets.shadow_geometry_installs)
            {
                deferred_ready.push(ready);
                continue;
            }
            let mut need = ready.payload.len() as u64 + 16 + patch_cost(&ready.fixup);
            if avail_budget < need {
                deferred_ready.push(ready);
                continue;
            }

            // Verify all non-root parent dependency pages are ALREADY resident!
            let st = asset.page_states[p_idx as usize];
            let mut deps_ok = true;
            let mut stream_deps: Vec<u32> = Vec::new();
            for &dp in &asset.page_dependencies
                [st.deps_start as usize..(st.deps_start as usize + st.deps_count as usize)]
            {
                if dp >= nr {
                    if let Some(dslot) = asset.stream_to_phys[(dp - nr) as usize] {
                        stream_deps.push(dslot);
                    } else {
                        deps_ok = false;
                        break;
                    }
                }
            }
            if !deps_ok {
                // Repeated feedback renews the complete dependency chain next tick.
                deferred_ready.push(ready);
                continue;
            }

            let Some((phys_slot, evicted_opt)) = self.alloc_or_evict_stream_slot(completed_tl)
            else {
                deferred_ready.push(ready);
                continue;
            };

            // Uninstall evicted page via `FFixupChunk` BEFORE installing the new page into `phys_slot`!
            if let Some(mut old) = evicted_opt {
                need += patch_cost(&old.fixup);
                if need > avail_budget {
                    self.lru.touch(
                        phys_slot,
                        old.lod_level.into(),
                        None,
                        old.last_used_timeline,
                    );
                    self.resident_stream[phys_slot as usize] = Some(old);
                    deferred_ready.push(ready);
                    continue;
                }
                let old_aid = old.runtime_asset_id;
                self.revisions[old_aid as usize] = self.revisions[old_aid as usize].wrapping_add(1);
                let old_p = old.resource_page_idx;
                Self::apply_page_fixups(
                    &mut self.assets,
                    &mut self.resident_stream,
                    root_handle,
                    stream_handle,
                    &mut full_page_writes,
                    &mut word_patches,
                    old_aid,
                    false,
                    phys_slot,
                    &mut old.fixup,
                    true,
                );
                // Detach `old` from asset map & decrement parent dependency `child_resident_count`s!
                if let Some(old_asset) = self
                    .assets
                    .get_mut(old_aid as usize)
                    .and_then(Option::as_mut)
                {
                    let old_nr = old_asset.num_root_pages;
                    if old_p >= old_nr {
                        old_asset.stream_to_phys[(old_p - old_nr) as usize] = None;
                    }
                    let old_st = old_asset.page_states[old_p as usize];
                    let old_deps: Vec<u32> = old_asset.page_dependencies[old_st.deps_start as usize
                        ..(old_st.deps_start as usize + old_st.deps_count as usize)]
                        .to_vec();
                    for dp in old_deps {
                        if dp >= old_nr
                            && let Some(dslot) = old_asset.stream_to_phys[(dp - old_nr) as usize]
                            && let Some(dres) = self.resident_stream[dslot as usize].as_mut()
                        {
                            dres.child_resident_count = dres.child_resident_count.saturating_sub(1);
                        }
                    }
                }
                self.stats.pages_evicted_this_frame += 1;
                self.stats.total_pages_evicted += 1;
            }

            // Clear any stale 4-byte patches falling inside this reused physical page slot
            let dst_off = (phys_slot as u64) * (STREAMING_PAGE_BYTES as u64);
            let slot_end = dst_off + (STREAMING_PAGE_BYTES as u64);
            word_patches
                .retain(|&(b, off), _| !(b == stream_handle && off >= dst_off && off < slot_end));

            // Disk and in-memory pages must have the same runtime identity.
            let (m_off, m_flags) = Self::prepare_page(&mut ready.payload, aid);
            full_page_writes.insert((stream_handle, dst_off), ready.payload);
            avail_budget = avail_budget.saturating_sub(need);

            // Increment parent dependency `child_resident_count`s & register resident page!
            for dslot in stream_deps {
                if let Some(dres) = self.resident_stream[dslot as usize].as_mut() {
                    dres.child_resident_count += 1;
                }
            }
            self.assets[aid as usize].as_mut().unwrap().stream_to_phys[s_idx] = Some(phys_slot);
            self.assets[aid as usize]
                .as_mut()
                .unwrap()
                .stream_pending_io[s_idx] = false;

            Self::apply_page_fixups(
                &mut self.assets,
                &mut self.resident_stream,
                root_handle,
                stream_handle,
                &mut full_page_writes,
                &mut word_patches,
                aid,
                false,
                phys_slot,
                &mut ready.fixup,
                false,
            );

            self.resident_stream[phys_slot as usize] = Some(ResidentStreamingPage {
                runtime_asset_id: aid,
                resource_page_idx: p_idx,
                lod_level: st.lod_level,
                last_used_timeline: cur_tl,
                child_resident_count: 0,
                fixup: ready.fixup,
                meshlets_off: m_off,
                meshlet_flags: m_flags,
            });
            self.lru.touch(phys_slot, st.lod_level.into(), None, cur_tl);
            self.revisions[aid as usize] = self.revisions[aid as usize].wrapping_add(1);
            self.stats.shadow_installs += u32::from(shadow_only);
            stream_uploaded += 1;
            self.stats.pages_uploaded_this_frame += 1;
            self.stats.total_pages_streamed_in += 1;
        }
        self.ready_stream_pages = deferred_ready;

        // 5. Emit coalesced non-overlapping `StagingCopyCmd`s onto Dedicated Transfer Queue!
        let mut copies = Vec::with_capacity(full_page_writes.len() + word_patches.len());
        for ((dst_buffer, dst_offset), payload) in full_page_writes {
            let alloc = staging
                .allocate_and_write(&payload, 16)?
                .context("geometry page exceeded reserved staging space")?;
            copies.push(StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer,
                dst_offset,
                size: alloc.size,
            });
        }
        for ((dst_buffer, dst_offset), val) in word_patches {
            let alloc = staging
                .allocate_and_write(&val.to_le_bytes(), 16)?
                .context("geometry fixup exceeded reserved staging space")?;
            copies.push(StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer,
                dst_offset,
                size: 4,
            });
        }
        if !copies.is_empty() {
            staging.mark_submitted(cur_tl);
        }

        // Update telemetry
        let stream_res = self.resident_stream.iter().filter(|o| o.is_some()).count() as u32;
        self.stats.stream_pages_resident = stream_res;
        self.stats.io_pending = self.io_in_flight + (self.ready_stream_pages.len() as u32);
        self.stats.resident_vram_bytes = (self.stats.root_pages_resident as u64)
            * (ROOT_PAGE_BYTES as u64)
            + (stream_res as u64) * (STREAMING_PAGE_BYTES as u64);

        Ok(copies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_assets::{
        MeshFlags, bake_mesh_dag_bvh, pack_dag_into_pages, primitives, skin_foliage_mesh,
    };

    #[test]
    fn runtime_brick_mask_keeps_child_links_and_only_encodes_complete_ranges() {
        let side = 0.0625;
        let brick = |joint_idx, s| GpuVoxelBrick {
            joint_idx,
            origin_size: [0., 0., 0., s],
            ..Default::default()
        };
        let bricks = [
            brick(0, side),
            brick(11, side),
            brick(0, side),
            brick(8, side),
            brick(12, side),
            brick(7, 2. * side),
            brick(7, side),
        ];
        let original = (0xf73a << 16) | MESHLET_FLAG_VOXEL_BRICKS | MESHLET_FLAG_STREAMING_LEAF;
        let mesh = |vertex_offset, vertex_count| GpuMeshlet {
            vertex_offset,
            vertex_count,
            flags: original,
            ..Default::default()
        };
        let meshes = [
            mesh(0, 4),
            mesh(2, 3),
            mesh(5, 2),
            mesh(6, 2),
            GpuMeshlet {
                flags: 0xffff_0000,
                ..Default::default()
            },
        ];
        let header = GpuGeomPageHeader {
            cluster_count: meshes.len() as u32,
            meshlets_off: size_of::<GpuGeomPageHeader>() as u32,
            bricks_off: (size_of::<GpuGeomPageHeader>() + std::mem::size_of_val(&meshes)) as u32,
            ..Default::default()
        };
        let mut data = bytemuck::bytes_of(&header).to_vec();
        data.extend_from_slice(bytemuck::cast_slice(&meshes));
        data.extend_from_slice(bytemuck::cast_slice(&bricks));
        let (offset, flags) = GeometryStreamingSystem::prepare_page(&mut data, 91);
        let expected = original | (((1 << 11) | (1 << 8) | 1) << DAG_BRICK_JOINT_SHIFT);
        assert_eq!(flags, [expected, original, original, original, 0xffff_0000]);
        let hdr: GpuGeomPageHeader = bytemuck::pod_read_unaligned(&data[..offset as usize]);
        assert_eq!(hdr.runtime_asset_id, 91);
        let first = offset as usize + MESHLET_FLAGS_BYTE_OFF;
        assert_eq!(&data[first..first + 4], &expected.to_le_bytes());
        assert_eq!(
            GeometryStreamingSystem::prepare_page(&mut data, 19).1,
            flags
        );
    }

    #[test]
    fn hints_are_page_scoped_and_do_not_pin_resident_pages() {
        let group = |page: u32, error| GpuPagedClusterGroup {
            count_and_page: (page << 16) | 1,
            parent_error: error,
            ..Default::default()
        };
        let mut hints = ViewHints::new(
            &[
                group(0, f32::INFINITY),
                group(1, 0.5),
                group(1, 1.0),
                group(2, 0.25),
            ],
            1,
            2,
        );
        let mut requests = Vec::new();
        for scale in [1., 1.5, 1.6, 1.8] {
            hints.pixels_per_unit = scale;
            hints.collect(7, &[None, None], &[false; 2], 1, &mut requests);
        }
        assert_eq!(requests, [(0, 7)]);
        hints.pixels_per_unit = 9.;
        hints.collect(7, &[None, None], &[false; 2], 1, &mut requests);
        assert_eq!(requests, [(0, 7), (1, 7)]);
        hints.collect(7, &[None, None], &[false; 2], 1, &mut requests);
        hints.pixels_per_unit = 9.;
        hints.collect(7, &[Some(0), None], &[false, true], 1, &mut requests);
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn prefetch_uses_dependency_budget_without_gpu_feedback() -> Result<()> {
        let mesh = primitives::uv_sphere(64, 48);
        let dag = bake_mesh_dag_bvh(&mesh, false).unwrap();
        let meta = pack_dag_into_pages(&mesh, &dag).into_in_memory_metadata();
        assert!(meta.num_streaming_pages >= 2);
        let device = VulkanDevice::new(false)?;
        let mut system = GeometryStreamingSystem::new(device.clone())?;
        let (aid, _, _) = system.register_asset("projection", meta)?.unwrap();
        let mut ring = StagingRingBuffer::new(device, 4 << 20)?;
        system.hint_view(aid, 1e6);
        let budgets = PageBudgets {
            geometry_installs: 1,
            ..Default::default()
        };
        system.tick_streaming_and_uploads(&[], &[], &mut ring, 1, 0, budgets)?;
        assert_eq!(system.stats.prefetched_pages, 1);
        assert_eq!(system.stats.feedback_requests, 0);
        assert_eq!(system.stats.stream_pages_resident, 1);
        assert_eq!(system.stats.shadow_installs, 0);
        Ok(())
    }

    #[test]
    fn deferred_child_cannot_evict_its_parent_or_publish_a_partial_cut() -> Result<()> {
        let mut mesh = primitives::uv_sphere(64, 48);
        mesh.flags |= MeshFlags::DAG_ELIGIBLE | MeshFlags::ALLOW_VOXEL_FALLBACK;
        skin_foliage_mesh(&mut mesh);
        let dag = bake_mesh_dag_bvh(&mesh, true).unwrap();
        let mut meta = pack_dag_into_pages(&mesh, &dag).into_in_memory_metadata();
        assert!(meta.num_streaming_pages >= 2);
        // Require the first two streaming pages together even if packing made them siblings.
        let parent = meta.num_root_pages;
        let child = parent + 1;
        let state = &mut meta.page_states[child as usize];
        state.deps_start = meta.page_dependencies.len() as _;
        state.deps_count = 1;
        meta.page_dependencies.push(parent);

        let device = VulkanDevice::new(false)?;
        let mut system = GeometryStreamingSystem::new(device.clone())?;
        let (aid, _, _) = system.register_asset("test/sphere", meta)?.unwrap();
        system.free_stream_slots = vec![0];
        let request = [(((aid << 16) | child) + 1, 32768)];
        let mut tiny = StagingRingBuffer::new(device.clone(), 128 << 10)?;
        let budgets = PageBudgets::default();
        let copies = system.tick_streaming_and_uploads(&request, &[], &mut tiny, 1, 0, budgets)?;
        assert!(copies.is_empty());
        assert_eq!(system.revisions[aid as usize], 0);
        assert_eq!(system.stats.io_pending, 2);

        let mut ring = StagingRingBuffer::new(device, 4 << 20)?;
        system.tick_streaming_and_uploads(&request, &[], &mut ring, 2, 1, budgets)?;
        assert_eq!(system.stats.io_pending, 1);
        let revision = system.revisions[aid as usize];
        // The parent has retired and has no resident children yet. The pending
        // reference alone must stop it from being reused for its own child.
        let copies = system.tick_streaming_and_uploads(&[], &[], &mut ring, 3, 2, budgets)?;
        assert!(copies.is_empty());
        assert_eq!(system.revisions[aid as usize], revision);
        assert_eq!(
            system.resident_stream[0]
                .as_ref()
                .unwrap()
                .resource_page_idx,
            parent
        );
        system.free_stream_slots.push(1);
        system.tick_streaming_and_uploads(&[], &[], &mut ring, 4, 3, budgets)?;
        assert_eq!(system.stats.io_pending, 0);
        assert_eq!(
            system.resident_stream[0]
                .as_ref()
                .unwrap()
                .child_resident_count,
            1
        );
        assert_eq!(system.revisions[aid as usize], revision + 1);
        Ok(())
    }

    #[test]
    fn retired_dag_rejects_old_io_and_feedback_after_slot_reuse() -> Result<()> {
        let mut mesh = primitives::uv_sphere(64, 48);
        mesh.flags |= MeshFlags::DAG_ELIGIBLE | MeshFlags::ALLOW_VOXEL_FALLBACK;
        skin_foliage_mesh(&mut mesh);
        let dag = bake_mesh_dag_bvh(&mesh, true).unwrap();
        let pack = || pack_dag_into_pages(&mesh, &dag).into_in_memory_metadata();
        let device = VulkanDevice::new(false)?;
        let mut system = GeometryStreamingSystem::new(device.clone())?;
        let deletion = DeferredDeletionQueue::default();
        let budgets = PageBudgets::default();
        let mut staging = StagingRingBuffer::new(device, 4 << 20)?;
        let (id, _, _) = system.register_asset("old", pack())?.unwrap();
        let old = system.assets[id as usize].as_ref().unwrap();
        let first = old.num_root_pages;
        let stale = PageTarget {
            unit_id: id,
            generation: old.generation,
            page_in_unit: first,
        };
        let requests = [(((id << 16) | first) + 1, 32768)];
        system.tick_streaming_and_uploads(&requests, &[], &mut staging, 1, 0, budgets)?;
        assert!(system.stats.stream_pages_resident > 0);
        system.unregister_asset(id, 1, &deletion);
        assert_eq!(system.stats.total_streamable_bytes, 0);
        assert_eq!(
            system.free_root_slots.len(),
            GeometryStreamingSystem::MAX_ROOT_PAGES as usize
        );
        assert_eq!(
            system.free_stream_slots.len(),
            GeometryStreamingSystem::MAX_STREAMING_PAGES as usize
        );
        assert!(system.resident_stream.iter().all(Option::is_none));
        assert_eq!(deletion.collect(0), 0);
        assert_eq!(deletion.collect(1), 1);
        let (again, ..) = system.register_asset("new", pack())?.unwrap();
        assert_eq!(again, id);
        let active = system.assets[id as usize].as_mut().unwrap();
        assert_ne!(active.generation, stale.generation);
        active.stream_pending_io[0] = true;
        system.accept_page_read(stale, Err(anyhow::anyhow!("late cancellation")));
        let active = system.assets[id as usize].as_mut().unwrap();
        assert!(active.stream_pending_io[0]);
        active.stream_pending_io[0] = false;
        for frame in 2..(MAX_FRAMES_IN_FLIGHT as u64 + 2) {
            system.tick_streaming_and_uploads(
                &requests,
                &[],
                &mut staging,
                frame,
                frame - 1,
                budgets,
            )?;
            assert_eq!(system.stats.stream_pages_resident, 0);
        }
        let frame = MAX_FRAMES_IN_FLIGHT as u64 + 2;
        system.tick_streaming_and_uploads(
            &requests,
            &[],
            &mut staging,
            frame,
            frame - 1,
            budgets,
        )?;
        assert_eq!(system.stats.stream_pages_resident, 1);
        Ok(())
    }
}
