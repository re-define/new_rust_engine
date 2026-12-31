use super::encoding::{FADE_SHIFT, FADE_STEPS, PRIOR_MIP_SHIFT, advance_refinement, next_bias};
use super::pool::PoolKind;
use super::*;
use crate::paging::PageBudgets;
use engine_assets::{AssetRegistry, SvtMipDesc, TextureAsset};
use engine_rhi::RhiImageBinding;
use engine_rhi_vulkan::StagingRingBuffer;

#[test]
fn svt_refinement_and_mip_bias_encoding() {
    let coarse = pack_svt_page_entry(15, 23, 4);
    let fine = pack_svt_page_entry(22, 1, 0);
    assert_eq!(advance_refinement(0, fine), fine);
    assert_eq!(advance_refinement(fine, coarse), coarse);
    let mut entry = coarse;
    for remaining in (0..FADE_STEPS).rev() {
        entry = advance_refinement(entry, fine);
        assert_eq!(entry & ((1 << PRIOR_MIP_SHIFT) - 1), fine);
        assert_eq!(entry >> FADE_SHIFT, remaining);
        if remaining > 0 {
            assert_eq!((entry >> PRIOR_MIP_SHIFT) & 15, 4);
        }
    }
    assert_eq!(entry, fine);
    let halfway = advance_refinement(coarse, pack_svt_page_entry(3, 4, 2));
    assert_eq!(
        advance_refinement(halfway, fine),
        advance_refinement(coarse, fine)
    );
    assert_eq!(advance_refinement(halfway, coarse), coarse);

    assert!(next_bias(0.0, 100, 4, 100) > 0.0);
    assert!(next_bias(1.0, 30, 4, 100) < 1.0);
    assert_eq!(next_bias(1.0, 100, 70, 100), 0.0);
}

#[test]
fn disk_and_runtime_tiles_keep_root_fallback_and_discard_stale_generations() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let heap = BindlessHeap::new(device.clone())?;
    let mut staging = StagingRingBuffer::new(device.clone(), 4 << 20)?;

    verify_disk_svt_and_stale_generation(&device, &heap, &mut staging)?;
    // Disk fixture leaves a pending direct image in addition to the three
    // atlases and three placeholders. Tiled entries share their atlas slot.
    assert_eq!(heap.reclaim_completed(0), 7);
    staging.reclaim(u64::MAX);
    verify_runtime_svt_and_in_place_refresh(device.clone(), heap.clone(), &mut staging)?;
    assert_eq!(heap.reclaim_completed(0), 6);
    staging.reclaim(u64::MAX);
    verify_rvt_volume_replacement(&device, &heap, &mut staging)
}

