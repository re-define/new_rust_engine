use super::*;
use engine_assets::{
    GpuClusterAsset, GpuPagedClusterGroup, MeshFlags, PageStreamingState, PagedDagMetadata,
    bake_mesh_dag_bvh, pack_dag_into_pages, primitives, skin_foliage_mesh,
};
use engine_rhi_vulkan::{DeferredDeletionQueue, MAX_FRAMES_IN_FLIGHT};

impl GeometryStreamingSystem {
    fn limit_stream_slots_for_test(&mut self, slots: Vec<u32>) -> Result<()> {
        if self.stream_banks.is_empty() {
            self.ensure_stream_bank()?;
        }
        self.max_stream_pages = self.stats.stream_pages_capacity;
        self.free_stream_slots = slots;
        Ok(())
    }

    fn tick_streaming_and_uploads(
        &mut self,
        feedback_requests: &[(u32, u32)],
        used_bits: &[u32],
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        completed_tl: u64,
        budgets: PageBudgets,
    ) -> Result<Vec<StagingCopyCmd>> {
        self.request_view_pages(feedback_requests, used_bits, cur_tl, budgets, cur_tl)?;
        let deletions = DeferredDeletionQueue::default();
        let copies =
            self.install_ready_pages(staging, &deletions, cur_tl, completed_tl, budgets)?;
        assert_eq!(deletions.stats().pending, 0);
        Ok(copies)
    }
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
    // The two pages cross at one and four times the prefetch threshold.
    let first = ViewHints::THRESHOLD;
    let second = 4. * first;
    hints.pixels_per_unit = first.next_down();
    hints.collect(7, &[None, None], &[false; 2], &mut requests);
    assert!(requests.is_empty());
    for scale in [first, first.next_up(), 2. * first, second.next_down()] {
        hints.pixels_per_unit = scale;
        hints.collect(7, &[None, None], &[false; 2], &mut requests);
    }
    assert_eq!(requests, [(0, 7)]);
    hints.pixels_per_unit = second;
    hints.collect(7, &[None, None], &[false; 2], &mut requests);
    assert_eq!(requests, [(0, 7), (1, 7)]);
    hints.collect(7, &[None, None], &[false; 2], &mut requests);
    hints.pixels_per_unit = second;
    hints.collect(7, &[Some(0), None], &[false, true], &mut requests);
    assert_eq!(requests.len(), 2);
}

#[test]
fn prefetch_error_reaches_all_ancestors_and_rejects_invalid_chains() -> Result<()> {
    // Index zero is the pinned root. Page 4 depends on two branches sharing 1.
    let mut hints = ViewHints::new(&[], 1, 5);
    hints.errors = vec![0.1, 0.2, 0.3, 2.5, 0.4];
    let mut pages = [PageStreamingState::default(); 6];
    let deps = [0, 1, 1, 2, 3];
    for (page, base, count) in [(1, 0, 1), (2, 1, 1), (3, 2, 1), (4, 3, 2)] {
        pages[page].deps_start = base;
        pages[page].deps_count = count;
    }
    hints.propagate(1, &pages, &deps)?;
    assert_eq!(hints.errors, [2.5, 2.5, 2.5, 2.5, 0.4]);
    assert!(hints.propagate(1, &pages, &deps[..4]).is_err());
    assert!(hints.propagate(1, &pages, &[0, 1, 1, 4, 3]).is_err());
    Ok(())
}

