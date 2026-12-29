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
    Ok(())
}
