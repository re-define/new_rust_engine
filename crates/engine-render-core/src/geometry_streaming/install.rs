//! Install pinned roots and dependency-ready stream pages in budget order.
use super::fixups::{PageFlags, PageWrites, Slot};
use super::*;
use engine_assets::FixupChunk;
use engine_rhi_vulkan::DeferredDeletionQueue;
use std::cmp::Reverse;

// The staging ring aligns each upload to at least 16 bytes. Reserve the
// unmerged cost before changing links or evicting a previous occupant.
fn patch_cost(fixup: &FixupChunk) -> u64 {
    (fixup.part_fixups.len() + fixup.parent_fixups.len()) as u64 * 16
}

fn root_upload_cost(payload: &RootUploadPayload, fixup: &FixupChunk) -> u64 {
    payload.byte_len() + 16 + patch_cost(fixup)
}

fn upload_cost(payload: &[u8], fixup: &FixupChunk) -> u64 {
    payload.len() as u64 + 16 + patch_cost(fixup)
}

struct StreamUploadBudget {
    available: u64,
    timeline: u64,
    completed: u64,
    budgets: PageBudgets,
    installed: usize,
    pinned_installed: usize,
    max_pinned_per_frame: usize,
}

enum StreamInstallOutcome {
    Installed,
    Defer,
    Discard,
}

impl GeometryStreamingSystem {
    fn protect_pending_parents(&mut self) {
        self.pending_parents.clear();
        // Each ready page can claim at most one slot. Only eviction consults
        // this set, so idle frames and batches that fit need no asset scan.
        if self.ready_stream_pages.len() <= self.free_stream_slots.len() {
            return;
        }
        for asset in self.assets.iter().flatten() {
            for (i, &pending) in asset.stream_pending_io.iter().enumerate() {
                if pending {
                    let page = asset.num_root_pages + i as u32;
                    self.pending_parents
                        .extend(asset.parent_slots(page).flatten());
                }
            }
        }
    }

    /// Keep repeated feedback O(1) per visit while free or growable slots remain.
    /// Only eviction needs an ordered index. Fold all renewals for a slot into
    /// one move before consulting it, including touches of dependent parents.
    fn refresh_lru(&mut self) {
        if !std::mem::take(&mut self.lru_dirty) {
            return;
        }
        for (slot, page) in self.resident_stream.iter_mut().enumerate() {
            let Some(page) = page else { continue };
            if page.last_used_timeline != page.lru_timeline {
                self.lru.touch(
                    slot as u32,
                    page.lod_level.into(),
                    Some(page.lru_timeline),
                    page.last_used_timeline,
                );
                page.lru_timeline = page.last_used_timeline;
            }
        }
    }

    /// Filter by staging space while selecting a victim. Insufficient budget
    /// leaves the LRU, dependency counts and both page tables unchanged.
    fn acquire_slot(
        &mut self,
        completed: u64,
        budget: u64,
        writes: &mut PageWrites,
    ) -> Result<Option<(u32, u64)>> {
        if self.free_stream_slots.is_empty() && self.ensure_stream_bank()? {
            writes.set_stream_banks(self.stream_bank_handles());
        }
        if let Some(slot) = self.free_stream_slots.pop() {
            return Ok(Some((slot, 0)));
        }
        self.refresh_lru();
        let Some(slot) = self.lru.take_oldest(completed, |slot| {
            self.resident_stream[slot as usize]
                .as_ref()
                .is_some_and(|p| {
                    let pinned = self.assets[p.runtime_asset_id as usize]
                        .as_ref()
                        .is_some_and(|a| a.is_pinned_ray_page(p.resource_page_idx));
                    !pinned
                        && p.child_resident_count == 0
                        && !self.pending_parents.contains(&slot)
                        && patch_cost(&p.fixup) <= budget
                })
        }) else {
            return Ok(None);
        };
        let mut old = self.resident_stream[slot as usize].take().unwrap();
        let aid = old.runtime_asset_id as usize;
        let asset = self.assets[aid].as_mut().unwrap();
        let page = old.resource_page_idx;
        writes.update_cut(asset, &mut self.resident_stream, &mut old.fixup, None);
        asset.stream_to_phys[(page - asset.num_root_pages) as usize] = None;
        asset.resident_clusters = asset
            .resident_clusters
            .saturating_sub(asset.page_states[page as usize].cluster_count);
        asset.fine_skin_clusters -= old.flags.fine_skin_clusters;
        asset.on_stream_page_evicted(page);
        for parent in asset.parent_slots(page).flatten() {
            let resident = self.resident_stream[parent as usize].as_mut().unwrap();
            resident.child_resident_count -= 1;
        }
        self.revisions[aid] = self.revisions[aid].wrapping_add(1);
        self.push_clas_event(PageClasEvent::Evicted {
            is_root: false,
            phys_slot: slot,
        });
        self.stats.pages_evicted_this_frame += 1;
        self.stats.total_pages_evicted += 1;
        Ok(Some((slot, patch_cost(&old.fixup))))
    }