#[test]
fn stalled_prefetch_keeps_the_low_error_parent_until_its_child_installs() -> Result<()> {
    let mesh = primitives::uv_sphere(64, 48);
    let dag = bake_mesh_dag_bvh(&mesh, false).unwrap();
    let mut meta = pack_dag_into_pages(&mesh, &dag).into_in_memory_metadata();
    assert!(meta.num_streaming_pages >= 2);
    let parent = meta.num_root_pages;
    let child = parent + 1;
    for g in &mut meta.groups {
        g.parent_error = if g.count_and_page >> 16 == child {
            2.
        } else {
            0.
        };
    }
    let state = &mut meta.page_states[child as usize];
    state.deps_start = meta.page_dependencies.len() as u32;
    state.deps_count = 1;
    meta.page_dependencies.push(parent);
    let device = VulkanDevice::new(false)?;
    let mut system =
        GeometryStreamingSystem::new(device.clone(), &IoPool::new(1, Default::default())?)?;
    let (aid, _) = system.queue_asset("projection/stalled", meta)?.unwrap();
    let mut tiny = StagingRingBuffer::new(device.clone(), 128 << 10)?;
    let budgets = PageBudgets::default();
    let frame = GeometryStreamingSystem::PENDING_PAGE_MAX_AGE_FRAMES + 3;
    for tick in 1..frame {
        system.hint_view(aid, 1e3);
        system.tick_streaming_and_uploads(&[], &[], &mut tiny, tick, tick - 1, budgets)?;
        assert_eq!(system.stats.io_pending, 2);
        assert_eq!(system.stats.pages_uploaded_this_frame, 0);
    }
    let mut ring = StagingRingBuffer::new(device, 4 << 20)?;
    system.hint_view(aid, 1e3);
    system.tick_streaming_and_uploads(&[], &[], &mut ring, frame, frame - 1, budgets)?;
    assert_eq!(system.stats.io_pending, 0);
    assert_eq!(system.stats.stream_pages_resident, 2);
    assert_eq!(system.stats.prefetched_pages, 0);
    Ok(())
}

#[test]
fn prefetch_uses_dependency_budget_without_gpu_feedback() -> Result<()> {
    let mesh = primitives::uv_sphere(64, 48);
    let dag = bake_mesh_dag_bvh(&mesh, false).unwrap();
    let mut meta = pack_dag_into_pages(&mesh, &dag).into_in_memory_metadata();
    assert!(meta.num_streaming_pages >= 2);
    // Isolate the scheduler from the sphere's changing simplification
    // errors. The second close page must beat the first distant page.
    for group in &mut meta.groups {
        let page = group.count_and_page >> 16;
        if page >= meta.num_root_pages {
            group.parent_error = if page == meta.num_root_pages { 2. } else { 1. };
        }
    }
    let device = VulkanDevice::new(false)?;
    let mut system =
        GeometryStreamingSystem::new(device.clone(), &IoPool::new(1, Default::default())?)?;
    let (far, _) = system.queue_asset("distant", meta.clone())?.unwrap();
    let (aid, _) = system.queue_asset("close", meta)?.unwrap();
    assert!(far < aid);
    let mut ring = StagingRingBuffer::new(device, 4 << 20)?;
    system.hint_view(far, 1.);
    system.hint_view(aid, 3.);
    let budgets = PageBudgets {
        geometry_installs: 1,
        ..Default::default()
    };
    system.tick_streaming_and_uploads(&[], &[], &mut ring, 1, 0, budgets)?;
    assert_eq!(system.stats.prefetched_pages, 1);
    assert_eq!(system.stats.feedback_requests, 0);
    assert_eq!(system.stats.stream_pages_resident, 1);
    let first = system.resident_stream.iter().flatten().next().unwrap();
    assert_eq!(
        first.runtime_asset_id, aid,
        "projected error must win over asset order"
    );
    assert!(
        !system.assets[far as usize]
            .as_ref()
            .unwrap()
            .hints
            .deferred
            .is_empty()
    );
    assert_eq!(system.stats.shadow_installs, 0);
    // A stationary view must continue the initial burst even across a
    // zero-budget frame. The GPU has not issued any feedback requests.
    system.hint_view(far, 1.);
    system.hint_view(aid, 3.);
    let paused = PageBudgets {
        geometry_installs: 0,
        ..budgets
    };
    system.tick_streaming_and_uploads(&[], &[], &mut ring, 2, 1, paused)?;
    assert_eq!(system.stats.prefetched_pages, 0);
    system.hint_view(far, 1.);
    system.hint_view(aid, 3.);
    system.tick_streaming_and_uploads(&[], &[], &mut ring, 3, 2, budgets)?;
    assert_eq!(system.stats.prefetched_pages, 1);
    assert_eq!(system.stats.stream_pages_resident, 2);
    assert!(
        system
            .resident_stream
            .iter()
            .flatten()
            .all(|page| page.runtime_asset_id == aid)
    );
    Ok(())
}

