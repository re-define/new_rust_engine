//! NDAG asset registration, root page placement, metadata staging, and asset retirement.

mod types;
mod voxel_fallback;

use types::DagAssetRayInfo;
pub(super) use types::{
    PendingDagMetadata, PendingRootUpload, ReadyStreamingPage, RegisteredDagAsset,
    ResidentStreamingPage, RootPage, RootUploadPayload,
};

use super::clas_pool::PageClasEvent;
use super::fixups::{PageFlags, PageWrites};
use super::hints::ViewHints;
use super::{GeometryStreamingSystem, shared_root};
use anyhow::{Context, Result};
use engine_assets::{FixupChunk, GpuClusterAsset, PageStreamingState, PagedDagMetadata};
use engine_rhi::{BufferUsage, StagingCopyCmd};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    StagingRingBuffer, VulkanDevice,
};
use std::sync::Arc;
use voxel_fallback::collect_voxel_ray_fallback_pages;

struct AssetGpuBuffers {
    bvh_buf: GpuBuffer,
    groups_buf: GpuBuffer,
    asset_desc_buf: GpuBuffer,
    desc: GpuClusterAsset,
}

fn allocate_asset_buffers(
    device: &Arc<VulkanDevice>,
    mesh_name: &str,
    runtime_asset_id: u32,
    meta: &PagedDagMetadata,
) -> Result<AssetGpuBuffers> {
    let allocate = |name: &str, data: &[u8]| {
        GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Geometry,
            &format!("{name}_{mesh_name}"),
            data.len().max(16) as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )
    };
    let bvh_buf = allocate("DagBvh", bytemuck::cast_slice(&meta.bvh_nodes))?;
    let groups_buf = allocate("DagGrp", bytemuck::cast_slice(&meta.groups))?;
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
    let asset_desc_buf = allocate("DagDesc", bytemuck::bytes_of(&desc))?;
    Ok(AssetGpuBuffers {
        bvh_buf,
        groups_buf,
        asset_desc_buf,
        desc,
    })
}

fn unpack_khr_root_triangles(
    meta: &PagedDagMetadata,
) -> Option<engine_assets::UnpackedPageTriangles> {
    let mut unpacked = engine_assets::UnpackedPageTriangles::default();
    for (_, payload) in &meta.root_pages {
        engine_assets::append_page_triangles(payload, &mut unpacked);
    }
    (!unpacked.indices.is_empty()).then_some(unpacked)
}

fn compute_tier_eff_errors(bounds_radius: f32, min_voxel_error: f32, multi_tier: bool) -> [f32; 3] {
    let raw = if multi_tier {
        [
            0.0_f32,
            (bounds_radius * 0.012).max(0.02),
            (bounds_radius * 0.045).max(0.08),
        ]
    } else {
        [0.0_f32; 3]
    };
    if min_voxel_error.is_finite() {
        let cap = (min_voxel_error * 0.9999 - 1e-6).max(0.0);
        [raw[0].min(cap), raw[1].min(cap), raw[2].min(cap)]
    } else {
        raw
    }
}

