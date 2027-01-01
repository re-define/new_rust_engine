//! Pure NDAG asset, root page, and streaming page state structs.

use super::super::fixups::PageFlags;
use super::super::hints::ViewHints;
use super::super::shared_root;
use engine_assets::{
    FixupChunk, GpuBvhNode, GpuClusterAsset, GpuPagedClusterGroup, PageStreamingState,
    decode_streaming_page_blob,
};
use engine_jobs::io::IoReceipt;
use engine_rhi_vulkan::GpuBuffer;
use std::path::PathBuf;

/// Hold the decoded tables until the initial residency cut is known.
pub(in crate::geometry_streaming) struct PendingDagMetadata {
    pub(super) desc: GpuClusterAsset,
    pub(super) nodes: Vec<GpuBvhNode>,
    pub(super) groups: Vec<GpuPagedClusterGroup>,
}

/// Read-only `.ndag` asset metadata exposed to `DagBlasPool` and KHR fallback.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DagAssetRayInfo {
    pub(crate) asset_desc_bda: u64,
    pub(crate) tier_revisions: [u32; 3],
    pub(crate) tier_eff_err: [f32; 3],
    pub(crate) tier_cut_clusters: [u32; 3],
    pub(crate) tier_split_mask: u8,
    pub(crate) min_voxel_error: f32,
    pub(crate) bounds_radius: f32,
    pub(crate) root_uploaded: bool,
    pub(crate) root_clusters: u32,
    pub(crate) resident_clusters: u32,
    pub(crate) fine_skin_clusters: u32,
    pub(crate) multi_tier: bool,
    pub(crate) has_skin_stream: bool,
}

pub(in crate::geometry_streaming) struct RegisteredDagAsset {
    pub(in crate::geometry_streaming) hints: ViewHints,
    pub(in crate::geometry_streaming) generation: u64,
    pub(in crate::geometry_streaming) accept_requests_at: u64,
    pub(in crate::geometry_streaming) bvh_buf: GpuBuffer,
    pub(in crate::geometry_streaming) groups_buf: GpuBuffer,
    pub(in crate::geometry_streaming) asset_desc_buf: GpuBuffer,
    pub(in crate::geometry_streaming) group_count: usize,
    pub(in crate::geometry_streaming) page_states: Vec<PageStreamingState>,
    pub(in crate::geometry_streaming) page_dependencies: Vec<u32>,
    pub(in crate::geometry_streaming) num_root_pages: u32,
    pub(in crate::geometry_streaming) root_pages_uploaded: u32,
    pub(in crate::geometry_streaming) root_clusters: u32,
    pub(in crate::geometry_streaming) resident_clusters: u32,
    pub(in crate::geometry_streaming) fine_skin_clusters: u32,
    pub(in crate::geometry_streaming) num_streaming_pages: u32,
    pub(in crate::geometry_streaming) has_voxel_bricks: bool,
    pub(in crate::geometry_streaming) has_skin_stream: bool,
    pub(in crate::geometry_streaming) min_voxel_error: f32,
    pub(in crate::geometry_streaming) bounds_radius: f32,
    pub(in crate::geometry_streaming) multi_tier: bool,
    /// Per-tier monotonic revision counters (`[Near, Mid, Far]`): fine streaming page installs
    /// and evictions invalidate only tiers with `eff_err < page_max_parent_err`.
    pub(in crate::geometry_streaming) tier_revisions: [u32; 3],
    /// Exact voxel-clamped CLOD thresholds passed directly to `cs_blas_select` (zero FMA drift).
    pub(in crate::geometry_streaming) tier_eff_err: [f32; 3],
    /// Pre-propagation max `g.parent_error` per streaming page (`0..num_streaming_pages`, `+INF` if non-finite).
    pub(in crate::geometry_streaming) page_max_parent_err: Vec<f32>,
    /// Per-page 2-bit tier divergence mask across `0..num_root_pages + num_streaming_pages`.
    pub(in crate::geometry_streaming) page_splits_tiers: Vec<u8>,
    /// Resident page refcounts for tier boundaries `(0|1, 1|2)`; `0` proves bit-identical cuts.
    pub(in crate::geometry_streaming) resident_split_counts: [u32; 2],
    /// Per-page cluster counts satisfying `g.parent_error > tier_eff_err[t]`.
    pub(in crate::geometry_streaming) page_tier_clusters: Vec<[u32; 3]>,
    /// Tight per-tier upper bound on resident cut clusters.
    pub(in crate::geometry_streaming) resident_tier_clusters: [u32; 3],
    /// Streaming page indices (`0..num_streaming_pages`) pinned in VRAM to guarantee a 100%
    /// watertight triangle cut beneath every voxel branch for 360-degree MegaGeometry ray tracing.
    pub(in crate::geometry_streaming) pinned_ray_pages: Vec<bool>,
    /// Logical fallback pages that exceeded the ready queue budget at registration.
    /// Keep only their indices until installation so failed reads can retry.
    pub(in crate::geometry_streaming) deferred_ray_pages: Vec<u32>,
    /// Unpacked triangle fallback from `RootPage`s retained ONLY on non-CLAS (KHR) GPUs
    /// so static meshes can release cold CPU geometry on all GPU vendors.
    pub(in crate::geometry_streaming) khr_root_triangles:
        Option<engine_assets::UnpackedPageTriangles>,
    pub(in crate::geometry_streaming) file_path: Option<PathBuf>,
    pub(in crate::geometry_streaming) in_memory_streaming_blobs: Option<Vec<Vec<u8>>>,
    pub(in crate::geometry_streaming) roots: Vec<RootPage>,
    /// Maps streaming page `(page_idx - num_root_pages)` -> physical slot in `stream_pool_buf`.
    pub(in crate::geometry_streaming) stream_to_phys: Vec<Option<u32>>,
    /// Prevents duplicate page IO requests for the same streaming page while in flight.
    pub(in crate::geometry_streaming) stream_pending_io: Vec<bool>,
    /// Last streaming tick (`frame_counter`) at which GPU feedback (or a dependent child) requested each
    /// streaming page; ready-but-uninstalled pages that stop being requested are dropped.
    pub(in crate::geometry_streaming) stream_last_request_frame: Vec<u64>,
    pub(in crate::geometry_streaming) stream_priority: Vec<u16>,
}