#[test]
fn a_deferred_hint_cools_on_retreat_and_a_paused_hint_resumes() {
    let mut hints = ViewHints {
        errors: vec![1., 0.5],
        deferred: vec![0, 1],
        pixels_per_unit: 1.5 * ViewHints::THRESHOLD,
        previous: 4. * ViewHints::THRESHOLD,
    };
    let mut requests = Vec::new();
    hints.collect(7, &[None; 2], &[false; 2], &mut requests);
    assert_eq!(requests, [(0, 7)]);
    assert!(hints.deferred.is_empty());
    hints.pixels_per_unit = 4. * ViewHints::THRESHOLD;
    hints.pause();
    hints.pixels_per_unit = 4. * ViewHints::THRESHOLD;
    hints.collect(7, &[None; 2], &[true, false], &mut requests);
    assert_eq!(requests, [(0, 7), (1, 7)]);
}

#[test]
fn speculative_geometry_does_not_replace_a_visible_page_that_took_the_last_slot() -> Result<()> {
    let mesh = primitives::uv_sphere(64, 48);
    let dag = bake_mesh_dag_bvh(&mesh, false).unwrap();
    let pack = || pack_dag_into_pages(&mesh, &dag).into_in_memory_metadata();
    let device = VulkanDevice::new(false)?;
    let mut system =
        GeometryStreamingSystem::new(device.clone(), &IoPool::new(1, Default::default())?)?;
    let (a, _) = system.queue_asset("prediction", pack())?.unwrap();
    let (b, _) = system.queue_asset("visible", pack())?.unwrap();
    system.limit_stream_slots_for_test(vec![0])?;
    let first = system.assets[b as usize].as_ref().unwrap().num_root_pages;
    let budgets = PageBudgets::default();
    system.hint_view(a, 1e6);
    system.request_view_pages(&[], &[], 1, budgets, 1)?;
    assert_eq!(system.stats.prefetched_pages, 1);
    let mut staging = StagingRingBuffer::new(device, 4 << 20)?;
    system.tick_streaming_and_uploads(
        &[(((b << 16) | first) + 1, 32769)],
        &[],
        &mut staging,
        2,
        1,
        budgets,
    )?;
    assert_eq!(
        system.resident_stream[0].as_ref().unwrap().runtime_asset_id,
        b
    );
    assert!(system.ready_stream_pages.is_empty());
    system.tick_streaming_and_uploads(&[], &[], &mut staging, 3, 2, budgets)?;
    assert_eq!(
        system.resident_stream[0].as_ref().unwrap().runtime_asset_id,
        b
    );
    assert_eq!(system.stats.total_pages_evicted, 0);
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
    let mut system =
        GeometryStreamingSystem::new(device.clone(), &IoPool::new(1, Default::default())?)?;
    let (aid, _) = system.queue_asset("test/sphere", meta)?.unwrap();
    system.limit_stream_slots_for_test(vec![0])?;
    let request = [(((aid << 16) | child) + 1, 32768)];
    let mut tiny = StagingRingBuffer::new(device.clone(), 128 << 10)?;
    let budgets = PageBudgets::default();
    let copies = system.tick_streaming_and_uploads(&request, &[], &mut tiny, 1, 0, budgets)?;
    // Metadata must be valid even before a page can be installed.
    assert_eq!(copies.len(), 3);
    assert_disjoint(&copies);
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

fn assert_disjoint(copies: &[StagingCopyCmd]) {
    let mut spans: Vec<_> = copies
        .iter()
        .map(|c| (c.dst_buffer, c.dst_offset, c.dst_offset + c.size))
        .collect();
    spans.sort_unstable();
    for pair in spans.windows(2) {
        assert!(
            pair[0].0 != pair[1].0 || pair[0].2 <= pair[1].1,
            "overlapping transfers: {pair:?}"
        );
    }
}

fn staged_for<'a>(
    ring: &'a StagingRingBuffer,
    copies: &[StagingCopyCmd],
    dst: engine_rhi::BufferHandle,
) -> Result<&'a [u8]> {
    let mut writes = copies.iter().filter(|c| c.dst_buffer == dst);
    let cp = writes.next().expect("missing table");
    assert!(
        writes.next().is_none(),
        "expected a single transfer for this table"
    );
    assert_eq!(cp.src_buffer, ring.buffer.handle);
    let start = cp.src_offset as usize;
    Ok(&ring.buffer.read_mapped()?[start..start + cp.size as usize])
}