impl GeometryStreamingSystem {
    pub(crate) fn asset_ray_info(&self, aid: u32) -> Option<DagAssetRayInfo> {
        let asset = self.assets.get(aid as usize)?.as_ref()?;
        let tier_split_mask = u8::from(asset.resident_split_counts[0] > 0)
            | (u8::from(asset.resident_split_counts[1] > 0) << 1);
        Some(DagAssetRayInfo {
            asset_desc_bda: asset.asset_desc_buf.device_address,
            tier_revisions: asset.tier_revisions,
            tier_eff_err: asset.tier_eff_err,
            tier_cut_clusters: asset.resident_tier_clusters,
            tier_split_mask,
            min_voxel_error: asset.min_voxel_error,
            bounds_radius: asset.bounds_radius,
            root_uploaded: asset.root_pages_uploaded >= asset.num_root_pages,
            root_clusters: asset.root_clusters.max(1),
            resident_clusters: asset.resident_clusters.max(1),
            fine_skin_clusters: asset.fine_skin_clusters,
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

    fn place_root_pages(
        &mut self,
        runtime_asset_id: u32,
        shared_candidate: Option<shared_root::ParsedSmallRoot>,
        root_pages: Vec<(FixupChunk, Vec<u8>)>,
        page_states: &[PageStreamingState],
    ) -> Vec<RootPage> {
        let nr = root_pages.len();
        let mut roots = Vec::with_capacity(nr);
        if let Some(parsed) = shared_candidate {
            let (mut fixup, _raw_payload) = root_pages.into_iter().next().unwrap();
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
            for (page_i, (fixup, mut payload)) in root_pages.into_iter().enumerate() {
                let slot = self.free_root_slots.pop().unwrap();
                self.root_slot_resident[slot as usize] = true;
                let cluster_count = page_states[page_i].cluster_count;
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
        roots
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
        if nr == 0 || !self.can_reserve_roots(slots_needed) {
            return Ok(None);
        }
        let reuse = self.free_asset_ids.last().copied();
        let runtime_asset_id = reuse.unwrap_or(self.assets.len() as u32);
        let generation = self.generation + 1;
        let has_voxel_bricks = meta.has_voxel_bricks || meta.voxel_cluster_count > 0;
        let (pinned_ray_pages, min_voxel_error, preloaded_ray_pages) = if has_voxel_bricks {
            collect_voxel_ray_fallback_pages(&meta, runtime_asset_id, generation)
                .with_context(|| format!("load voxel ray fallback for {mesh_name}"))?
        } else {
            (vec![false; ns], f32::INFINITY, Vec::new())
        };

        if slots_needed > 0 && !self.reserve_roots(slots_needed)? {
            return Ok(None);
        }
        let AssetGpuBuffers {
            bvh_buf,
            groups_buf,
            asset_desc_buf,
            desc,
        } = allocate_asset_buffers(&self.device, mesh_name, runtime_asset_id, &meta)?;

        let khr_root_triangles = if !self.clas_tracking_enabled && !meta.has_voxel_bricks {
            unpack_khr_root_triangles(&meta)
        } else {
            None
        };

        let roots = self.place_root_pages(
            runtime_asset_id,
            shared_candidate,
            meta.root_pages,
            &meta.page_states,
        );

        let streamable_bytes: u64 = meta.page_states[nr..]
            .iter()
            .map(|s| s.page_size as u64)
            .sum();
        self.stats.total_streamable_bytes += streamable_bytes;

        let mut stream_pending_io = vec![false; ns];
        let mut stream_priority = vec![0u16; ns];
        let mut deferred_ray_pages = Vec::new();
        // These bytes were validated for this generation, even when its numeric
        // asset id was recycled. Admit the parent-first prefix that fits now.
        for ready in preloaded_ray_pages {
            if self.pending_stream_count() >= Self::MAX_PENDING_PAGES as usize {
                deferred_ray_pages.push(ready.resource_page_idx);
                continue;
            }
            let s_idx = (ready.resource_page_idx - meta.num_root_pages) as usize;
            stream_pending_io[s_idx] = true;
            stream_priority[s_idx] = u16::MAX;
            self.ready_stream_pages.push(ready);
        }
        let root_clusters: u32 = meta.page_states[..nr].iter().map(|s| s.cluster_count).sum();
        // Shared roots have no streaming children or mutable leaf bits.
        let fine_skin_clusters = if roots.first().is_some_and(|r| r.shared_bin.is_some()) {
            root_clusters
        } else {
            roots.iter().map(|r| r.flags.fine_skin_clusters).sum()
        };
        let bounds_radius = meta
            .bvh_nodes
            .first()
            .map_or(1.0, |n| n.lod_sphere[3].max(0.25));
        let multi_tier = meta.num_streaming_pages > 0 || meta.lod_level_count > 1;
        let tier_eff_err = compute_tier_eff_errors(bounds_radius, min_voxel_error, multi_tier);
        let mut page_max_parent_err = vec![0.0_f32; ns];
        let mut page_splits_tiers = vec![0u8; nr + ns];
        let mut page_tier_clusters = vec![[0u32; 3]; nr + ns];
        for g in &meta.groups {
            let page = (g.count_and_page >> 16) as usize;
            let cnt = g.count_and_page & 0xFFFF;
            let pe = g.parent_error;
            if let Some(s_idx) = page.checked_sub(nr)
                && let Some(slot) = page_max_parent_err.get_mut(s_idx)
            {
                if !pe.is_finite() {
                    *slot = f32::INFINITY;
                } else {
                    *slot = slot.max(pe);
                }
            }
            if let Some(split) = page_splits_tiers.get_mut(page) {
                if pe > tier_eff_err[0] && pe <= tier_eff_err[1] {
                    *split |= 1;
                }
                if pe > tier_eff_err[1] && pe <= tier_eff_err[2] {
                    *split |= 2;
                }
            }
            if let Some(tc) = page_tier_clusters.get_mut(page) {
                for (dst, &err) in tc.iter_mut().zip(&tier_eff_err) {
                    if pe > err {
                        *dst = dst.saturating_add(cnt);
                    }
                }
            }
        }
        let mut resident_split_counts = [0u32; 2];
        let mut resident_tier_clusters = [0u32; 3];
        for (&split, clusters) in page_splits_tiers[..nr]
            .iter()
            .zip(&page_tier_clusters[..nr])
        {
            resident_split_counts[0] += u32::from((split & 1) != 0);
            resident_split_counts[1] += u32::from((split & 2) != 0);
            for (dst, &c) in resident_tier_clusters.iter_mut().zip(clusters) {
                *dst = dst.saturating_add(c);
            }
        }
        let base_rev = self.revisions[runtime_asset_id as usize];
        let asset_bda = asset_desc_buf.device_address;
        self.generation = generation;
        self.voxel_asset_count += u32::from(has_voxel_bricks);
        let asset = RegisteredDagAsset {
            generation,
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
            fine_skin_clusters,
            num_streaming_pages: meta.num_streaming_pages,
            has_voxel_bricks,
            has_skin_stream: meta.has_skin_stream,
            min_voxel_error,
            bounds_radius,
            multi_tier,
            tier_revisions: [base_rev; 3],
            tier_eff_err,
            page_max_parent_err,
            page_splits_tiers,
            resident_split_counts,
            page_tier_clusters,
            resident_tier_clusters,
            pinned_ray_pages,
            deferred_ray_pages,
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
                .remove(slot, page.lod_level.into(), page.lru_timeline);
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
            let reclaimed_slot = match r.shared_bin {
                Some(bin_id) => {
                    let Some(slot) = self.shared_roots.release(bin_id) else {
                        continue;
                    };
                    reclaimed_bins.push(bin_id);
                    slot
                }
                None => r.slot,
            };
            self.root_slot_resident[reclaimed_slot as usize] = false;
            self.free_root_slots.push(reclaimed_slot);
            self.push_clas_event(PageClasEvent::Evicted {
                is_root: true,
                phys_slot: reclaimed_slot,
            });
            self.stats.root_pages_resident -= 1;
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
