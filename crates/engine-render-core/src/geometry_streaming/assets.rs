//! NDAG asset metadata types, voxel ray-cut preloading, and asset registration / retirement.

use super::clas_pool::PageClasEvent;
use super::fixups::{PageFlags, PageWrites};
use super::hints::ViewHints;
use super::{GeometryStreamingSystem, shared_root};
use anyhow::{Context, Result};
use engine_assets::{
    FixupChunk, GpuBvhNode, GpuClusterAsset, GpuPagedClusterGroup, PageStreamingState,
    PagedDagMetadata, decode_streaming_page_blob,
};
use engine_jobs::io::IoReceipt;
use engine_rhi::{BufferUsage, StagingCopyCmd};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    StagingRingBuffer,
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

/// Hold the decoded tables until the initial residency cut is known.
pub(super) struct PendingDagMetadata {
    desc: GpuClusterAsset,
    nodes: Vec<GpuBvhNode>,
    groups: Vec<GpuPagedClusterGroup>,
}

/// Read-only `.ndag` asset metadata exposed to `DagBlasPool` and KHR fallback.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DagAssetRayInfo {
    pub(crate) asset_desc_bda: u64,
    pub(crate) revision: u32,
    pub(crate) min_voxel_error: f32,
    pub(crate) bounds_radius: f32,
    pub(crate) root_uploaded: bool,
    pub(crate) root_clusters: u32,
    pub(crate) resident_clusters: u32,
    pub(crate) multi_tier: bool,
    pub(crate) has_skin_stream: bool,
}

pub(super) struct RegisteredDagAsset {
    pub(super) hints: ViewHints,
    pub(super) generation: u64,
    pub(super) accept_requests_at: u64,
    pub(super) bvh_buf: GpuBuffer,
    pub(super) groups_buf: GpuBuffer,
    pub(super) asset_desc_buf: GpuBuffer,
    pub(super) group_count: usize,
    pub(super) page_states: Vec<PageStreamingState>,
    pub(super) page_dependencies: Vec<u32>,
    pub(super) num_root_pages: u32,
    pub(super) root_pages_uploaded: u32,
    pub(super) root_clusters: u32,
    pub(super) resident_clusters: u32,
    pub(super) num_streaming_pages: u32,
    pub(super) has_voxel_bricks: bool,
    pub(super) has_skin_stream: bool,
    pub(super) min_voxel_error: f32,
    pub(super) bounds_radius: f32,
    pub(super) multi_tier: bool,
    /// Streaming page indices (`0..num_streaming_pages`) pinned in VRAM to guarantee a 100%
    /// watertight triangle cut beneath every voxel branch for 360-degree MegaGeometry ray tracing.
    pub(super) pinned_ray_pages: Vec<bool>,
    /// Unpacked triangle fallback from `RootPage`s retained ONLY on non-CLAS (KHR) GPUs
    /// so static meshes can release cold CPU geometry on all GPU vendors.
    pub(super) khr_root_triangles: Option<engine_assets::UnpackedPageTriangles>,
    pub(super) file_path: Option<PathBuf>,
    pub(super) in_memory_streaming_blobs: Option<Vec<Vec<u8>>>,
    pub(super) roots: Vec<RootPage>,
    /// Maps streaming page `(page_idx - num_root_pages)` -> physical slot in `stream_pool_buf`.
    pub(super) stream_to_phys: Vec<Option<u32>>,
    /// Prevents duplicate page IO requests for the same streaming page while in flight.
    pub(super) stream_pending_io: Vec<bool>,
    /// Last streaming tick (`frame_counter`) at which GPU feedback (or a dependent child) requested each
    /// streaming page; ready-but-uninstalled pages that stop being requested are dropped.
    pub(super) stream_last_request_frame: Vec<u64>,
    pub(super) stream_priority: Vec<u16>,
}