#[test]
fn detached_shared_header_cannot_publish_a_reused_asset_before_its_own_slice() -> Result<()> {
    let mut cube = primitives::unit_cube();
    cube.flags = MeshFlags::DAG_ELIGIBLE;
    let dag = bake_mesh_dag_bvh(&cube, false).unwrap();
    let pack = || pack_dag_into_pages(&cube, &dag).into_in_memory_metadata();
    let device = VulkanDevice::new(false)?;
    let mut system =
        GeometryStreamingSystem::new(device.clone(), &IoPool::new(1, Default::default())?)?;
    // Exercise event publication even on a KHR-only adapter. No CLAS commands are submitted.
    system.clas_tracking_enabled = true;
    let deletion = DeferredDeletionQueue::default();
    let (old, _) = system.queue_asset("header", pack())?.unwrap();
    let (sibling, _) = system.queue_asset("sibling", pack())?.unwrap();
    system.unregister_asset(old, 1, &deletion);
    let (new, _) = system.queue_asset("replacement", pack())?.unwrap();
    assert_eq!(new, old);
    let first = system.pending_root_uploads.front().unwrap();
    let slot = first.phys_slot;
    assert!(
        system
            .pending_root_uploads
            .iter()
            .all(|r| r.phys_slot == slot)
    );
    let base = system.pending_root_uploads.back().unwrap().cluster_base;
    assert!(base > 0);
    // Room for the shared header and its original slice, but no live slice.
    let capacity =
        STREAMING_PAGE_BYTES as u64 + system.metadata_bytes() + first.payload.byte_len() + 128;
    let mut small = StagingRingBuffer::new(device.clone(), capacity)?;
    let budgets = PageBudgets::default();
    let before = system.revisions.clone();
    let copies = system.install_ready_pages(&mut small, &deletion, 1, 0, budgets)?;
    assert_disjoint(&copies);
    assert_eq!(system.pending_root_uploads.len(), 2);
    assert_eq!(system.revisions, before);
    assert!(!system.asset_ray_info(new).unwrap().root_uploaded);
    assert!(!system.asset_ray_info(sibling).unwrap().root_uploaded);
    assert!(system.pending_clas_installs.is_empty());
    let group_buffer = system.assets[new as usize]
        .as_ref()
        .unwrap()
        .groups_buf
        .handle;
    let group = bytemuck::pod_read_unaligned::<GpuPagedClusterGroup>(staged_for(
        &small,
        &copies,
        group_buffer,
    )?);
    assert_eq!(
        group.resident_page_cluster,
        engine_assets::PHYS_PAGE_INVALID
    );
    let bank = system.root_banks[(slot / GEOM_ROOT_BANK_PAGES) as usize].handle;
    let offset = u64::from(slot % GEOM_ROOT_BANK_PAGES) * ROOT_PAGE_BYTES as u64;
    let header = copies
        .iter()
        .find(|c| c.dst_buffer == bank && c.dst_offset == offset)
        .unwrap();
    assert_eq!(
        header.size as usize,
        size_of::<engine_assets::GpuGeomPageHeader>()
    );

    let mut ring = StagingRingBuffer::new(device, 1 << 20)?;
    let copies = system.install_ready_pages(&mut ring, &deletion, 2, 1, budgets)?;
    assert_disjoint(&copies);
    assert!(system.asset_ray_info(sibling).unwrap().root_uploaded);
    assert!(system.asset_ray_info(new).unwrap().root_uploaded);
    assert_eq!(system.pending_clas_installs.len(), 2);
    assert!(
        system
            .pending_clas_installs
            .contains_key(&(true, slot, base))
    );
    let patch = staged_for(&ring, &copies, group_buffer)?;
    assert_eq!(
        u32::from_le_bytes(patch.try_into().unwrap()),
        engine_assets::pack_page_cluster(true, slot, base)
    );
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
    let mut system =
        GeometryStreamingSystem::new(device.clone(), &IoPool::new(1, Default::default())?)?;
    let deletion = DeferredDeletionQueue::default();
    let budgets = PageBudgets::default();
    let mut staging = StagingRingBuffer::new(device, 4 << 20)?;
    let (id, _) = system.queue_asset("old", pack())?.unwrap();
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
    let occupied = u64::from(system.stats.stream_pages_resident);
    system.unregister_asset(id, 1, &deletion);
    assert_eq!(system.stats.total_pages_retired, occupied);
    assert_eq!(system.stats.total_pages_evicted, 0);
    assert_eq!(system.stats.total_streamable_bytes, 0);
    assert_eq!(
        system.free_root_slots.len(),
        system.stats.root_pages_capacity as usize
    );
    assert_eq!(
        system.free_stream_slots.len(),
        system.stats.stream_pages_capacity as usize
    );
    assert!(system.resident_stream.iter().all(Option::is_none));
    assert_eq!(deletion.collect(0), 0);
    assert_eq!(deletion.collect(1), 1);
    // Simulate retirement before SceneTransfer has consumed the metadata batch.
    // The reused index must publish the new buffers exactly once.
    let (again, desc_bda) = system.queue_asset("new", pack())?.unwrap();
    assert_eq!(again, id);
    let published = system.install_ready_pages(&mut staging, &deletion, 2, 1, budgets)?;
    assert_disjoint(&published);
    let new = system.assets[id as usize].as_ref().unwrap();
    assert_eq!(new.asset_desc_buf.device_address, desc_bda);
    let desc = bytemuck::pod_read_unaligned::<GpuClusterAsset>(staged_for(
        &staging,
        &published,
        new.asset_desc_buf.handle,
    )?);
    assert_eq!(desc.bvh_bda, new.bvh_buf.device_address);
    assert_eq!(desc.groups_bda, new.groups_buf.device_address);
    assert_eq!(desc.runtime_asset_id, again);
    let groups = staged_for(&staging, &published, new.groups_buf.handle)?;
    assert_eq!(
        groups.len(),
        new.group_count * size_of::<GpuPagedClusterGroup>()
    );
    assert!(
        groups
            .as_chunks::<{ size_of::<GpuPagedClusterGroup>() }>()
            .0
            .iter()
            .any(|g| {
                let group = bytemuck::pod_read_unaligned::<GpuPagedClusterGroup>(g);
                group.resident_page_cluster != engine_assets::PHYS_PAGE_INVALID
            })
    );
    assert!(system.pending_metadata.is_empty());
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
    system.tick_streaming_and_uploads(&requests, &[], &mut staging, frame, frame - 1, budgets)?;
    assert_eq!(system.stats.stream_pages_resident, 1);
    Ok(())
}