fn verify_rvt_volume_replacement(
    device: &Arc<VulkanDevice>,
    bindless: &BindlessHeap,
    staging: &mut StagingRingBuffer,
) -> Result<()> {
    use engine_rhi::BufferUsage;
    use engine_rhi_vulkan::{DeferredDeletionQueue, GpuBuffer, MemoryClass, MemoryLocation};
    let new_buffer = |name, size| {
        GpuBuffer::new(
            device.clone(),
            MemoryClass::Frame,
            name,
            size,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )
    };
    let mut table = new_buffer("RvtTable", size_of::<rvt::GpuRvtVolumeTable>() as u64)?;
    let mut stamps = new_buffer("RvtStamps", size_of::<rvt::GpuRvtStamp>() as u64)?;
    let deletions = DeferredDeletionQueue::default();
    let mut gpu = RvtGpuRuntime::default();
    let mut tick = |gpu: &mut RvtGpuRuntime,
                    table: &mut GpuBuffer,
                    sides: &[u32],
                    timeline,
                    staging: &mut StagingRingBuffer|
     -> Result<Vec<_>> {
        let mut copies = Vec::new();
        let mut packet = rvt::RvtFramePacket::default();
        for &side in sides {
            let mut volume = rvt::RvtVolumeDesc::default();
            volume.config.physical_tiles_per_row = side;
            volume.config.virtual_resolution = 512;
            packet.volumes.push(volume);
        }
        gpu.tick_and_upload(rvt_gpu::RvtTickInput {
            device,
            bindless,
            deletions: &deletions,
            packet: &packet,
            feedback_requests: &[],
            surface_edits: 0,
            svt_tiles_uploaded: 0,
            staging,
            cur_tl: timeline,
            completed_tl: 0,
            rvt_stamps_buf: &mut stamps,
            rvt_table_buf: table,
            copies: &mut copies,
        })
        .inspect_err(|_| {
            assert!(
                copies.is_empty(),
                "RVT published an incomplete upload batch"
            )
        })?;
        Ok(copies)
    };
    let target = GpuImage::new_2d(
        device.clone(),
        engine_rhi::RhiImageDesc {
            name: "RvtStoragePressure",
            width: 1,
            height: 1,
            format: Format::R8G8B8A8Unorm,
            usage: engine_rhi::ImageUsage::STORAGE,
            aspect: engine_rhi::ImageAspect::COLOR,
            mip_levels: 1,
            memory_class: MemoryClass::Target as u8,
        },
    )?;
    let mut pressure =
        vec![RhiImageBinding::storage(target.view); BindlessHeap::MAX_STORAGE_IMAGES as usize];
    bindless.register_images(&mut pressure)?;
    let release = |slots: &[RhiImageBinding]| {
        for binding in slots {
            bindless.retire_storage_image(binding.storage_slot, 0);
        }
        assert_eq!(bindless.reclaim_completed(0), slots.len());
    };
    let full = tick(&mut gpu, &mut table, &[2], 99, staging).unwrap_err();
    assert!(full.to_string().contains("registering RVT"), "{full:#}");
    assert_eq!(gpu.volume_count(), 0);
    assert!(gpu.scratch().is_none());
    assert_eq!(deletions.stats().pending, 0);
    // Each default volume requires three pairs. Leave space for one replacement, not two.
    release(&pressure[..3]);
    tick(&mut gpu, &mut table, &[2], 100, staging)?;
    assert_eq!(gpu.pending_bakes().len(), 1);
    let scratch = gpu.scratch().unwrap().color_sampled_slot;
    release(&pressure[3..6]);
    let full = tick(&mut gpu, &mut table, &[3, 2], 101, staging).unwrap_err();
    assert!(full.to_string().contains("registering RVT"), "{full:#}");
    assert_eq!(gpu.volume_count(), 1);
    assert_eq!(gpu.scratch().unwrap().color_sampled_slot, scratch);
    assert_eq!(gpu.aggregate_stats().physical_capacity, 4);
    assert_eq!(deletions.stats().pending, 0);
    release(&pressure[6..]);
    let invalid = tick(&mut gpu, &mut table, &[3, u32::MAX], 101, staging).unwrap_err();
    assert!(
        invalid.to_string().contains("physical_tiles_per_row"),
        "{invalid:#}"
    );
    assert_eq!(gpu.aggregate_stats().physical_capacity, 4);
    assert_eq!(deletions.stats().pending, 0);
    tick(&mut gpu, &mut table, &[2], 102, staging)?;
    assert!(
        !gpu.has_pending_bakes(),
        "the valid root must still be resident"
    );
    let mut tight = StagingRingBuffer::new(device.clone(), 16)?;
    let copies = tick(&mut gpu, &mut table, &[3, 2], 103, &mut tight)?;
    assert_eq!(
        copies.len(),
        3,
        "missing RVT page tables or finalize job upload"
    );
    let jobs = gpu.scratch().unwrap().finalize_jobs_buf.handle;
    assert_eq!(
        copies.iter().filter(|cmd| cmd.dst_buffer == jobs).count(),
        1
    );
    assert!(
        copies
            .iter()
            .all(|cmd| cmd.src_buffer != tight.buffer.handle)
    );
    // The old atlas was last used by 102. Only the three spill buffers
    // used by the replacement's transfer remain live through 103.
    assert_eq!(deletions.collect(101), 0);
    assert_eq!(bindless.reclaim_completed(101), 0);
    assert_eq!(bindless.reclaim_completed(102), 6);
    assert_eq!(deletions.collect(102), 1);
    assert_eq!(deletions.collect(103), copies.len());
    assert_eq!(deletions.stats().pending, 0);
    assert_eq!(gpu.aggregate_stats().physical_capacity, 13);
    assert_eq!(gpu.pending_bakes().len(), 2);
    tick(&mut gpu, &mut table, &[], 104, staging)?;
    assert_eq!(gpu.volume_count(), 0);
    assert!(gpu.scratch().is_none());
    assert_eq!(bindless.reclaim_completed(102), 0);
    assert_eq!(deletions.collect(102), 0);
    assert_eq!(bindless.reclaim_completed(103), 15);
    assert_eq!(deletions.collect(103), 3);
    // The mapped volume table is written last. Force it to fail after
    // the page mapping and finalize list have both been staged.
    let mut short = new_buffer("RvtShort", 4)?;
    let err = tick(&mut gpu, &mut short, &[2], 105, staging).unwrap_err();
    assert!(
        err.to_string().contains("write_mapped out of range"),
        "{err:#}"
    );
    assert_eq!(gpu.volume_count(), 0);
    assert!(!gpu.has_pending_bakes());
    assert_eq!(bindless.reclaim_completed(0), 9);
    assert_eq!(deletions.stats().pending, 0);
    let retry = tick(&mut gpu, &mut table, &[2], 105, staging)?;
    assert_eq!(retry.len(), 2);
    assert_eq!(gpu.pending_bakes().len(), 1);
    // Failure after replacing a live volume. The two fresh volumes are
    // unpublished, while the old volume and reused scratch were used by 105.
    tick(&mut gpu, &mut short, &[3, 2], 106, staging).unwrap_err();
    assert_eq!(bindless.reclaim_completed(0), 12);
    assert_eq!(bindless.reclaim_completed(104), 0);
    assert_eq!(deletions.collect(104), 0);
    assert_eq!(bindless.reclaim_completed(105), 9);
    assert_eq!(deletions.collect(105), 2);
    // If the packet is unchanged, both resources belong to the earlier frame.
    tick(&mut gpu, &mut table, &[2], 106, staging)?;
    tick(&mut gpu, &mut short, &[2], 107, staging).unwrap_err();
    assert_eq!(bindless.reclaim_completed(105), 0);
    assert_eq!(deletions.collect(105), 0);
    assert_eq!(bindless.reclaim_completed(106), 9);
    assert_eq!(deletions.collect(106), 2);
    tick(&mut gpu, &mut table, &[2], 107, staging)?;
    gpu.retire_all(bindless, &deletions, 107);
    assert_eq!(bindless.reclaim_completed(106), 0);
    assert_eq!(bindless.reclaim_completed(107), 9);
    assert_eq!(deletions.collect(107), 2);
    assert_eq!(deletions.stats().pending, 0);
    Ok(())
}

