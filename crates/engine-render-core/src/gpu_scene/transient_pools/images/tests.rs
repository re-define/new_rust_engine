use super::*;
use crate::rdg::transient::TransientExtent;

impl TransientTargetPool {
    pub(in crate::gpu_scene) fn verify_repack_retry(
        device: &Arc<VulkanDevice>,
        deletions: &DeferredDeletionQueue,
    ) -> Result<()> {
        let bindless = BindlessHeap::new(device.clone())?;
        let usage = ImageUsage::SAMPLED | ImageUsage::STORAGE;
        let format = Format::R16G16B16A16Sfloat;
        let mut first =
            TransientImageDesc::color_2d("Pyramid", TransientExtent::FullInput, format, usage, &[]);
        first.mip_levels = 3;
        first.per_mip_views = true;
        let second =
            TransientImageDesc::color_2d("Output", TransientExtent::Display, format, usage, &[]);
        let descs = [first, second];
        let plan = TransientLifetimePlan::default();
        let input = [256, 256];
        let display = [64, 64];
        let mut pool = Self::allocate(
            device,
            &bindless,
            input,
            display,
            &descs,
            Some(&plan),
            &mut Vec::new(),
        )?;
        let pyramid = pool.items[0].image.handle;
        let mip_slots = pool.items[0].mip_storage_slots.clone();
        let output = pool.items[1].image.handle;
        let next_sampled = pool.items[1].sampled_slot + 1;
        let next_storage = pool.items[1].storage_slot + 1;
        let repack = |pool: &mut Self, input_extent, display_extent| {
            pool.repack(TransientTargetRepack {
                device,
                bindless: &bindless,
                deletions,
                input_extent,
                display_extent,
                descs: &descs,
                plan: Some(&plan),
                retire_tl: 18,
            })
        };
        // Give the larger output the small output's real requirements. The
        // backend rejects the range before it reaches vkBindImageMemory.
        let small = ImageReqKey {
            extent: display,
            format,
            usage: usage | ImageUsage::TRANSFER_DST,
            mip_levels: 1,
        };
        let large = ImageReqKey {
            extent: [1024, 1024],
            ..small
        };
        pool.mem_req_cache.insert(large, pool.mem_req_cache[&small]);
        pool.observe(&ObservedPassLifetimes {
            image_intervals: HashMap::from([("Pyramid", TransientInterval::new(0, 1, false))]),
            ..Default::default()
        });
        assert!(pool.prepare_plan(&plan, 1));
        // First hit an in-flight cached image, then create fresh mip views.
        for extent in [input, [128, 128]] {
            let err = repack(&mut pool, extent, large.extent).unwrap_err();
            assert!(err.to_string().contains("'Output' range"), "{err:#}");
            assert_eq!(pool.items.len() + pool.cache.len(), 2, "lost a live image");
            assert_eq!(bindless.reclaim_completed(17), 0);
        }
        assert!(pool.prepare_plan(&plan, 2), "configuration lost the retry");
        repack(&mut pool, input, display)?;
        assert!(!pool.prepare_plan(&plan, 2));
        assert_eq!(pool.items[0].image.handle, pyramid);
        assert_eq!(pool.items[0].mip_storage_slots, mip_slots);
        assert_eq!(pool.items[1].image.handle, output);

        // A failed bind after heap growth must defer the previous heap and
        // its slots. No failed attempt may consume slots on the new heap.
        let old_heaps: Vec<_> = pool.heaps.iter().map(Arc::downgrade).collect();
        let larger_input = [512, 512];
        let err = repack(&mut pool, larger_input, large.extent).unwrap_err();
        assert!(err.to_string().contains("'Output' range"), "{err:#}");
        assert!(pool.items.is_empty());
        pool.mem_req_cache.remove(&large);
        assert!(pool.prepare_plan(&plan, 2));
        repack(&mut pool, larger_input, large.extent)?;
        assert_eq!(pool.items[0].mip_sampled_slots[0], next_sampled);
        assert_eq!(pool.items[0].mip_storage_slots[0], next_storage);
        deletions.collect(17);
        assert!(old_heaps.iter().all(|heap| heap.upgrade().is_some()));
        assert_eq!(bindless.reclaim_completed(17), 0);
        deletions.collect(18);
        assert!(old_heaps.iter().all(|heap| heap.upgrade().is_none()));
        assert_eq!(bindless.reclaim_completed(18), 8);
        pool.retire(&bindless, deletions, 19);
        deletions.collect(19);
        assert_eq!(bindless.reclaim_completed(19), 8);
        assert_eq!(deletions.stats().pending, 0);
        Ok(())
    }
}