#[test]
fn insufficient_budget_for_eviction_does_not_publish_or_lose_the_old_slot() -> Result<()> {
    let mesh = primitives::uv_sphere(64, 48);
    let dag = bake_mesh_dag_bvh(&mesh, false).unwrap();
    let pack = || pack_dag_into_pages(&mesh, &dag).into_in_memory_metadata();
    let device = VulkanDevice::new(false)?;
    let mut system =
        GeometryStreamingSystem::new(device.clone(), &IoPool::new(1, Default::default())?)?;
    let (a, _) = system.queue_asset("first", pack())?.unwrap();
    let (b, _) = system.queue_asset("second", pack())?.unwrap();
    system.limit_stream_slots_for_test(vec![0])?;
    let first_stream = system.assets[a as usize].as_ref().unwrap().num_root_pages;
    let request = |id: u32| {
        [(
            ((id << 16) | first_stream) + 1,
            u32::from(GeometryStreamingSystem::MAIN_PRIORITY),
        )]
    };
    let budgets = PageBudgets::default();
    let mut ring = StagingRingBuffer::new(device.clone(), 4 << 20)?;
    system.tick_streaming_and_uploads(&request(a), &[], &mut ring, 1, 0, budgets)?;
    let before = system.revisions.clone();
    system.request_view_pages(&request(b), &[], 2, budgets, 2)?;
    let ready = &system.ready_stream_pages[0];
    let words = ready.fixup.part_fixups.len() + ready.fixup.parent_fixups.len();
    assert!(words > 0);
    // Space for the incoming page but none of the old asset's unlink writes.
    let size = STREAMING_PAGE_BYTES as u64 + ready.payload.len() as u64 + (1 + words as u64) * 16;
    let mut small = StagingRingBuffer::new(device, size)?;
    assert!(
        system
            .install_ready_pages(&mut small, &DeferredDeletionQueue::default(), 2, 1, budgets)?
            .is_empty()
    );
    assert_eq!(system.revisions, before);
    assert_eq!(system.stats.io_pending, 1);
    assert_eq!(
        system.resident_stream[0].as_ref().unwrap().runtime_asset_id,
        a
    );
    let copies = system.tick_streaming_and_uploads(&request(b), &[], &mut ring, 3, 2, budgets)?;
    assert_eq!(system.stats.pages_evicted_this_frame, 1);
    assert_eq!(system.stats.stream_pages_resident, 1);
    assert_eq!(system.stats.io_pending, 0);
    for (id, expected) in [(a, None), (b, Some(0))] {
        assert_eq!(system.revisions[id as usize], before[id as usize] + 1);
        assert_eq!(
            system.assets[id as usize]
                .as_ref()
                .unwrap()
                .stream_slot(first_stream),
            expected
        );
    }
    assert_disjoint(&copies);
    Ok(())
}