fn verify_disk_svt_and_stale_generation(
    device: &Arc<VulkanDevice>,
    heap: &Arc<BindlessHeap>,
    staging: &mut StagingRingBuffer,
) -> Result<()> {
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir()?;
    let io = engine_jobs::io::IoPool::new(2, Default::default())?;
    let mut vt = VirtualTextureSystem::new(
        device.clone(),
        heap.clone(),
        Default::default(),
        engine_assets::ArchiveDirs::cache(dir.path()),
        &io,
    )?;
    assert!(vt.is_empty());
    assert_eq!(vt.len(), 0);
    let assets = AssetRegistry::new();
    verify_direct_exhaustion(&mut vt, &assets)?;
    crate::GpuSceneCache::verify_material_texture_retry(&mut vt, &assets)?;
    assert_eq!(heap.reclaim_completed(3), 1);
    assert_eq!(vt.deletions.collect(3), 1);
    assert_eq!(heap.reclaim_completed(4), 2);
    assert_eq!(vt.deletions.collect(4), 2);
    let usage = TextureUsage::LinearData;
    let source = |name: &str, v: u8| {
        assets
            .insert_named(
                name,
                TextureAsset::new(name, 512, 128, false, vec![v; 512 * 128 * 4]),
            )
            .id
    };
    let old = source("vt/old", 11);
    let slot = vt.resolve_or_upload(old, &assets, usage)?;
    assert!(!vt.is_empty());
    assert_eq!(vt.len(), 1);
    let serial = vt.registration_serial;
    let key = pack_svt_tile_key(slot, 0, 2, 0);
    let wanted = [(key, 19)];
    let mut tick =
        |vt: &mut VirtualTextureSystem, frame, serial, limit, keys: &[(u32, u32)]| -> Result<u32> {
            let (_, copies) = vt.tick_svt_feedback_and_uploads(
                TileFeedback {
                    keys,
                    serial,
                    frame,
                },
                staging,
                frame,
                frame - 1,
                PageBudgets {
                    texture_uploads: limit,
                    ..Default::default()
                },
            )?;
            Ok(copies.iter().map(|c| c.regions.len() as u32).sum())
        };
    assert_eq!(tick(&mut vt, 1, serial, 1, &wanted)?, 1);
    let pool = PoolKind::LinearUnorm as usize;
    let mip = |vt: &VirtualTextureSystem| (vt.svt_page_table_cpu[2] >> 16) & 15;
    assert_eq!(mip(&vt), 2);
    let deadline = Instant::now() + Duration::from_secs(5);
    while vt.io_stats().ready == 0 {
        assert!(Instant::now() < deadline);
        assert_eq!(tick(&mut vt, 2, serial, 0, &[])?, 0);
        std::thread::yield_now();
    }
    assert_eq!(vt.stats.tiles_resident, 1);
    vt.unload_texture(old, usage, 2);
    assert!(vt.is_empty());
    assert_eq!(vt.io_stats().source_bytes, 0);
    let new = source("vt/new", 212);
    assert_eq!(slot, vt.resolve_or_upload(new, &assets, usage)?);
    assert_eq!(tick(&mut vt, 3, serial, 1, &wanted)?, 1);
    assert!(!vt.pools[pool].resident.contains_key(&key));
    assert_eq!(mip(&vt), 2);
    let current = vt.registration_serial;
    assert!(current > serial);
    assert!(tick(&mut vt, 4, current, 1, &wanted)? <= 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while vt.io_stats().pending != 0 {
        assert!(Instant::now() < deadline);
        assert!(tick(&mut vt, 5, current, 1, &[])? <= 1);
        std::thread::yield_now();
    }
    assert_eq!(vt.io_stats().failed_tiles, 0);
    assert!(vt.pools[pool].resident.contains_key(&key));
    assert_eq!(mip(&vt), 0);
    assert_eq!(vt.stats.tiles_resident, 4);
    let atlas = &mut vt.pools[pool];
    assert_eq!(atlas.resident.values().filter(|p| p.pinned).count(), 1);
    assert_eq!(atlas.lru.len(), 3);
    // Exercise the exact path at capacity and the zero bound after cooling.
    let capacity = atlas.capacity;
    atlas.capacity = 4;
    assert!(atlas.update_residency(5) > 0.0);
    assert_eq!(atlas.update_residency(5 + encoding::TILE_GRACE + 1), 0.0);
    atlas.capacity = capacity;
    assert_eq!(atlas.update_residency(5 + encoding::TILE_GRACE + 2), 0.0);
    let direct = assets.insert_named(
        "vt/drop-live",
        TextureAsset::new("live", 1, 1, false, vec![128; 4]),
    );
    vt.resolve_or_upload(direct.id, &assets, usage)?;
    Ok(())
}

fn verify_direct_exhaustion(vt: &mut VirtualTextureSystem, assets: &AssetRegistry) -> Result<()> {
    use engine_rhi::ImageLayout;
    let id = assets
        .insert_named(
            "vt/small",
            TextureAsset::new("small", 1, 1, false, vec![255; 4]),
        )
        .id;
    let usage = TextureUsage::LinearData;
    let heap = vt.bindless.clone();
    let binding = RhiImageBinding::sampled(
        vt._placeholder_white.view,
        ImageLayout::ShaderReadOnlyOptimal,
    );
    let mut pressure = vec![binding; BindlessHeap::MAX_SAMPLED_IMAGES as usize - 6];
    heap.register_images(&mut pressure)?;
    let err = vt.resolve_or_upload(id, assets, usage).unwrap_err();
    assert!(
        err.to_string().contains("direct texture 'small'"),
        "{err:#}"
    );
    assert_eq!(
        vt.entries.len() - vt.free_vt_ids.len(),
        vt.len(),
        "failed direct texture leaked a logical ID"
    );
    assert!(vt.is_empty() && vt.pending_direct.is_empty());
    assert_eq!(vt.registration_serial, 0);
    for entry in &pressure {
        heap.retire_sampled_image(entry.sampled_slot, 0);
    }
    assert_eq!(heap.reclaim_completed(0), pressure.len());
    assert_eq!(vt.resolve_or_upload(id, assets, usage)?, 0);
    vt.unload_texture(id, usage, 0);
    assert_eq!(heap.reclaim_completed(0), 1);
    assert_eq!(vt.deletions.collect(0), 1);
    Ok(())
}

fn verify_runtime_svt_and_in_place_refresh(
    device: Arc<VulkanDevice>,
    heap: Arc<BindlessHeap>,
    staging: &mut StagingRingBuffer,
) -> Result<()> {
    let io = engine_jobs::io::IoPool::new(1, Default::default())?;
    let mut vt =
        VirtualTextureSystem::new(device, heap, Default::default(), Default::default(), &io)?;
    let id = AssetId::from_path("test/runtime");
    let usage = TextureUsage::LinearData;
    let slot = vt.register_runtime_texture(
        id,
        256,
        256,
        usage,
        false,
        Box::new(|req| Some(vec![0; req.format.svt_tile_bytes()])),
    )?;
    let mut budgets = PageBudgets {
        runtime_texture_uploads: 0,
        ..Default::default()
    };
    let tick = |vt: &mut VirtualTextureSystem, staging: &mut StagingRingBuffer, frame, budgets| {
        vt.tick_svt_feedback_and_uploads(
            TileFeedback {
                keys: &[],
                serial: vt.registration_serial,
                frame,
            },
            staging,
            frame,
            frame - 1,
            budgets,
        )
    };
    let (_, images) = tick(&mut vt, staging, 1, budgets)?;
    assert_eq!(images[0].regions.len(), 1);
    let root = vt.svt_page_table_cpu[4];
    assert_ne!(root, 0);
    assert_eq!(&vt.svt_page_table_cpu[..4], &[root; 4]);
    budgets.runtime_texture_uploads = 4;
    tick(&mut vt, staging, 2, budgets)?;
    let pages = vt.svt_page_table_cpu[..5].to_vec();
    assert!(pages[..4].iter().all(|&p| p != root));
    vt.invalidate_runtime_texture(id, usage);
    budgets.runtime_texture_uploads = 5;
    let (_, images) = tick(&mut vt, staging, 3, budgets)?;
    assert_eq!(images[0].regions.len(), 5);
    assert_eq!(&vt.svt_page_table_cpu[..5], &pages);
    vt.unload_texture(id, usage, 3);
    assert!(vt.entries[slot as usize].is_none());
    assert_eq!(vt.page_ranges.used(), 0);
    let retired = vt.registration_serial;
    let replacement = AssetId::from_path("test/new-owner");
    let next = vt.register_runtime_texture(
        replacement,
        8192,
        1,
        usage,
        false,
        Box::new(|req| Some(vec![0; req.format.svt_tile_bytes()])),
    )?;
    assert_eq!(next, slot);
    let wanted = [(pack_svt_tile_key(next, 0, 63, 0), 1)];
    vt.tick_svt_feedback_and_uploads(
        TileFeedback {
            keys: &wanted,
            serial: retired,
            frame: 4,
        },
        staging,
        4,
        3,
        budgets,
    )?;
    let pool = PoolKind::LinearUnorm as usize;
    assert!(!vt.pools[pool].resident.contains_key(&wanted[0].0));
    let resident = vt.svt_page_table_cpu[63];
    assert_ne!(resident, 0);
    vt.tick_svt_feedback_and_uploads(
        TileFeedback {
            keys: &wanted,
            serial: vt.registration_serial,
            frame: 5,
        },
        staging,
        5,
        4,
        budgets,
    )?;
    assert!(vt.pools[pool].resident.contains_key(&wanted[0].0));
    assert_ne!(vt.svt_page_table_cpu[63], resident);
    assert_ne!(vt.svt_page_table_cpu[63], vt.svt_page_table_cpu[31]);

    // Keep the first texture live, so both recycled ranges have nonzero offsets.
    let register = |vt: &mut VirtualTextureSystem, texture| {
        vt.register_runtime_texture(
            texture,
            8192,
            1,
            usage,
            false,
            Box::new(|req| Some(vec![0; req.format.svt_tile_bytes()])),
        )
    };
    let old = AssetId::from_path("test/before-ring-pressure");
    let recycled = register(&mut vt, old)?;
    tick(&mut vt, staging, 6, budgets)?;
    let desc = vt.entries[recycled as usize].as_ref().unwrap().desc;
    let base = desc.vt_page_base as usize;
    assert!(base > 0 && vt.svt_page_table_cpu[base] != 0);
    vt.unload_texture(old, usage, 6);
    let fresh = AssetId::from_path("test/after-ring-pressure");
    assert_eq!(register(&mut vt, fresh)?, recycled);
    let desc_bytes = size_of::<GpuVtDescriptor>() as u64;
    let mut tiny = StagingRingBuffer::new(vt.device.clone(), desc_bytes)?;
    let (copies, images) = tick(&mut vt, &mut tiny, 7, budgets)?;
    assert!(images.is_empty());
    assert_eq!(vt.svt_page_table_cpu[base], 0);
    assert!(copies.iter().any(|c| {
        c.dst_buffer == vt.vt_table_buf.handle
            && c.dst_offset == u64::from(recycled) * desc_bytes
            && c.size == desc_bytes
    }));
    let clear = copies
        .iter()
        .find(|c| c.dst_buffer == vt.svt_page_table_buf.handle)
        .expect("reused descriptor must not expose the previous owner's page table");
    assert_eq!(clear.dst_offset, base as u64 * 4);
    assert!(clear.size > tiny.capacity);
    assert_ne!(clear.src_buffer, tiny.buffer.handle);
    assert_eq!(vt.deletions.collect(6), 0);
    assert_eq!(vt.deletions.collect(7), 1);

    // Neither table fits. Both writes must share one live, non-overlapping spill.
    register(&mut vt, AssetId::from_path("test/both-tables-spill"))?;
    let mut full = StagingRingBuffer::new(vt.device.clone(), 16)?;
    let (both, images) = tick(&mut vt, &mut full, 8, budgets)?;
    assert!(images.is_empty());
    assert_eq!(both.len(), 2);
    assert_eq!(both[0].src_buffer, both[1].src_buffer);
    assert_ne!(both[0].src_buffer, full.buffer.handle);
    assert!(both[0].src_offset + both[0].size <= both[1].src_offset);
    assert!(both[1].src_offset.is_multiple_of(16));
    assert_eq!(vt.deletions.collect(7), 0);
    assert_eq!(vt.deletions.collect(8), 1);
    let (_, images) = tick(&mut vt, staging, 9, budgets)?;
    assert!(!images.is_empty());
    assert_ne!(vt.svt_page_table_cpu[base], 0);
    Ok(())
}

#[test]
fn svt_tile_key_covers_wide_and_tall_pages_and_reserves_zero() {
    assert_eq!(unpack_svt_tile_key(0), None);
    assert_eq!(unpack_svt_tile_key(u32::MAX), None);
    assert_eq!(pack_svt_tile_key(2048, 0, 0, 0), 0);
    assert_eq!(pack_svt_tile_key(0, 16, 0, 0), 0);
    assert_eq!(pack_svt_tile_key(0, 0, 128, 0), 0);
    assert_eq!(pack_svt_tile_key(0, 0, 0, 128), 0);
    for extent in [1, 128, 129, 4096, 4097, 8192, 16_384] {
        let mips = SvtMipDesc::pyramid(extent, extent).unwrap();
        assert!(
            mips.last().unwrap().first_tile_index
                < VirtualTextureSystem::SVT_PAGE_TABLE_CAPACITY as u32
        );
        for (level, m) in mips.iter().enumerate() {
            for y in 0..m.tiles_y {
                for x in 0..m.tiles_x {
                    let p = (2047, level as u32, x, y);
                    assert_eq!(
                        unpack_svt_tile_key(pack_svt_tile_key(p.0, p.1, x, y)),
                        Some(p)
                    );
                }
            }
        }
    }
    assert!(SvtMipDesc::pyramid(16385, 1).is_err());
    assert!(SvtMipDesc::pyramid(0, 128).is_err());
    for &(vt, mip, tx, ty) in &[
        (0u32, 0u32, 0u32, 0u32),
        (0, 0, 1, 0),
        (1, 3, 7, 15),
        (2047, 5, 31, 31),
        (1, 0, 32, 0),
        (0, 0, 0, 63),
        (2047, 7, 127, 127),
    ] {
        let k = pack_svt_tile_key(vt, mip, tx, ty);
        assert_ne!(
            k, 0,
            "tile key must never collide with empty hash sentinel 0"
        );
        assert_eq!(unpack_svt_tile_key(k), Some((vt, mip, tx, ty)));
    }
}