impl RegisteredDagAsset {
    pub(super) fn streaming_parents(&self, page: u32) -> impl Iterator<Item = u32> + '_ {
        let state = self.page_states[page as usize];
        let start = state.deps_start as usize;
        self.page_dependencies[start..start + state.deps_count as usize]
            .iter()
            .copied()
            .filter(|&parent| parent >= self.num_root_pages)
    }

    pub(super) fn stream_slot(&self, page: u32) -> Option<u32> {
        let index = page.checked_sub(self.num_root_pages)? as usize;
        self.stream_to_phys.get(index).copied().flatten()
    }

    pub(super) fn orphaned(&self, page: u32) -> bool {
        self.streaming_parents(page).any(|parent| {
            let i = (parent - self.num_root_pages) as usize;
            self.stream_to_phys[i].is_none() && !self.stream_pending_io[i]
        })
    }

    pub(super) fn parent_slots(&self, page: u32) -> impl Iterator<Item = Option<u32>> + '_ {
        self.streaming_parents(page).map(|p| self.stream_slot(p))
    }
}

pub(super) struct RootPage {
    pub(super) slot: u32,
    pub(super) shared_bin: Option<u32>,
    pub(super) flags: PageFlags,
}

pub(super) struct ResidentStreamingPage {
    pub(super) runtime_asset_id: u32,
    pub(super) resource_page_idx: u32,
    pub(super) lod_level: u8,
    pub(super) last_used_timeline: u64,
    /// A page cannot be evicted while any of its children are resident.
    pub(super) child_resident_count: u32,
    pub(super) fixup: FixupChunk,
    pub(super) flags: PageFlags,
}

pub(super) enum RootUploadPayload {
    Full(Vec<u8>),
    Slices(Vec<shared_root::SharedSliceUpload>),
}

impl RootUploadPayload {
    pub(super) fn byte_len(&self) -> u64 {
        match self {
            Self::Full(bytes) => bytes.len() as u64,
            Self::Slices(slices) => slices.iter().map(|s| s.bytes.len() as u64 + 16).sum(),
        }
    }
}

pub(super) struct PendingRootUpload {
    /// A detached shared slice still carries the header for its surviving siblings.
    pub(super) owner: Option<u32>,
    pub(super) phys_slot: u32,
    pub(super) shared_bin: Option<u32>,
    pub(super) cluster_base: u32,
    pub(super) cluster_count: u32,
    pub(super) payload: RootUploadPayload,
    pub(super) fixup: FixupChunk,
}

pub(super) struct ReadyStreamingPage {
    pub(super) receipt: Option<IoReceipt>,
    pub(super) runtime_asset_id: u32,
    pub(super) resource_page_idx: u32,
    pub(super) fixup: FixupChunk,
    pub(super) payload: Vec<u8>,
}