impl RegisteredDagAsset {
    pub(in crate::geometry_streaming) fn streaming_parents(
        &self,
        page: u32,
    ) -> impl Iterator<Item = u32> + '_ {
        let state = self.page_states[page as usize];
        let start = state.deps_start as usize;
        self.page_dependencies[start..start + state.deps_count as usize]
            .iter()
            .copied()
            .filter(|&parent| parent >= self.num_root_pages)
    }

    pub(in crate::geometry_streaming) fn stream_slot(&self, page: u32) -> Option<u32> {
        let index = page.checked_sub(self.num_root_pages)? as usize;
        self.stream_to_phys.get(index).copied().flatten()
    }

    pub(in crate::geometry_streaming) fn is_pinned_ray_page(&self, page: u32) -> bool {
        page.checked_sub(self.num_root_pages)
            .and_then(|i| self.pinned_ray_pages.get(i as usize))
            .copied()
            .unwrap_or(false)
    }

    pub(in crate::geometry_streaming) fn orphaned(&self, page: u32) -> bool {
        self.streaming_parents(page).any(|parent| {
            let i = (parent - self.num_root_pages) as usize;
            self.stream_to_phys[i].is_none() && !self.stream_pending_io[i]
        })
    }

    pub(in crate::geometry_streaming) fn parent_slots(
        &self,
        page: u32,
    ) -> impl Iterator<Item = Option<u32>> + '_ {
        self.streaming_parents(page).map(|p| self.stream_slot(p))
    }

    pub(in crate::geometry_streaming) fn bump_all_tier_revisions(&mut self) {
        for rev in &mut self.tier_revisions {
            *rev = rev.wrapping_add(1);
        }
    }

    pub(in crate::geometry_streaming) fn on_stream_page_installed(&mut self, page: u32) {
        let p = page as usize;
        let s_idx = p - self.num_root_pages as usize;
        let max_pe = self.page_max_parent_err[s_idx];
        let page_clusters = self.page_tier_clusters[p];
        for ((rev, &err), (res_c, &add_c)) in self
            .tier_revisions
            .iter_mut()
            .zip(&self.tier_eff_err)
            .zip(self.resident_tier_clusters.iter_mut().zip(&page_clusters))
        {
            if max_pe > err {
                *rev = rev.wrapping_add(1);
            }
            *res_c = res_c.saturating_add(add_c);
        }
        let split = self.page_splits_tiers[p];
        if (split & 1) != 0 {
            self.resident_split_counts[0] += 1;
        }
        if (split & 2) != 0 {
            self.resident_split_counts[1] += 1;
        }
    }

    pub(in crate::geometry_streaming) fn on_stream_page_evicted(&mut self, page: u32) {
        let p = page as usize;
        let s_idx = p - self.num_root_pages as usize;
        let max_pe = self.page_max_parent_err[s_idx];
        let page_clusters = self.page_tier_clusters[p];
        for ((rev, &err), (res_c, &sub_c)) in self
            .tier_revisions
            .iter_mut()
            .zip(&self.tier_eff_err)
            .zip(self.resident_tier_clusters.iter_mut().zip(&page_clusters))
        {
            if max_pe > err {
                *rev = rev.wrapping_add(1);
            }
            *res_c = res_c.saturating_sub(sub_c);
        }
        let split = self.page_splits_tiers[p];
        if (split & 1) != 0 {
            self.resident_split_counts[0] = self.resident_split_counts[0].saturating_sub(1);
        }
        if (split & 2) != 0 {
            self.resident_split_counts[1] = self.resident_split_counts[1].saturating_sub(1);
        }
    }
}