    fn upload_roots(&mut self, writes: &mut PageWrites, budget: &mut u64) {
        while let Some(front) = self.pending_root_uploads.front() {
            let cost = root_upload_cost(&front.payload, &front.fixup);
            if cost > *budget {
                break;
            }
            *budget -= cost;
            let mut root = self.pending_root_uploads.pop_front().unwrap();
            let slot = Slot::Root(root.phys_slot);
            match root.payload {
                RootUploadPayload::Full(payload) => writes.upload(slot, payload),
                RootUploadPayload::Slices(slices) => {
                    for s in slices {
                        writes.upload_slice(slot, s.byte_offset, s.bytes);
                    }
                }
            }
            if let Some(id) = root.owner {
                let aid = id as usize;
                let asset = self.assets[aid]
                    .as_mut()
                    .expect("pending root has a live owner");
                writes.update_cut(
                    asset,
                    &mut self.resident_stream,
                    &mut root.fixup,
                    Some(slot),
                );
                asset.root_pages_uploaded = asset.root_pages_uploaded.saturating_add(1);
                asset.bump_all_tier_revisions();
                self.revisions[aid] = self.revisions[aid].wrapping_add(1);
                let has_skin = asset.has_skin_stream;
                self.push_clas_event(PageClasEvent::Installed {
                    is_root: true,
                    phys_slot: root.phys_slot,
                    cluster_base: root.cluster_base,
                    cluster_count: root.cluster_count,
                    has_skin,
                });
            }
            self.stats.pages_uploaded_this_frame += 1;
        }
    }

    fn try_install_stream_page(
        &mut self,
        ready: &mut ReadyStreamingPage,
        state: &mut StreamUploadBudget,
        writes: &mut PageWrites,
    ) -> Result<StreamInstallOutcome> {
        let aid = ready.runtime_asset_id as usize;
        let page = ready.resource_page_idx;
        let can_grow = self.can_grow_stream_pool();
        let free_empty = self.free_stream_slots.is_empty();
        let asset = self.assets[aid].as_mut().unwrap();
        let i = (page - asset.num_root_pages) as usize;
        let pinned_ray = asset.is_pinned_ray_page(page);
        let priority = if pinned_ray {
            u16::MAX
        } else {
            asset.stream_priority[i]
        };
        let expired = !pinned_ray
            && self
                .frame_counter
                .saturating_sub(asset.stream_last_request_frame[i])
                > Self::PENDING_PAGE_MAX_AGE_FRAMES;
        // If a previously visible parent is now useful only to a
        // prefetch, downgrade it together with the rest of that chain.
        let speculative = !pinned_ray && (priority == Self::PREFETCH_PRIORITY || expired);
        // A visible request can take the last slot while speculative IO
        // is running. Check again before reaching the eviction path.
        if asset.stream_to_phys[i].is_some()
            || (speculative && free_empty && !can_grow)
            || (expired && !asset.hints.still_needed(i))
            // A failed or cancelled read must not pin already decoded
            // descendants forever. Real feedback can reissue the chain.
            || (!pinned_ray && asset.orphaned(page))
        {
            if let Some(receipt) = &ready.receipt {
                receipt.finish("PageDiscard", self.frame_id)
            }
            asset.stream_pending_io[i] = false;
            return Ok(StreamInstallOutcome::Discard);
        }
        let shadow_only = !pinned_ray && !speculative && priority < Self::MAIN_PRIORITY;
        let cost = upload_cost(&ready.payload, &ready.fixup);
        if !self.pending_root_uploads.is_empty()
            || (pinned_ray && self.frame_counter < asset.accept_requests_at)
            || (!pinned_ray && state.installed >= state.budgets.geometry_installs)
            || (pinned_ray && state.pinned_installed >= state.max_pinned_per_frame)
            || (shadow_only
                && self.stats.shadow_installs as usize >= state.budgets.shadow_geometry_installs)
            || cost > state.available
            || asset.parent_slots(page).any(|slot| slot.is_none())
        {
            return Ok(StreamInstallOutcome::Defer);
        }
        let Some((slot, eviction)) =
            self.acquire_slot(state.completed, state.available - cost, writes)?
        else {
            return Ok(StreamInstallOutcome::Defer);
        };
        state.available -= cost + eviction;
        if let Some(receipt) = &ready.receipt {
            receipt.trace().mark(
                "IO",
                "PageInstalled",
                &[
                    ("consumer_frame", self.frame_id),
                    ("timeline", state.timeline),
                ],
            );
        }
        let mut payload = std::mem::take(&mut ready.payload);
        let flags = PageFlags::prepare(&mut payload, ready.runtime_asset_id);
        writes.upload(Slot::Stream(slot), payload);

        // All previously resident parents are protected by pending_parents.
        // A parent installed this tick cannot retire in the same submission.
        let asset = self.assets[aid].as_mut().unwrap();
        for parent in asset.parent_slots(page).flatten() {
            self.resident_stream[parent as usize]
                .as_mut()
                .unwrap()
                .child_resident_count += 1;
        }
        asset.stream_to_phys[i] = Some(slot);
        asset.stream_pending_io[i] = false;
        let mut fixup = std::mem::take(&mut ready.fixup);
        writes.update_cut(
            asset,
            &mut self.resident_stream,
            &mut fixup,
            Some(Slot::Stream(slot)),
        );
        let lod_level = asset.page_states[page as usize].lod_level;
        let cluster_count = asset.page_states[page as usize].cluster_count;
        asset.resident_clusters = asset.resident_clusters.saturating_add(cluster_count);
        asset.fine_skin_clusters += flags.fine_skin_clusters;
        asset.on_stream_page_installed(page);
        self.resident_stream[slot as usize] = Some(ResidentStreamingPage {
            runtime_asset_id: ready.runtime_asset_id,
            resource_page_idx: page,
            lod_level,
            last_used_timeline: state.timeline,
            lru_timeline: state.timeline,
            child_resident_count: 0,
            fixup,
            flags,
        });
        self.lru.touch(slot, lod_level.into(), None, state.timeline);
        self.revisions[aid] = self.revisions[aid].wrapping_add(1);
        let has_skin = asset.has_skin_stream;
        self.push_clas_event(PageClasEvent::Installed {
            is_root: false,
            phys_slot: slot,
            cluster_base: 0,
            cluster_count,
            has_skin,
        });
        if pinned_ray {
            state.pinned_installed += 1;
        } else {
            state.installed += 1;
        }
        self.stats.shadow_installs += u32::from(shadow_only);
        self.stats.pages_uploaded_this_frame += 1;
        self.stats.total_pages_streamed_in += 1;
        Ok(StreamInstallOutcome::Installed)
    }

