use super::*;

#[test]
fn retained_dag_and_skinned_mesh_buffers_live_until_their_last_submission() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let deferred = DeferredDeletionQueue::default();
    let live = || {
        device
            .memory_stats()
            .usage(MemoryClass::Geometry)
            .allocations
    };
    let baseline = live();
    let buffer = |name: &str| {
        GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Geometry,
            name,
            64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )
    };
    let mesh = |dag_asset_id, vertex_buf, index_buf, skin_buf| GpuMeshBuffers {
        touched: 1,
        revision: 1,
        vertex_buf,
        index_buf,
        skin_buf,
        index_type: IndexType::Uint32,
        index_count: 3,
        mesh_idx: 0,
        bvh_depth: 1,
        dag_asset_id,
        backface_cullable: false,
    };
    let paged = mesh(Some(3), None, None, None);
    assert_eq!(paged.retire_base_buffers(7, &deferred), Some(3));
    assert_eq!(deferred.stats().pending, 0);

    let writer = mesh(
        Some(4),
        Some(buffer("DagBaseV")?),
        Some(buffer("DagBaseI")?),
        None,
    );
    let skinned = mesh(
        None,
        Some(buffer("MeshV")?),
        Some(buffer("MeshI")?),
        Some(buffer("MeshSkin")?),
    );
    assert_eq!(writer.retire_base_buffers(7, &deferred), Some(4));
    assert_eq!(skinned.retire_base_buffers(8, &deferred), None);
    deferred.collect(6);
    assert_eq!(live(), baseline + 5);
    deferred.collect(7);
    assert_eq!(live(), baseline + 3);
    deferred.collect(8);
    assert_eq!(live(), baseline);
    verify_resize_preserves_last_good_viewport(&device, &deferred)?;
    verify_heap_repack_retry(&device, &deferred)?;
    verify_feedback_publication(&device)
}

fn verify_heap_repack_retry(
    device: &Arc<VulkanDevice>,
    deletions: &DeferredDeletionQueue,
) -> Result<()> {
    use crate::gpu_scene::transient_pools::{HeapReconcile, reconcile_heaps};
    use crate::rdg::transient::{IntervalPackSpec, TransientInterval, pack_transient_intervals};
    use engine_rhi_vulkan::TransientMemoryHeap;
    let original =
        TransientMemoryHeap::allocate_raw(device, "RetainedHeap", 4096, 256, u32::MAX, true)?;
    let original_id = original.allocation_id();
    let other =
        TransientMemoryHeap::allocate_raw(device, "SiblingHeap", 4096, 256, u32::MAX, true)?;
    assert_ne!(
        original_id,
        other.allocation_id(),
        "live heaps cannot share a placement cache key"
    );
    drop(other);
    let bit = (0..32)
        .map(|n| 1u32 << n)
        .find(|&bit| original.supports_binding(256, bit))
        .unwrap();
    let mut heaps = vec![original];
    let spec = IntervalPackSpec {
        size: 8192,
        alignment: 256,
        memory_type_bits: bit,
        interval: TransientInterval::new(0, 1, false),
    };
    let mut specs = [
        spec,
        IntervalPackSpec {
            memory_type_bits: !bit,
            ..spec
        },
    ];
    let ctx = || HeapReconcile {
        device,
        deletions,
        retire_tl: 17,
        linear: true,
        name_prefix: "RepackProbe",
    };
    let mut evicted = Vec::new();
    // Simulate a second memory requirement becoming unsatisfiable after
    // planning. Neither the first replacement nor its eviction may publish.
    let packed = pack_transient_intervals(&specs);
    specs[1].memory_type_bits = 0;
    assert!(reconcile_heaps(&mut heaps, &specs, &packed, ctx(), |id| evicted.push(id)).is_err());
    assert_eq!(heaps[0].allocation_id(), original_id);
    assert!(evicted.is_empty());
    assert_eq!(deletions.stats().pending, 0);
    let packed = pack_transient_intervals(&[spec]);
    for _ in 0..2 {
        reconcile_heaps(&mut heaps, &[spec], &packed, ctx(), |id| evicted.push(id))?;
    }
    assert_eq!(evicted, [original_id]);
    assert!(heaps[0].size_bytes >= spec.size);
    deletions.collect(16);
    assert_eq!(deletions.stats().pending, 1);
    deletions.collect(17);
    assert_eq!(deletions.stats().pending, 0);
    TransientBufferPool::verify_repack_retry(device, deletions)?;
    TransientTargetPool::verify_repack_retry(device, deletions)
}

fn verify_feedback_publication(device: &Arc<VulkanDevice>) -> Result<()> {
    let mut pool = InFlightSlotPool::new(DynamicFrameBuffers::new_pair(device)?);
    let fb = &mut pool.frame_bufs[0];
    fb.feedback_frame_id = Some(27);
    fb.feedback_readback_buf
        .write_mapped(0, &11u32.to_ne_bytes())?;
    fb.cluster_args_readback_buf
        .write_mapped(0, &29u32.to_ne_bytes())?;
    fb.geom_feedback_readback_buf
        .write_mapped(0, bytemuck::cast_slice(&[3u32, 0, 17, 4]))?;
    fb.geom_page_used_bits_readback_buf
        .write_mapped(0, &5u32.to_ne_bytes())?;
    let mut short = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "ShortFeedback",
        4,
        BufferUsage::TRANSFER_DST,
        MemoryLocation::GpuToCpu,
    )?;
    std::mem::swap(&mut fb.geom_page_used_bits_readback_buf, &mut short);
    pool.last_gpu_feedback.raw[0] = 77;
    let error = pool.receive_feedback(0).unwrap_err();
    let context = format!("{error:#}");
    assert!(
        context.contains("GeomPageUsedBits") && context.contains("27"),
        "{context}"
    );
    assert_eq!(pool.last_gpu_feedback.raw[0], 77);
    assert!(pool.last_geom_feedback_requests.is_empty());

    std::mem::swap(
        &mut pool.frame_bufs[0].geom_page_used_bits_readback_buf,
        &mut short,
    );
    assert_eq!(pool.receive_feedback(0)?, Some(27));
    assert_eq!(pool.last_gpu_feedback.raw[0], 11);
    assert_eq!(pool.last_cluster_args[0], 29);
    assert_eq!(pool.last_geom_feedback_requests, [(17, 4)]);
    assert_eq!(pool.geom_feedback_probe_failures, 3);
    assert_eq!(pool.last_geom_page_used_bits[0], 5);
    assert_eq!(pool.receive_feedback(1)?, None);
    assert_eq!(pool.last_gpu_feedback.raw[0], 0);
    assert_eq!(pool.last_cluster_args[0], 0);
    assert!(pool.last_geom_feedback_requests.is_empty());
    assert_eq!(pool.geom_feedback_probe_failures, 0);
    assert_eq!(pool.last_geom_page_used_bits[0], 0);
    Ok(())
}

