//! GPU demand, view prediction, parent-first requests and LRU touches.
use super::*;

impl GeometryStreamingSystem {
    /// Stamp each streaming ancestor once per submission, sharing traversal scratch
    /// across both explicit page requests and the active-page bitmask.
    fn touch_streaming_page_and_ancestors(&mut self, slot: u32, timeline: u64) {
        self.ancestors.push(slot);
        while let Some(slot) = self.ancestors.pop() {
            let Some(page) = self
                .resident_stream
                .get_mut(slot as usize)
                .and_then(Option::as_mut)
            else {
                continue;
            };
            if page.last_used_timeline >= timeline {
                continue;
            }
            self.lru.touch(
                slot,
                page.lod_level.into(),
                Some(page.last_used_timeline),
                timeline,
            );
            page.last_used_timeline = timeline;
            if let Some(asset) = self.assets[page.runtime_asset_id as usize].as_ref() {
                self.ancestors
                    .extend(asset.parent_slots(page.resource_page_idx).flatten());
            }
        }
    }

    /// Expand parents before submitting a page. Pending pages retain their
    /// priority until installed or aged out without requesting duplicate reads.
    fn request_streaming_page_with_parents(
        &mut self,
        aid: u32,
        req_page: u32,
        prio: u16,
        cur_tl: u64,
        limit: u32,
    ) -> Result<()> {
        self.requests.clear();
        self.requests.push((req_page, prio, false));
        // Registration validates a strictly decreasing parent index. The
        // per-frame priority stamp folds repeated visits to a shared parent.
        while let Some((p_idx, p_prio, expanded)) = self.requests.pop() {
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
            if p_prio == Self::PREFETCH_PRIORITY
                && (asset.stream_pending_io[s_idx] || asset.stream_to_phys[s_idx].is_some())
            {
                // A speculative descendant cannot demote an in-flight
                // parent or keep an already resident parent hot.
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
                self.requests.push((p_idx, p_prio, true));
                let parent_prio = if p_prio == Self::PREFETCH_PRIORITY {
                    // Logical page order installs speculative parents first.
                    p_prio
                } else if p_prio < Self::MAIN_PRIORITY {
                    (p_prio + 1).min(Self::MAIN_PRIORITY - 1)
                } else {
                    p_prio.saturating_add(1)
                };
                self.requests.extend(
                    asset
                        .streaming_parents(p_idx)
                        .map(|page| (page, parent_prio, false)),
                );
                continue;
            }
            let target = PageTarget {
                unit_id: aid,
                generation: asset.generation,
                page_in_unit: p_idx,
            };
            if asset.stream_pending_io[s_idx] {
                if p_prio > old {
                    self.streamer.promote(&target, p_prio);
                }
                continue;
            }
            // Leave at least half the pending slots available to camera requests.
            let pending_limit = if p_prio < Self::MAIN_PRIORITY {
                Self::MAX_PENDING_PAGES / 2
            } else {
                Self::MAX_PENDING_PAGES
            };
            let pending = self.streamer.in_flight_count() + self.ready_stream_pages.len();
            if pending as u32 >= pending_limit.min(limit) {
                continue;
            }
            // A parent can hit backpressure even while its smaller child
            // would fit. Leave the child eligible for the next retry.
            if asset.orphaned(p_idx) {
                continue;
            }
            let st = asset.page_states[p_idx as usize];
            if let Some(path) = asset.file_path.clone() {
                if self.streamer.request_with_io_generation(
                    target,
                    self.frame_id,
                    target.generation,
                    p_prio,
                    u64::from(st.bulk_size),
                    move |ctx| target.read(ctx, path, st),
                )? {
                    asset.stream_pending_io[s_idx] = true;
                }
            } else if let Some(blobs) = asset.in_memory_streaming_blobs.as_ref()
                && let Some(raw) = blobs.get(s_idx)
                && let Some(ready) = ReadyStreamingPage::decode(aid, p_idx, st, raw)
            {
                self.ready_stream_pages.push(ready);
                asset.stream_pending_io[s_idx] = true;
            }
        }
        Ok(())
    }

    pub(crate) fn hint_view(&mut self, aid: u32, pixels_per_unit: f32) {
        if let Some(Some(asset)) = self.assets.get_mut(aid as usize) {
            asset.hints.pixels_per_unit = asset.hints.pixels_per_unit.max(pixels_per_unit);
        }
    }

