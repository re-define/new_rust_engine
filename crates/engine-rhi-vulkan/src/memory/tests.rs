use super::*;
use crate::TransientMemoryHeap;
use crate::convert::{vk_buffer, vk_image};
use crate::{
    BufferUsage, DeferredDeletionQueue, Format, GpuBuffer, GpuImage, ImageAspect, ImageUsage,
    TransientBuffer, TransientImage,
};

fn check_ledger(device: &VulkanDevice) -> GpuMemoryStats {
    let stats = device.memory_stats();
    let report = device.allocation_report().unwrap();
    assert_eq!(report.stats, stats);
    assert_eq!(
        stats.live.bytes + report.padding_bytes,
        report.occupied_bytes
    );
    assert_eq!(
        stats.block_capacity_bytes,
        report.occupied_bytes + report.unused_block_bytes
    );
    assert_eq!(
        stats.live.allocations as usize,
        report.blocks.iter().map(|b| b.chunks.len()).sum::<usize>()
    );
    let mut sum = MemoryUsage::default();
    for (index, class) in MemoryClass::ALL.into_iter().enumerate() {
        assert_eq!(class as usize, index);
        let usage = stats.usage(class);
        assert!(usage.device_local_bytes <= usage.bytes && usage.bytes <= usage.peak_bytes);
        sum.bytes += usage.bytes;
        sum.device_local_bytes += usage.device_local_bytes;
        sum.allocations += usage.allocations;
    }
    assert_eq!(stats.live.bytes, sum.bytes);
    assert_eq!(stats.live.device_local_bytes, sum.device_local_bytes);
    assert_eq!(stats.live.allocations, sum.allocations);
    stats
}

#[test]
fn shared_heaps_errors_alignment_and_retirement_match_physical_allocations() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let budget = device.memory_budget();
    assert!(budget.heap_bytes > 0);
    assert!(budget.driver_budget_bytes > 0 || budget.driver_usage_bytes == 0);
    assert_eq!(check_ledger(&device).live.bytes, 0);
    let buffer = GpuBuffer::new(
        device.clone(),
        MemoryClass::Upload,
        "mapped",
        4097,
        BufferUsage::TRANSFER_SRC,
        MemoryLocation::CpuToGpu,
    )?;
    let format = Format::R8G8B8A8Unorm;
    let usage = ImageUsage::SAMPLED | ImageUsage::STORAGE;
    let image = GpuImage::new_2d(
        device.clone(),
        engine_rhi::RhiImageDesc {
            name: "texture",
            width: 64,
            height: 64,
            format,
            usage,
            aspect: ImageAspect::COLOR,
            mip_levels: 1,
            memory_class: MemoryClass::Texture as u8,
        },
    )?;
    let a = TransientImage::color_2d(&device, "alias a", [64, 64], format, usage, 1)?;
    let b = TransientImage::color_2d(&device, "alias b", [64, 64], format, usage, 1)?;
    let heap = TransientMemoryHeap::allocate_raw(
        &device,
        "shared",
        a.range().end.max(b.range().end),
        a.alignment_bytes().max(b.alignment_bytes()),
        a.memory_type_bits() & b.memory_type_bits(),
        false,
    )?;
    let selected = device.memory.transient_type_bit(heap.memory_type_bits);
    assert!(heap.supports_binding(a.alignment_bytes(), selected));
    assert!(!heap.supports_binding(a.alignment_bytes(), !selected));
    // Reject impossible placements before calling the driver or charging another heap.
    let overflow = TransientImage::color_2d(&device, "image overflow", [64, 64], format, usage, 1)?
        .at_offset(u64::MAX);
    assert!(overflow.range().is_empty());
    assert!(overflow.bind_into_heap(heap.clone()).is_err());
    let overflow =
        TransientBuffer::new(&device, "buffer overflow", 64, BufferUsage::STORAGE_BUFFER)?
            .at_offset(u64::MAX);
    assert!(overflow.range().is_empty());
    assert!(overflow.bind_into_heap(heap.clone()).is_err());
    let a = a.bind_into_heap(Arc::clone(&heap))?;
    let b = b.bind_into_heap(Arc::clone(&heap))?;
    assert_eq!(image.memory_class(), MemoryClass::Texture);
    assert!(image.transient_heap().is_none());
    assert_eq!(buffer.memory_class(), MemoryClass::Upload);
    assert_eq!(b.memory_class(), MemoryClass::Transient);
    assert!(std::ptr::eq(b.transient_heap().unwrap(), &*heap));
    let full = check_ledger(&device);
    assert_eq!(full.live.allocations, 3);
    assert_eq!(full.usage(MemoryClass::Transient).allocations, 1);
    let buffer_req = unsafe {
        device
            .device
            .get_buffer_memory_requirements(vk_buffer(buffer.handle))
    };
    let image_req = unsafe {
        device
            .device
            .get_image_memory_requirements(vk_image(image.handle))
    };
    assert_eq!(full.usage(MemoryClass::Upload).bytes, buffer_req.size);
    assert_eq!(full.usage(MemoryClass::Texture).bytes, image_req.size);
    assert_eq!(full.usage(MemoryClass::Transient).bytes, heap.size_bytes);
    drop((heap, a));
    assert_eq!(check_ledger(&device), full);
    let queue = DeferredDeletionQueue::default();
    queue.push(7, b);
    queue.push(5, (image, buffer));
    assert_eq!(queue.stats().pending, 2);
    assert_eq!(queue.collect(4), 0);
    assert_eq!(check_ledger(&device), full);
    assert_eq!(queue.collect(6), 1);
    assert_eq!(queue.stats().pending, 1);
    let partial = check_ledger(&device);
    assert_eq!(partial.live.bytes, full.usage(MemoryClass::Transient).bytes);
    assert_eq!(queue.collect(7), 1);
    assert_eq!(queue.stats().pending, 0);
    assert_eq!(queue.stats().drained_total, 2);
    let empty = check_ledger(&device);
    assert_eq!(empty.live.peak_bytes, full.live.bytes);
    assert_eq!(empty.peak_device_local_bytes, full.live.device_local_bytes);
    assert_eq!(empty.live.bytes, 0);
    assert_eq!(empty.allocations_total, 3);
    assert_eq!(empty.allocated_bytes_total, full.live.bytes);
    assert_eq!(empty.release_failures, 0);

    // Failed allocations must record the failure without charging live usage.
    let bad_req = vk::MemoryRequirements {
        size: 4096,
        alignment: 256,
        memory_type_bits: 0,
    };
    let error = device
        .allocate(
            MemoryClass::Compute,
            "unsupported",
            bad_req,
            MemoryLocation::GpuOnly,
            true,
        )
        .err()
        .expect("no compatible memory type");
    assert!(error.to_string().contains("unsupported"));
    let after_err = check_ledger(&device);
    assert_eq!(after_err.allocation_failures, 1);
    assert_eq!(after_err.live.bytes, 0);
    assert_eq!(after_err.live.allocations, 0);

    // Alignment gaps are tracked as padding, not resource bytes, and overlaps fail reconciliation.
    let req = |alignment| vk::MemoryRequirements {
        size: 7,
        alignment,
        memory_type_bits: u32::MAX,
    };
    let allocate = |name, align| {
        device.allocate(
            MemoryClass::Geometry,
            name,
            req(align),
            MemoryLocation::GpuOnly,
            true,
        )
    };
    let first = allocate("a", 1)?;
    let second = allocate("b", 4096)?;
    let report = device.allocation_report()?;
    assert_eq!(report.stats.live.bytes, 14);
    assert_eq!(report.padding_bytes, 4096 - 7);
    let block = report.blocks.iter().find(|b| b.chunks.len() == 2).unwrap();
    assert_eq!(block.chunks[0].name, "a");
    assert_eq!(block.chunks[1].name, "b");
    assert_eq!(block.chunks[1].offset, 7);
    assert_eq!(block.chunks[1].occupied_bytes, 4096);
    let mut malformed = device
        .memory
        .state
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .allocator
        .generate_report();
    for chunk in &mut malformed.allocations {
        chunk.offset = 0;
    }
    let err = GpuAllocationReport::from_snapshot(report.stats, malformed).unwrap_err();
    assert!(err.to_string().contains("overlapping"));
    drop(first);
    assert_eq!(device.allocation_report()?.padding_bytes, 4096 - 7);
    drop(second);
    let final_report = device.allocation_report()?;
    assert_eq!(final_report.padding_bytes, 0);
    assert_eq!(final_report.stats.live.allocations, 0);
    let misplaced = TransientImage::color_2d(&device, "optimal", [64, 64], format, usage, 1)?;
    let linear = TransientMemoryHeap::allocate_raw(
        &device,
        "linear",
        misplaced.size_bytes(),
        misplaced.alignment_bytes(),
        misplaced.memory_type_bits(),
        true,
    )?;
    assert!(misplaced.bind_into_heap(linear).is_err());
    assert_eq!(check_ledger(&device).live.allocations, 0);
    let invalid = !device.memory.device_local_types;
    let before = check_ledger(&device);
    let rejected =
        TransientMemoryHeap::allocate_raw(&device, "nonlocal", 4096, 256, invalid, false);
    assert!(
        rejected
            .err()
            .expect("no device-local memory")
            .to_string()
            .contains("nonlocal")
    );
    assert_eq!(check_ledger(&device).live, before.live);
    Ok(())
}