fn verify_resize_preserves_last_good_viewport(
    device: &Arc<VulkanDevice>,
    deferred: &DeferredDeletionQueue,
) -> Result<()> {
    use crate::{RenderViewport, ViewportId};
    let heap = engine_rhi_vulkan::BindlessHeap::new(device.clone())?;
    let initial = [64, 64];
    let mut view = RenderViewport::new(ViewportId::PRIMARY, device, &heap, initial, None)?;
    view.reset_reconstruction = false;
    let old = view.targets.gbuf_normal.handle;
    let err = view
        .resize_native(device, &heap, deferred, [65536, 64], None, 10)
        .unwrap_err();
    assert!(err.to_string().contains("packed visibility"), "{err:#}");
    assert!(!view.resize_native(device, &heap, deferred, initial, None, 10)?);
    assert_eq!(view.targets.gbuf_normal.handle, old);
    assert_eq!(view.reconstruction.input, initial);
    assert_eq!(view.reconstruction.output, initial);
    assert!(!view.reset_reconstruction);
    assert_eq!(deferred.stats().pending, 0);

    // Leave only one storage slot for a whole replacement, and check that
    // neither an early persistent write nor a transient mip escaped the failure.
    let occupied = 4 + view
        .targets
        .transient
        .items
        .iter()
        .map(|item| item.mip_storage_slots.len().max(1))
        .sum::<usize>();
    // A complete second viewport fits, its SVT bindings do not. On failed
    // scene startup the host still owns this descriptor heap and can reuse it.
    let mut blocked = vec![
        engine_rhi::RhiImageBinding::sampled(
            view.targets.gbuf_normal.view,
            engine_rhi::ImageLayout::ShaderReadOnlyOptimal,
        );
        BindlessHeap::MAX_SAMPLED_IMAGES as usize - 2 * occupied
    ];
    heap.register_images(&mut blocked)?;
    let io = engine_jobs::io::IoPool::new(1, Default::default())?;
    let deletions = Arc::new(DeferredDeletionQueue::default());
    let failure = GpuSceneCache::new(crate::gpu_scene::GpuSceneInit {
        device: device.clone(),
        bindless: heap.clone(),
        deletions: deletions.clone(),
        reconstruction: crate::reconstruction::Reconstruction::native(initial),
        dag_dirs: Default::default(),
        io: &io,
        transient_plan: None,
        ray_backend: Default::default(),
    })
    .err()
    .expect("no room for the additional SVT bindings");
    assert!(
        format!("{failure:#}").contains("registering SVT pools"),
        "{failure:#}"
    );
    deletions.collect(0);
    assert_eq!(heap.reclaim_completed(0), 2 * occupied);
    for binding in &blocked {
        heap.retire_sampled_image(binding.sampled_slot, 0);
    }
    assert_eq!(heap.reclaim_completed(0), blocked.len());

    let mut pressure = vec![
        engine_rhi::RhiImageBinding::storage(view.targets.gbuf_normal.view);
        BindlessHeap::MAX_STORAGE_IMAGES as usize - occupied - 1
    ];
    heap.register_images(&mut pressure)?;
    for _ in 0..2 {
        let err = view
            .resize_native(device, &heap, deferred, [96, 48], None, 11)
            .unwrap_err();
        assert!(err.to_string().contains("bindless capacity"), "{err:#}");
        assert_eq!(view.targets.gbuf_normal.handle, old);
        assert_eq!(view.reconstruction.output, initial);
        assert!(!view.reset_reconstruction);
        assert_eq!(deferred.stats().pending, 0);
    }
    let mut last = [engine_rhi::RhiImageBinding::storage(
        view.targets.gbuf_normal.view,
    )];
    heap.register_images(&mut last)?;
    for binding in pressure.iter().chain(&last) {
        heap.retire_storage_image(binding.storage_slot, 0);
    }
    assert_eq!(heap.reclaim_completed(0), pressure.len() + 1);

    assert!(view.resize_native(device, &heap, deferred, [96, 48], None, 11)?);
    assert_eq!(view.reconstruction.output, [96, 48]);
    assert_ne!(view.targets.gbuf_normal.handle, old);
    assert!(view.reset_reconstruction);
    assert!(deferred.stats().pending > 0);
    deferred.collect(10);
    assert_eq!(heap.reclaim_completed(10), 0);
    deferred.collect(11);
    assert!(heap.reclaim_completed(11) > 0);
    view.retire(&heap, 12, deferred);
    deferred.collect(12);
    assert!(heap.reclaim_completed(12) > 0);
    assert_eq!(deferred.stats().pending, 0);
    Ok(())
}