pub(in crate::geometry_streaming) struct RootPage {
    pub(in crate::geometry_streaming) slot: u32,
    pub(in crate::geometry_streaming) shared_bin: Option<u32>,
    pub(in crate::geometry_streaming) flags: PageFlags,
}

pub(in crate::geometry_streaming) struct ResidentStreamingPage {
    pub(in crate::geometry_streaming) runtime_asset_id: u32,
    pub(in crate::geometry_streaming) resource_page_idx: u32,
    pub(in crate::geometry_streaming) lod_level: u8,
    pub(in crate::geometry_streaming) last_used_timeline: u64,
    /// Timeline in the ordered index, even when feedback has renewed this page.
    pub(in crate::geometry_streaming) lru_timeline: u64,
    /// A page cannot be evicted while any of its children are resident.
    pub(in crate::geometry_streaming) child_resident_count: u32,
    pub(in crate::geometry_streaming) fixup: FixupChunk,
    pub(in crate::geometry_streaming) flags: PageFlags,
}

pub(in crate::geometry_streaming) enum RootUploadPayload {
    Full(Vec<u8>),
    Slices(Vec<shared_root::SharedSliceUpload>),
}

impl RootUploadPayload {
    pub(in crate::geometry_streaming) fn byte_len(&self) -> u64 {
        match self {
            Self::Full(bytes) => bytes.len() as u64,
            Self::Slices(slices) => slices.iter().map(|s| s.bytes.len() as u64 + 16).sum(),
        }
    }
}

pub(in crate::geometry_streaming) struct PendingRootUpload {
    /// A detached shared slice still carries the header for its surviving siblings.
    pub(in crate::geometry_streaming) owner: Option<u32>,
    pub(in crate::geometry_streaming) phys_slot: u32,
    pub(in crate::geometry_streaming) shared_bin: Option<u32>,
    pub(in crate::geometry_streaming) cluster_base: u32,
    pub(in crate::geometry_streaming) cluster_count: u32,
    pub(in crate::geometry_streaming) payload: RootUploadPayload,
    pub(in crate::geometry_streaming) fixup: FixupChunk,
}

pub(in crate::geometry_streaming) struct ReadyStreamingPage {
    pub(in crate::geometry_streaming) receipt: Option<IoReceipt>,
    pub(in crate::geometry_streaming) runtime_asset_id: u32,
    pub(in crate::geometry_streaming) resource_page_idx: u32,
    pub(in crate::geometry_streaming) fixup: FixupChunk,
    pub(in crate::geometry_streaming) payload: Vec<u8>,
}

impl ReadyStreamingPage {
    pub(in crate::geometry_streaming) fn decode(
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
