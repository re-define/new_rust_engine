use super::*;
use crate::commands::{
    BarrierPlan, CompiledPassSubmit, DynamicAttachmentDesc, DynamicRenderingPassDesc,
    ImageBarrierDesc, RhiQueueKind, RhiSubmitBatch, SecondaryRecorder, WorkerCommandPools,
};
use crate::resources::{GpuBuffer, GpuImage, StagingRingBuffer};
use crate::{
    AccessFlags, BufferUsage, ClearValue, Extent2D, Extent3D, Format, ImageAspect, ImageLayout,
    ImageUsage, LoadOp, MemoryClass, MemoryLocation, Offset2D, Rect2D, StageFlags, StoreOp,
};

// Keep the backstop outside the real reply wait. A regression must fail this
// test without leaving the suite blocked on a sender held by an unread message.
fn checked_reply<T: Send + 'static>(
    replies: replies::Replies,
    reply: crossbeam_channel::Receiver<T>,
) -> Result<T> {
    let (done, result) = bounded(1);
    let waiter = thread::spawn(move || {
        assert!(done.send(replies.wait(reply, "test request")).is_ok());
    });
    let response = result
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("RHI reply wait did not finish after worker exit");
    waiter.join().expect("RHI reply waiter panicked");
    response
}

#[test]
fn rhi_reply_flush_queued_behind_failed_frame_returns_the_first_failure() {
    let (replies, mut worker) = replies::channel();
    let (tx, rx) = bounded(1);
    let (done, reply) = bounded(1);
    tx.send(RhiMsg::Flush { done }).unwrap();
    worker.fail("frame 9: surface lost".into());
    drop(rx);
    worker.fail("cleanup failed".into());
    // Keep the queue producer alive, as RhiThread::flush does in production.
    let error = checked_reply(replies, reply).unwrap_err();
    assert!(error.to_string().contains("frame 9: surface lost"));
    drop(tx);
}

#[test]
fn rhi_reply_sync_failure_rejects_retries_before_returning_the_vulkan_error() -> Result<()> {
    let (replies, mut worker) = replies::channel();
    let (done, reply) = bounded::<Result<RhiStats>>(1);
    worker.fail_with_reply("frame 9: surface lost".into(), || {
        // Observe the enqueue health check at publication, without a scheduler race.
        let retry = replies.check_failure().unwrap_err();
        assert!(retry.to_string().contains("frame 9: surface lost"));
        done.send(Err(vk::Result::ERROR_SURFACE_LOST_KHR.into()))
            .unwrap();
    });
    let error = checked_reply(replies, reply)?.unwrap_err();
    assert_eq!(
        error.downcast_ref::<vk::Result>(),
        Some(&vk::Result::ERROR_SURFACE_LOST_KHR)
    );
    Ok(())
}

#[test]
fn rhi_reply_panic_wakes_waiter_even_when_the_reply_sender_survives() {
    let (replies, worker) = replies::channel();
    let (held, reply) = bounded::<Result<RhiStats>>(1);
    let thread = thread::spawn(move || {
        let _worker = worker;
        panic!("simulated RHI worker panic");
    });
    assert!(thread.join().is_err());
    let error = checked_reply(replies, reply).unwrap_err();
    assert!(error.to_string().contains("panicked"));
    drop(held);
}

#[test]
fn rhi_reply_swapchain_handoff_wins_over_normal_worker_exit() -> Result<()> {
    let (replies, worker) = replies::channel();
    let (done, reply) = bounded::<Option<VulkanSwapchain>>(1);
    done.send(None).unwrap();
    drop(done);
    drop(worker);
    assert!(checked_reply(replies, reply)?.is_none());
    Ok(())
}

#[test]
fn rhi_reply_missing_on_clean_disconnect_is_an_error() {
    let (replies, worker) = replies::channel();
    let (held, reply) = bounded::<()>(1);
    drop(worker);
    let error = checked_reply(replies, reply).unwrap_err();
    assert!(error.to_string().contains("stopped before replying"));
    drop(held);
}

#[test]
fn staging_reclaims_only_submitted_ranges_and_aligns_physical_wraps() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let mut ring = StagingRingBuffer::new(device, 130)?;
    ring.allocate_and_write(&[1; 32], 16)?.unwrap();
    ring.mark_submitted(1);
    ring.allocate_and_write(&[2; 32], 16)?.unwrap();
    ring.mark_submitted(1);
    ring.allocate_and_write(&[3; 48], 16)?.unwrap();
    ring.mark_submitted(2);
    ring.reclaim(1);
    assert_eq!(ring.available_bytes(), 82);
    assert!(ring.allocate_and_write(&[4; 65], 16)?.is_none());
    assert_eq!(ring.allocate_and_write(&[4; 32], 16)?.unwrap().offset, 0);
    assert_eq!(ring.allocate_and_write(&[5; 32], 32)?.unwrap().offset, 32);
    assert_eq!(ring.available_bytes(), 0);
    assert_eq!(&ring.buffer.read_mapped()?[64..112], &[3; 48]);
    ring.mark_submitted(3);
    ring.reclaim(3);
    assert_eq!(ring.allocate_and_write(&[6; 130], 16)?.unwrap().offset, 0);
    assert_eq!(ring.available_bytes(), 0);
    Ok(())
}

