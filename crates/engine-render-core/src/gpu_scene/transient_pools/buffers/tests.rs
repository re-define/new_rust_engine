use super::*;

impl TransientBufferPool {
    pub(in crate::gpu_scene) fn verify_repack_retry(
        device: &Arc<VulkanDevice>,
        deletions: &DeferredDeletionQueue,
    ) -> Result<()> {
        let mut pool = Self::default();
        let usage = BufferUsage::STORAGE_BUFFER;
        let mut graph = GpuSystemGraph::new();
        pool.prepare(device, deletions, 20, 1, false)?;
        pool.acquire(device, &mut graph, "First", 8192, usage)?;
        pool.acquire(device, &mut graph, "Second", 4096, usage)?;
        let interval = TransientInterval::new(0, 1, false);
        pool.observe(&ObservedPassLifetimes {
            buffer_intervals: HashMap::from([("First", interval), ("Second", interval)]),
            ..Default::default()
        });
        pool.prepare(device, deletions, 20, 1, false)?;
        let first = pool.packed["First"].0.handle;
        let second = pool.packed["Second"].0.handle;
        deletions.collect(20);
        assert_eq!(deletions.stats().pending, 0);

        let small = BufferReqKey {
            size: 4096,
            usage: pool.packed["Second"].0.usage,
        };
        let large = BufferReqKey {
            size: 65536,
            ..small
        };
        pool.mem_req_cache.insert(large, pool.mem_req_cache[&small]);
        let resize = |pool: &mut Self, size| {
            pool.acquire(device, &mut GpuSystemGraph::new(), "Second", size, usage)
        };
        resize(&mut pool, large.size)?;
        let err = pool.prepare(device, deletions, 21, 1, false).unwrap_err();
        assert!(err.to_string().contains("'Second' range"), "{err:#}");
        assert!(pool.packed.is_empty(), "partial buffer plan was published");
        assert_eq!(pool.cache.len(), 2);
        assert!(pool.packed_intervals.is_empty());
        assert!(pool.gantt.is_empty());
        resize(&mut pool, small.size)?;
        pool.prepare(device, deletions, 21, 1, false)?;
        assert_eq!(pool.packed["First"].0.handle, first);
        assert_eq!(pool.packed["Second"].0.handle, second);
        assert_eq!(pool.packed_intervals.len(), 2);
        deletions.collect(20);
        assert!(deletions.stats().pending > 0);
        deletions.collect(21);
        assert_eq!(deletions.stats().pending, 0);

        // With no observations for the new configuration, the pending retry
        // must drain the cached buffers and release the last heap.
        let old_heap = Arc::downgrade(&pool.heaps[0]);
        resize(&mut pool, large.size)?;
        assert!(pool.prepare(device, deletions, 22, 1, false).is_err());
        pool.prepare(device, deletions, 22, 2, false)?;
        assert!(pool.cache.is_empty());
        assert!(pool.heaps.is_empty());
        assert_eq!(pool.physical_bytes, 0);
        deletions.collect(21);
        assert!(old_heap.upgrade().is_some());
        deletions.collect(22);
        assert!(old_heap.upgrade().is_none());
        assert_eq!(deletions.stats().pending, 0);
        Ok(())
    }
}