impl ReadyStreamingPage {
    pub(super) fn decode(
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

/// Discover the minimal watertight triangle cut directly beneath every voxel cluster in `meta`,
/// returning `(pinned_ray_pages, min_voxel_error, preloaded_ray_pages)`.
fn collect_voxel_ray_fallback_pages(
    meta: &PagedDagMetadata,
    runtime_asset_id: u32,
) -> Result<(Vec<bool>, f32, Vec<ReadyStreamingPage>)> {
    let nr = meta.num_root_pages as usize;
    let ns = meta.num_streaming_pages as usize;
    let mut pinned_ray_pages = vec![false; ns];
    let mut min_voxel_error = f32::INFINITY;
    let mut visited_pages = vec![false; nr + ns];
    let mut bfs: VecDeque<(u32, Vec<u8>)> = VecDeque::new();
    for (p_idx, (_, payload)) in meta.root_pages.iter().enumerate() {
        visited_pages[p_idx] = true;
        bfs.push_back((p_idx as u32, payload.clone()));
    }
    let mut decoded_streams: std::collections::BTreeMap<u32, (FixupChunk, Vec<u8>)> =
        std::collections::BTreeMap::new();
    let mut disk_file = if meta.in_memory_streaming_blobs.is_none() {
        meta.file_path
            .as_ref()
            .map(|p| {
                std::fs::File::open(p).with_context(|| {
                    format!(
                        "open .ndag archive '{}' for voxel ray fallback",
                        p.display()
                    )
                })
            })
            .transpose()?
    } else {
        None
    };
    let mut load_stream_page = |page_idx: u32| -> Result<Option<(FixupChunk, Vec<u8>)>> {
        let Some(s_idx) = page_idx
            .checked_sub(meta.num_root_pages)
            .map(|i| i as usize)
        else {
            return Ok(None);
        };
        let Some(&st) = meta.page_states.get(page_idx as usize) else {
            return Ok(None);
        };
        if let Some(blobs) = meta.in_memory_streaming_blobs.as_ref() {
            return Ok(blobs
                .get(s_idx)
                .and_then(|raw| decode_streaming_page_blob(raw, st.fixup_size, st.page_size)));
        }
        let Some(file) = disk_file.as_mut() else {
            return Ok(None);
        };
        use std::io::{Read, Seek, SeekFrom};
        file.seek(SeekFrom::Start(st.bulk_offset))
            .with_context(|| format!("seek .ndag streaming page {page_idx}"))?;
        let mut raw = vec![0u8; st.bulk_size as usize];
        file.read_exact(&mut raw)
            .with_context(|| format!("read .ndag streaming page {page_idx}"))?;
        Ok(decode_streaming_page_blob(
            &raw,
            st.fixup_size,
            st.page_size,
        ))
    };

    while let Some((_p_idx, payload)) = bfs.pop_front() {
        let hdr_sz = std::mem::size_of::<engine_assets::GpuGeomPageHeader>();
        if payload.len() < hdr_sz {
            continue;
        }
        let hdr: engine_assets::GpuGeomPageHeader =
            bytemuck::pod_read_unaligned(&payload[..hdr_sz]);
        let m_off = hdr.meshlets_off as usize;
        let m_sz = std::mem::size_of::<engine_assets::GpuMeshlet>();
        let Some(m_end) = m_off.checked_add(hdr.cluster_count as usize * m_sz) else {
            continue;
        };
        if m_end > payload.len() {
            continue;
        }
        for chunk in payload[m_off..m_end].chunks_exact(m_sz) {
            let m: engine_assets::GpuMeshlet = bytemuck::pod_read_unaligned(chunk);
            if (m.flags & engine_assets::MESHLET_FLAG_VOXEL_BRICKS) == 0 {
                continue;
            }
            if m.cluster_error.is_finite() {
                min_voxel_error = min_voxel_error.min(m.cluster_error);
            }
            let child_page = m.flags >> 16;
            if child_page == engine_assets::CHILD_PAGE_NONE || (child_page as usize) >= nr + ns {
                continue;
            }
            let mut stack = vec![child_page];
            while let Some(req) = stack.pop() {
                if req < meta.num_root_pages || visited_pages[req as usize] {
                    continue;
                }
                visited_pages[req as usize] = true;
                let s_idx = (req - meta.num_root_pages) as usize;
                pinned_ray_pages[s_idx] = true;
                let st = meta.page_states[req as usize];
                let d_start = st.deps_start as usize;
                let d_end = d_start + st.deps_count as usize;
                if let Some(deps) = meta.page_dependencies.get(d_start..d_end) {
                    for &dep in deps {
                        if dep >= meta.num_root_pages && !visited_pages[dep as usize] {
                            stack.push(dep);
                        }
                    }
                }
                if let Some((fixup, child_payload)) = load_stream_page(req)? {
                    bfs.push_back((req, child_payload.clone()));
                    decoded_streams.insert(req, (fixup, child_payload));
                }
            }
        }
    }
    let preloaded_ray_pages = decoded_streams
        .into_iter()
        .map(|(page_idx, (fixup, payload))| ReadyStreamingPage {
            receipt: None,
            runtime_asset_id,
            resource_page_idx: page_idx,
            fixup,
            payload,
        })
        .collect();
    if !min_voxel_error.is_finite() {
        min_voxel_error = 0.0;
    }
    Ok((pinned_ray_pages, min_voxel_error, preloaded_ray_pages))
}

impl GeometryStreamingSystem {
    pub(crate) fn asset_ray_info(&self, aid: u32) -> Option<DagAssetRayInfo> {
        let asset = self.assets.get(aid as usize)?.as_ref()?;
        Some(DagAssetRayInfo {
            asset_desc_bda: asset.asset_desc_buf.device_address,
            revision: self.revisions[aid as usize],
            min_voxel_error: asset.min_voxel_error,
            bounds_radius: asset.bounds_radius,
            root_uploaded: asset.root_pages_uploaded >= asset.num_root_pages,
            root_clusters: asset.root_clusters.max(1),
            resident_clusters: asset.resident_clusters.max(1),
            multi_tier: asset.multi_tier,
            has_skin_stream: asset.has_skin_stream,
        })
    }

    pub(crate) fn take_khr_root_triangles(
        &mut self,
        aid: u32,
    ) -> Option<engine_assets::UnpackedPageTriangles> {
        self.assets
            .get_mut(aid as usize)?
            .as_mut()?
            .khr_root_triangles
            .take()
    }

    pub(super) fn metadata_bytes(&self) -> u64 {
        self.pending_metadata
            .iter()
            .map(|m| {
                (std::mem::size_of_val(m.nodes.as_slice())
                    + std::mem::size_of_val(m.groups.as_slice())
                    + size_of::<GpuClusterAsset>()) as u64
            })
            .sum()
    }

    /// Merge the first cut into each new group table. Later frames patch only
    /// individual words. No two copies may write the same destination range.
    pub(super) fn stage_page_batch(
        &mut self,
        mut writes: PageWrites,
        staging: &mut StagingRingBuffer,
        timeline: u64,
        deletions: &DeferredDeletionQueue,
    ) -> Result<Vec<StagingCopyCmd>> {
        for upload in &mut self.pending_metadata {
            let asset = self.assets[upload.desc.runtime_asset_id as usize]
                .as_ref()
                .expect("retirement cancels pending metadata");
            writes.merge_initial_links(asset.groups_buf.handle, &mut upload.groups);
        }
        // Page installs already have a reserved budget. Required tables can
        // spill to dedicated uploads if a ring wrap consumes the remaining space.
        let mut copies = writes.stage(staging, timeline)?;
        for upload in self.pending_metadata.drain(..) {
            let asset = self.assets[upload.desc.runtime_asset_id as usize]
                .as_ref()
                .unwrap();
            for (dst, bytes) in [
                (asset.bvh_buf.handle, bytemuck::cast_slice(&upload.nodes)),
                (
                    asset.groups_buf.handle,
                    bytemuck::cast_slice(&upload.groups),
                ),
                (
                    asset.asset_desc_buf.handle,
                    bytemuck::bytes_of(&upload.desc),
                ),
            ] {
                staging.stage_required(dst, bytes, timeline, deletions, &mut copies)?;
            }
        }
        Ok(copies)
    }

    /// Reserve device addresses now. Page installation publishes all pending metadata
    /// in the same transfer batch, even on a frame with zero optional page budget.
    pub(crate) fn queue_asset(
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
        let shared_candidate =
            if nr == 1 && ns == 0 && !meta.has_voxel_bricks && meta.voxel_cluster_count == 0 {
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
        let has_voxel_bricks = meta.has_voxel_bricks || meta.voxel_cluster_count > 0;
        let (pinned_ray_pages, min_voxel_error, preloaded_ray_pages) = if has_voxel_bricks {
            self.voxel_asset_count += 1;
            collect_voxel_ray_fallback_pages(&meta, runtime_asset_id)?
        } else {
            (vec![false; ns], f32::INFINITY, Vec::new())
        };

        let khr_root_triangles = if !self.clas_tracking_enabled && !meta.has_voxel_bricks {
            let mut unpacked = engine_assets::UnpackedPageTriangles::default();
            for (_, payload) in &meta.root_pages {
                engine_assets::append_page_triangles(payload, &mut unpacked);
            }
            (!unpacked.indices.is_empty()).then_some(unpacked)
        } else {
            None
        };

        let mut roots = Vec::with_capacity(nr);
        if let Some(parsed) = shared_candidate {
            let (mut fixup, _raw_payload) = meta.root_pages.into_iter().next().unwrap();
            let free_slots = &mut self.free_root_slots;
            let resident_bits = &mut self.root_slot_resident;
            let (place, allocated_new) = self
                .shared_roots
                .allocate(parsed, &mut fixup, || {
                    let s = free_slots.pop()?;
                    resident_bits[s as usize] = true;
                    Some(s)
                })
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
                owner: Some(runtime_asset_id),
                phys_slot: place.phys_slot,
                shared_bin: Some(place.bin_id),
                cluster_base: place.cluster_base,
                cluster_count: place.cluster_count,
                payload: RootUploadPayload::Slices(place.slices),
                fixup,
            });
        } else {
            for (page_i, (fixup, mut payload)) in meta.root_pages.into_iter().enumerate() {
                let slot = self.free_root_slots.pop().unwrap();
                self.root_slot_resident[slot as usize] = true;
                let cluster_count = meta.page_states[page_i].cluster_count;
                roots.push(RootPage {
                    slot,
                    shared_bin: None,
                    flags: PageFlags::prepare(&mut payload, runtime_asset_id),
                });
                self.pending_root_uploads.push_back(PendingRootUpload {
                    owner: Some(runtime_asset_id),
                    phys_slot: slot,
                    shared_bin: None,
                    cluster_base: 0,
                    cluster_count,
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

        let mut stream_pending_io = vec![false; ns];
        let mut stream_priority = vec![0u16; ns];
        if reuse.is_none() {
            for ready in preloaded_ray_pages {
                let s_idx = (ready.resource_page_idx - meta.num_root_pages) as usize;
                stream_pending_io[s_idx] = true;
                stream_priority[s_idx] = u16::MAX;
                self.ready_stream_pages.push(ready);
            }
        }
        let root_clusters: u32 = meta.page_states[..nr].iter().map(|s| s.cluster_count).sum();
        let bounds_radius = meta
            .bvh_nodes
            .first()
            .map_or(1.0, |n| n.lod_sphere[3].max(0.25));
        let multi_tier = meta.num_streaming_pages > 0 || meta.lod_level_count > 1;
        let asset_bda = asset_desc_buf.device_address;
        self.generation += 1;
        let asset = RegisteredDagAsset {
            generation: self.generation,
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
            root_pages_uploaded: 0,
            root_clusters,
            resident_clusters: root_clusters,
            num_streaming_pages: meta.num_streaming_pages,
            has_voxel_bricks,
            has_skin_stream: meta.has_skin_stream,
            min_voxel_error,
            bounds_radius,
            multi_tier,
            pinned_ray_pages,
            khr_root_triangles,
            file_path: meta.file_path,
            in_memory_streaming_blobs: meta.in_memory_streaming_blobs,
            roots,
            stream_to_phys: vec![None; ns],
            stream_pending_io,
            stream_last_request_frame: vec![0u64; ns],
            stream_priority,
        };
        if let Some(reused) = self.free_asset_ids.pop() {
            self.assets[reused as usize] = Some(asset);
        } else {
            self.assets.push(Some(asset));
        }

        self.pending_metadata.push(PendingDagMetadata {
            desc,
            nodes: meta.bvh_nodes,
            groups: meta.groups,
        });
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
        self.pending_metadata
            .retain(|m| m.desc.runtime_asset_id != id);
        self.pending_root_uploads.retain_mut(|r| {
            if r.owner != Some(id) {
                return true;
            }
            // The first slice holds the full shared header. Preserve FIFO order
            // without publishing links or CLAS events against a reused asset id.
            r.owner = None;
            r.shared_bin.is_some()
        });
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
            self.push_clas_event(PageClasEvent::Evicted {
                is_root: false,
                phys_slot: slot,
            });
            self.stats.total_pages_retired += 1;
        }
        self.stats.total_streamable_bytes -= asset.page_states[asset.num_root_pages as usize..]
            .iter()
            .map(|s| u64::from(s.page_size))
            .sum::<u64>();
        let mut reclaimed_bins = Vec::new();
        for r in asset.roots {
            if let Some(bin_id) = r.shared_bin {
                if let Some(reclaimed_slot) = self.shared_roots.release(bin_id) {
                    reclaimed_bins.push(bin_id);
                    self.root_slot_resident[reclaimed_slot as usize] = false;
                    self.free_root_slots.push(reclaimed_slot);
                    self.push_clas_event(PageClasEvent::Evicted {
                        is_root: true,
                        phys_slot: reclaimed_slot,
                    });
                    self.stats.root_pages_resident -= 1;
                }
            } else {
                self.root_slot_resident[r.slot as usize] = false;
                self.free_root_slots.push(r.slot);
                self.push_clas_event(PageClasEvent::Evicted {
                    is_root: true,
                    phys_slot: r.slot,
                });
                self.stats.root_pages_resident -= 1;
            }
        }
        if !reclaimed_bins.is_empty() {
            self.pending_root_uploads
                .retain(|r| r.shared_bin.is_none_or(|b| !reclaimed_bins.contains(&b)));
        }
        self.free_asset_ids.push(id);
        self.revisions[id as usize] = self.revisions[id as usize].wrapping_add(1);
        deferred.push(
            retire,
            (asset.bvh_buf, asset.groups_buf, asset.asset_desc_buf),
        );
    }
}