#[test]
fn vulkan_m1_secondary_cmdbuf_and_transfer_on_rhi_thread() {
    let device = VulkanDevice::new(false).expect("create Vulkan 1.3 device");
    let bindless = BindlessHeap::new(Arc::clone(&device)).expect("create bindless heap");
    let deletions = Arc::new(DeferredDeletionQueue::default());
    let pools = WorkerCommandPools::new(Arc::clone(&device), 4, device.queues.graphics)
        .expect("create worker command pools");
    let rhi = RhiThread::spawn(
        Arc::clone(&device),
        Arc::clone(&bindless),
        Arc::clone(&deletions),
        None,
    )
    .expect("spawn RHI thread");

    // Test Dedicated Transfer Queue via StagingRingBuffer
    let mut staging = StagingRingBuffer::new(Arc::clone(&device), 65536).unwrap();
    let dst_buf = GpuBuffer::new(
        Arc::clone(&device),
        MemoryClass::Compute,
        "test-vpage-dst",
        65536,
        BufferUsage::TRANSFER_DST | BufferUsage::STORAGE_BUFFER,
        MemoryLocation::GpuOnly,
    )
    .unwrap();
    let page = vec![0xABu8; 65536];
    // Require a second copy on a full ring. The spill source must remain
    // readable until the graphics submission retires the transfer.
    let spill_dst = GpuBuffer::new(
        Arc::clone(&device),
        MemoryClass::Readback,
        "test-spill-dst",
        16,
        BufferUsage::TRANSFER_DST,
        MemoryLocation::GpuToCpu,
    )
    .unwrap();
    let mut transfer_copies = Vec::new();
    staging
        .stage_required(dst_buf.handle, &page, 1, &deletions, &mut transfer_copies)
        .unwrap();
    staging
        .stage_required(
            spill_dst.handle,
            &[0x5a; 16],
            1,
            &deletions,
            &mut transfer_copies,
        )
        .unwrap();
    assert_eq!(transfer_copies[0].src_buffer, staging.buffer.handle);
    assert_ne!(transfer_copies[1].src_buffer, staging.buffer.handle);
    assert_eq!(deletions.collect(0), 0);
    assert_eq!(deletions.stats().pending, 1);

    // Test Dynamic Rendering + Worker Secondary Command Buffer + CopyImageToBuffer readback
    let img = GpuImage::new_2d(
        Arc::clone(&device),
        MemoryClass::Target,
        "m1-offscreen",
        64,
        64,
        Format::R8G8B8A8Unorm,
        ImageUsage::COLOR_ATTACHMENT | ImageUsage::TRANSFER_SRC,
        ImageAspect::COLOR,
        1,
    )
    .unwrap();
    let readback = GpuBuffer::new(
        Arc::clone(&device),
        MemoryClass::Readback,
        "m1-readback",
        64 * 64 * 4,
        BufferUsage::TRANSFER_DST,
        MemoryLocation::GpuToCpu,
    )
    .unwrap();

    pools.reset_frame_slot(0).unwrap();
    let sec_cmd = pools.acquire_secondary(1, 0).unwrap();
    let rec = SecondaryRecorder::begin_dynamic_rendering(
        &device,
        &bindless,
        sec_cmd,
        &[Format::R8G8B8A8Unorm],
        Format::Undefined,
        Extent2D {
            width: 64,
            height: 64,
        },
    )
    .unwrap();
    let finished_sec = rec.finish().unwrap();

    let packet = RhiFramePacket {
        resources: None,
        frame_index: 1,
        transfer_copies,
        image_copies: vec![],
        batches: vec![RhiSubmitBatch {
            queue: RhiQueueKind::Graphics,
            passes: vec![
                CompiledPassSubmit::GraphicsSecondary {
                    name: "clear_and_secondary".into(),
                    barriers: BarrierPlan {
                        memory_barriers: vec![],
                        image_barriers: vec![ImageBarrierDesc::full_range(
                            img.handle,
                            ImageAspect::COLOR,
                            StageFlags::TOP_OF_PIPE,
                            AccessFlags::NONE,
                            StageFlags::COLOR_ATTACHMENT_OUTPUT,
                            AccessFlags::COLOR_ATTACHMENT_WRITE,
                            ImageLayout::Undefined,
                            ImageLayout::ColorAttachmentOptimal,
                        )],
                        buffer_barriers: vec![],
                    },
                    rendering: DynamicRenderingPassDesc {
                        render_area: Rect2D {
                            offset: Offset2D { x: 0, y: 0 },
                            extent: Extent2D {
                                width: 64,
                                height: 64,
                            },
                        },
                        color_attachments: vec![DynamicAttachmentDesc {
                            view: img.view,
                            layout: ImageLayout::ColorAttachmentOptimal,
                            load_op: LoadOp::Clear,
                            store_op: StoreOp::Store,
                            clear_value: ClearValue::color_f32([0.25, 0.5, 0.75, 1.0]),
                        }],
                        depth_attachment: None,
                    },
                    secondary_cmds: vec![finished_sec],
                },
                CompiledPassSubmit::CopyImageToBuffer {
                    name: "readback",
                    barriers: BarrierPlan {
                        memory_barriers: vec![],
                        image_barriers: vec![ImageBarrierDesc::full_range(
                            img.handle,
                            ImageAspect::COLOR,
                            StageFlags::COLOR_ATTACHMENT_OUTPUT,
                            AccessFlags::COLOR_ATTACHMENT_WRITE,
                            StageFlags::COPY,
                            AccessFlags::TRANSFER_READ,
                            ImageLayout::ColorAttachmentOptimal,
                            ImageLayout::TransferSrcOptimal,
                        )],
                        buffer_barriers: vec![],
                    },
                    src_image: img.handle,
                    src_layout: ImageLayout::TransferSrcOptimal,
                    dst_buffer: readback.handle,
                    extent: Extent3D {
                        width: 64,
                        height: 64,
                        depth: 1,
                    },
                },
            ],
            wait_batches: vec![],
            needs_signal: false,
            used_split_events: 0,
        }],
        present_blit_src: None,
    };

    rhi.gpu_profiler.set_interval(1);
    let stats = rhi.submit_and_wait(packet).expect("submit frame");
    let frame = rhi.gpu_profiler.latest().expect("sync GPU profile");
    let [dma, gfx] = &frame.batches[..] else {
        panic!("expected DMA and graphics")
    };
    assert_eq!(dma.family, device.queues.transfer);
    assert_eq!(dma.passes[0].name, "UploadBuffers");
    assert_eq!(gfx.family, device.queues.graphics);
    assert_eq!(gfx.passes.len(), 2);
    assert_eq!(gfx.passes[0].name, "clear_and_secondary");
    if gfx.valid_bits > 0 {
        assert!(
            gfx.passes
                .iter()
                .all(|p| p.gpu_ms.is_some_and(|ms| ms >= 0.0))
        );
    }
    assert_eq!(stats.secondary_cmdbufs_executed, 1);
    assert_eq!(stats.transfer_copies_executed, 2);
    assert_eq!(spill_dst.read_mapped().unwrap(), &[0x5a; 16]);
    let px = readback.read_mapped().unwrap();
    // [0.25, 0.5, 0.75, 1.0] -> approx [64, 128, 191, 255]
    assert!((px[0] as i32 - 64).abs() <= 2);
    assert!((px[1] as i32 - 128).abs() <= 2);
    assert!((px[2] as i32 - 191).abs() <= 2);
    assert_eq!(px[3], 255);
}

