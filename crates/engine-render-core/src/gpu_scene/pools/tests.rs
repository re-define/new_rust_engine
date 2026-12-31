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
    verify_resize_preserves_last_good_viewport(&device, &deferred)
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