    fn upload_streams(
        &mut self,
        writes: &mut PageWrites,
        available: u64,
        timeline: u64,
        completed: u64,
        budgets: PageBudgets,
    ) -> Result<()> {
        let mut incoming = std::mem::take(&mut self.ready_stream_pages);
        incoming.sort_unstable_by_key(|r| {
            let asset = self.assets[r.runtime_asset_id as usize].as_ref().unwrap();
            let i = (r.resource_page_idx - asset.num_root_pages) as usize;
            (
                Reverse(asset.stream_priority[i]),
                r.runtime_asset_id,
                r.resource_page_idx,
            )
        });
        let mut state = StreamUploadBudget {
            available,
            timeline,
            completed,
            budgets,
            installed: 0,
            pinned_installed: 0,
            max_pinned_per_frame: budgets.geometry_installs.max(32),
        };
        // Compact in place, keeping earlier deferrals and the entire unprocessed
        // suffix (including the failing page) in priority order on error.
        let mut result = Ok(());
        incoming.retain_mut(|ready| {
            if result.is_err() {
                return true;
            }
            match self.try_install_stream_page(ready, &mut state, writes) {
                Ok(StreamInstallOutcome::Installed | StreamInstallOutcome::Discard) => false,
                Ok(StreamInstallOutcome::Defer) => true,
                Err(err) => {
                    result = Err(err);
                    true
                }
            }
        });
        self.ready_stream_pages = incoming;
        result
    }

    pub(crate) fn install_ready_pages(
        &mut self,
        staging: &mut StagingRingBuffer,
        deletions: &DeferredDeletionQueue,
        cur_tl: u64,
        completed_tl: u64,
        budgets: PageBudgets,
    ) -> Result<Vec<StagingCopyCmd>> {
        self.poll_reads();
        self.protect_pending_parents();
        let mut writes = PageWrites::new(self.root_bank_handle_array(), self.stream_bank_handles());
        // Always reserve 8 MiB headroom in production staging rings (>= 16 MiB) for the
        // concurrent in-flight frame's mandatory skin matrices, dirty patches, and scene tables.
        let staging_reserve = if staging.capacity >= (16 * 1024 * 1024) {
            8 * 1024 * 1024
        } else {
            STREAMING_PAGE_BYTES as u64
        };
        let mut available = staging
            .available_bytes()
            .saturating_sub(staging_reserve + self.metadata_bytes());
        self.upload_roots(&mut writes, &mut available);
        self.upload_streams(&mut writes, available, cur_tl, completed_tl, budgets)?;
        let copies = self.stage_page_batch(writes, staging, cur_tl, deletions)?;
        let stream_res = self.lru.len() as u32;
        self.stats.stream_pages_resident = stream_res;
        self.stats.io_pending = self.pending_stream_count() as u32;
        self.stats.resident_vram_bytes = (self.stats.root_pages_resident as u64)
            * (ROOT_PAGE_BYTES as u64)
            + (stream_res as u64) * (STREAMING_PAGE_BYTES as u64);

        Ok(copies)
    }
}