#[test]
fn device_budget_ignores_host_heaps_and_incomplete_driver_data() {
    let local = vk::MemoryHeapFlags::DEVICE_LOCAL;
    let heaps = [
        vk::MemoryHeap::default().size(100).flags(local),
        vk::MemoryHeap::default().size(1000),
        vk::MemoryHeap::default().size(50).flags(local),
    ];
    let fallback = DeviceMemoryBudget {
        heap_bytes: 150,
        ..Default::default()
    };
    assert_eq!(from_heaps(&heaps, None), fallback);
    let mut report = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    report.heap_usage[..3].copy_from_slice(&[80, 900, 20]);
    report.heap_budget[..3].copy_from_slice(&[90, 950, 0]);
    assert_eq!(from_heaps(&heaps, Some(&report)), fallback);
    report.heap_budget[2] = 45;
    assert_eq!(
        from_heaps(&heaps, Some(&report)),
        DeviceMemoryBudget {
            heap_bytes: 150,
            driver_usage_bytes: 100,
            driver_budget_bytes: 135,
        }
    );
}

#[test]
fn retired_destructors_can_schedule_another_retirement() {
    struct FollowUp(std::sync::Weak<DeferredDeletionQueue>);
    impl Drop for FollowUp {
        fn drop(&mut self) {
            self.0.upgrade().unwrap().push(9, ());
        }
    }
    let queue = Arc::new(DeferredDeletionQueue::default());
    queue.push(7, FollowUp(Arc::downgrade(&queue)));
    assert_eq!(queue.collect(7), 1);
    assert_eq!(queue.stats().pending, 1);
    assert_eq!(queue.collect(8), 0);
    assert_eq!(queue.collect(9), 1);
    assert_eq!(queue.stats().drained_total, 2);
}