#[test]
fn vulkan_pipelined_async_frames_in_flight() {
    let device = VulkanDevice::new(false).expect("create Vulkan 1.3 device");
    let bindless = BindlessHeap::new(Arc::clone(&device)).expect("create bindless heap");
    let deletions = Arc::new(DeferredDeletionQueue::default());
    let rhi = RhiThread::spawn(Arc::clone(&device), Arc::clone(&bindless), deletions, None)
        .expect("spawn RHI thread");

    let mut last_tl = 0u64;
    rhi.gpu_profiler.set_interval(2);
    for f in 1..=10u64 {
        let pkt = RhiFramePacket {
            resources: None,
            frame_index: f,
            transfer_copies: vec![],
            image_copies: vec![],
            batches: (0..12)
                .map(|_| RhiSubmitBatch {
                    queue: RhiQueueKind::Graphics,
                    passes: (0..f * 8)
                        .map(|_| CompiledPassSubmit::BarrierOnly {
                            name: "timed",
                            barriers: BarrierPlan::default(),
                        })
                        .collect(),
                    wait_batches: vec![],
                    needs_signal: false,
                    used_split_events: 0,
                })
                .collect(),
            present_blit_src: None,
        };
        let tl = rhi.submit_async(pkt).expect("async submit pipelined frame");
        // Immediate uploads can finish while the preceding frame packet
        // is still in the RHI channel. They must not retire that packet.
        device.immediate_submit(|_| {}).unwrap();
        device.immediate_transfer_submit(|_| {}).unwrap();
        assert_eq!(tl, last_tl + 1);
        assert!(device.completed_graphics_timeline().unwrap() <= tl);
        last_tl = tl;
    }
    rhi.flush().expect("flush all pipelined frames");
    assert!(device.completed_graphics_timeline().unwrap() >= last_tl);
    assert_eq!(rhi.latest_stats().total_frames_submitted, 10);
    assert_eq!(rhi.latest_stats().frame_index, 10);
    let frames = rhi.gpu_profiler.drain();
    assert_eq!(
        frames.iter().map(|f| f.frame_index).collect::<Vec<_>>(),
        [2, 4, 6, 8, 10]
    );
    for frame in frames {
        assert_eq!(frame.batches.len(), 12);
        let batch = &frame.batches[0];
        assert_eq!(batch.passes.len(), frame.frame_index as usize * 8);
        if batch.valid_bits > 0 {
            assert!(batch.duration_ms().is_some());
        }
    }
    rhi.flush().unwrap();
    assert!(rhi.gpu_profiler.drain().is_empty());
}
