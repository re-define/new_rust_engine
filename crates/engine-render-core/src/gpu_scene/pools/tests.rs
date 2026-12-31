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
    verify_feedback_publication(&device)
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