#[test]
fn disk_page_crc_failure_retains_full_width_target_and_releases_capacity() -> Result<()> {
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sphere.ndag");
    let mesh = primitives::uv_sphere(64, 48);
    let dag = bake_mesh_dag_bvh(&mesh, false).unwrap();
    pack_dag_into_pages(&mesh, &dag).write_to_file(&path)?;
    let meta = PagedDagMetadata::load_from_file(&path).unwrap();
    let mut state = meta.page_states[meta.num_root_pages as usize];
    let pool = IoPool::new(1, Default::default())?;
    let lane = pool.lane("test", 4, 1 << 20);
    let target = PageTarget {
        unit_id: 100_000,
        generation: 9,
        page_in_unit: 99_999,
    };
    let fetch = |state: PageStreamingState| -> Result<ReadyStreamingPage> {
        let clone = path.clone();
        let request = IoRequest {
            frame: 32,
            generation: 9,
            estimated_bytes: state.bulk_size.into(),
            priority: 1,
        };
        let mut read = lane
            .try_submit(request, move |ctx| target.read(ctx, clone, state))?
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(value) = read.poll() {
                return value;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    };
    let ready = fetch(state)?;
    assert_eq!(
        (ready.runtime_asset_id, ready.resource_page_idx),
        (100_000, 99_999)
    );
    state.page_crc32 ^= 1;
    let message = fetch(state).err().unwrap().to_string();
    assert!(
        message.contains("CRC32") && message.contains("99999") && message.contains("sphere.ndag")
    );
    assert_eq!(lane.stats().failed, 1);
    assert_eq!(lane.stats().bytes_read, 2 * u64::from(state.bulk_size));
    Ok(())
}

#[test]
fn root_growth_preserves_in_flight_addresses_and_slot_identity() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let mut system = GeometryStreamingSystem::new(device, &IoPool::new(1, Default::default())?)?;
    assert!(system.reserve_roots(2)?);
    let slot = system.free_root_slots.pop().unwrap();
    let old = system.root_addresses();
    assert_ne!(old[0], 0);
    assert_eq!(old[1], 0);
    assert!(system.reserve_roots(GEOM_ROOT_BANK_PAGES as usize)?);
    let new = system.root_addresses();
    assert_eq!(new[0], old[0]);
    assert_ne!(new[1], 0);
    assert_ne!(new[1], old[0]);
    assert_eq!(system.free_root_slots.last(), Some(&GEOM_ROOT_BANK_PAGES));
    assert!(!system.free_root_slots.contains(&slot));
    assert_eq!(system.stats.root_pages_capacity, GEOM_ROOT_BANK_PAGES * 2);
    assert!(!system.reserve_roots(GeometryStreamingSystem::MAX_ROOT_PAGES as usize)?);
    assert_eq!(system.root_addresses(), new);
    Ok(())
}

#[test]
fn stream_banks_start_empty_and_grow_lazily_preserving_addresses() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let mut system = GeometryStreamingSystem::new(device, &IoPool::new(1, Default::default())?)?;
    assert_eq!(system.stats.stream_pages_capacity, 0);
    assert_eq!(system.stream_addresses(), [0u64; GEOM_STREAM_BANKS]);
    assert!(system.ensure_stream_bank()?);
    let first = system.stream_addresses();
    assert_ne!(first[0], 0);
    assert_eq!(first[1], 0);
    assert_eq!(system.stats.stream_pages_capacity, GEOM_STREAM_BANK_PAGES);
    assert!(system.ensure_stream_bank()?);
    let second = system.stream_addresses();
    assert_eq!(second[0], first[0]);
    assert_ne!(second[1], 0);
    assert_eq!(
        system.stats.stream_pages_capacity,
        GEOM_STREAM_BANK_PAGES * 2
    );
    Ok(())
}