    fn prefetch_view(&mut self, cur_tl: u64, installs: usize) -> Result<()> {
        self.stats.prefetched_pages = 0;
        let before = self.pending_stream_count() as u32;
        let limit =
            (Self::MAX_PENDING_PAGES / 2).min(before.saturating_add(installs.min(32) as u32));
        let mut requested = Vec::new();
        // A full pool pauses speculation. Required pages may still replace
        // completed, unprotected leaves through the normal install path.
        let room = Self::MAX_PENDING_PAGES.saturating_sub(before) as usize;
        let mut pinned_missing: Vec<(u32, u32)> = Vec::new();
        for (aid, slot) in self.assets.iter_mut().enumerate() {
            if let Some(a) = slot {
                if pinned_missing.len() < room
                    && !a.deferred_ray_pages.is_empty()
                    && self.frame_counter >= a.accept_requests_at
                {
                    a.deferred_ray_pages.retain(|&page| {
                        let index = (page - a.num_root_pages) as usize;
                        if a.stream_to_phys[index].is_some() {
                            return false;
                        }
                        if pinned_missing.len() < room && !a.stream_pending_io[index] {
                            pinned_missing.push((aid as u32, page));
                        }
                        true
                    });
                }
                if before >= limit {
                    a.hints.pause();
                    continue;
                }
                a.hints.collect(
                    aid as u32,
                    &a.stream_to_phys,
                    &a.stream_pending_io,
                    &mut requested,
                );
            }
        }
        for (aid, page) in pinned_missing {
            if self.pending_stream_count() >= Self::MAX_PENDING_PAGES as usize {
                break;
            }
            self.request_streaming_page_with_parents(
                aid,
                page,
                u16::MAX,
                cur_tl,
                Self::MAX_PENDING_PAGES,
            )?;
        }
        // Page numbers only express dependency order within one asset. A
        // close-up fallback should refine before a distant asset's first
        // page. Propagated parent errors sort ahead of their descendants,
        // with page order breaking ties. GPU feedback still has first claim.
        let projected = |&(index, aid): &(u32, u32)| {
            let asset = self.assets[aid as usize].as_ref().unwrap();
            asset.hints.projected_error(index as usize)
        };
        requested
            .sort_unstable_by(|a, b| projected(b).total_cmp(&projected(a)).then_with(|| a.cmp(b)));
        for (index, aid) in requested {
            if self.pending_stream_count() < limit as usize {
                let page = self.assets[aid as usize].as_ref().unwrap().num_root_pages + index;
                self.request_streaming_page_with_parents(
                    aid,
                    page,
                    Self::PREFETCH_PRIORITY,
                    cur_tl,
                    limit,
                )?;
            }
            // A parent alone can exhaust the remaining budget. Test the
            // requested page itself, including lane backpressure.
            let a = self.assets[aid as usize].as_mut().unwrap();
            if !a.stream_pending_io[index as usize] && a.stream_to_phys[index as usize].is_none() {
                a.hints.deferred.push(index);
            }
        }
        self.stats.prefetched_pages = (self.pending_stream_count() as u32).saturating_sub(before);
        Ok(())
    }

    /// Start asynchronous reads before view, table and texture uploads.
    pub(crate) fn request_view_pages(
        &mut self,
        feedback_requests: &[(u32, u32)],
        used_bits: &[u32],
        cur_tl: u64,
        budgets: PageBudgets,
        frame_id: u64,
    ) -> Result<()> {
        self.frame_id = frame_id;
        self.stats.pages_uploaded_this_frame = 0;
        self.stats.pages_evicted_this_frame = 0;
        self.frame_counter += 1;
        self.stats.feedback_requests = feedback_requests.len() as u32;
        self.stats.shadow_requests = 0;
        self.stats.shadow_installs = 0;

        // Mark all resident streaming pages actively rendered by GPU frame `N - 2` hot in LRU!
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

        // Feedback arrives in descending order so visible pages have first claim on the I/O budget.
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
            let prio = raw_prio.clamp(1, u16::MAX as u32 - 16) as u16;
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
            )?;
        }

        // Limit speculation to unclaimed pool space (free + growable banks). Never displace a
        // visible page just to look ahead while the pool is under pressure.
        let reserved = self.pending_stream_count();
        let total_free = self.free_stream_slots.len() + self.stream_unallocated_slots();
        let spare = total_free.saturating_sub(reserved);
        self.prefetch_view(cur_tl, budgets.geometry_installs.min(spare))
    }
}
