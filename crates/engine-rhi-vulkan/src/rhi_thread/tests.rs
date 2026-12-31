use super::*;
use crate::commands::{SecondaryRecorder, WorkerCommandPools};
use crate::resources::{GpuBuffer, GpuImage, StagingRingBuffer};
use crate::{
    AccessFlags, BarrierPlan, BufferUsage, ClearValue, CompiledPassSubmit, DynamicAttachmentDesc,
    DynamicRenderingPassDesc, Extent2D, Extent3D, Format, ImageAspect, ImageBarrierDesc,
    ImageLayout, ImageUsage, LoadOp, MemoryClass, MemoryLocation, Offset2D, Rect2D, RhiQueueKind,
    RhiSubmitBatch, StageFlags, StoreOp,
};

#[test]
fn uploads_and_frame_waits_follow_the_first_physical_graphics_batch() {
    use RhiQueueKind::{AsyncCompute, Graphics, Transfer};
    let batches = [Transfer, AsyncCompute, Graphics].map(|queue| RhiSubmitBatch {
        queue,
        passes: vec![],
        wait_batches: vec![],
        needs_signal: false,
        used_split_events: 0,
    });
    for (compute, transfer, expected) in [(1, 2, 2), (0, 2, 1), (1, 0, 0), (0, 0, 0)] {
        let queues = crate::QueueFamilyIndices {
            graphics: 0,
            compute,
            transfer,
            has_dedicated_compute: compute != 0,
            has_dedicated_transfer: transfer != 0,
        };
        assert_eq!(
            batch::BatchQueue::first_graphics_batch(&batches, &queues),
            expected,
            "{queues:?}"
        );
    }
}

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

fn exercise_bindless_pressure(heap: &BindlessHeap, img: &GpuImage) -> Result<()> {
    use engine_rhi::RhiImageBinding;
    let ro = ImageLayout::ShaderReadOnlyOptimal;
    let storage = RhiImageBinding::storage(img.view);
    let pair = RhiImageBinding::paired(img.view, ro);
    let mut occupied = vec![storage; BindlessHeap::MAX_STORAGE_IMAGES as usize - 1];
    heap.register_images(&mut occupied)?;
    let mut batch = [pair, storage];
    let full = heap.register_images(&mut batch).unwrap_err();
    assert!(full.to_string().contains("bindless capacity"), "{full:#}");
    assert!(
        batch
            .iter()
            .all(|b| b.sampled_slot == u32::MAX && b.storage_slot == u32::MAX)
    );

    // The failed pair consumed neither kind. Every remaining sampled slot
    // plus the last storage slot must still fit together.
    let mut remaining =
        vec![RhiImageBinding::sampled(img.view, ro); BindlessHeap::MAX_SAMPLED_IMAGES as usize];
    remaining[0] = pair;
    heap.register_images(&mut remaining)?;
    assert!(heap.register_images(&mut remaining[..1]).is_err());
    let retired = remaining[0];
    heap.retire_sampled_image(retired.sampled_slot, u64::MAX);
    heap.retire_storage_image(retired.storage_slot, u64::MAX);
    assert!(heap.register_images(&mut batch[..1]).is_err());
    assert_eq!(heap.reclaim_completed(u64::MAX - 1), 0);
    assert_eq!(heap.reclaim_completed(u64::MAX), 2);
    heap.register_images(&mut batch[..1])?;
    assert_eq!(batch[0].sampled_slot, retired.sampled_slot);
    assert_eq!(batch[0].storage_slot, retired.storage_slot);

    remaining[0] = batch[0];
    for binding in remaining {
        heap.retire_sampled_image(binding.sampled_slot, 0);
    }
    for binding in occupied.into_iter().chain([batch[0]]) {
        heap.retire_storage_image(binding.storage_slot, 0);
    }
    let capacity = BindlessHeap::MAX_SAMPLED_IMAGES + BindlessHeap::MAX_STORAGE_IMAGES;
    assert_eq!(heap.reclaim_completed(0), capacity as usize);
    Ok(())
}

#[test]
fn vulkan_staging_secondary_transfer_and_pipelined_rhi_thread() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let bindless = BindlessHeap::new(Arc::clone(&device))?;

    // Phase 1: Staging ring physical wrapping & timeline reclamation.
    {
        let mut ring = StagingRingBuffer::new(Arc::clone(&device), 130)?;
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
    }

    // Phase 2: Dedicated Transfer queue + spill staging + worker secondary CB + readback.
    {
        let deletions = Arc::new(DeferredDeletionQueue::default());
        let oversized = WorkerCommandPools::new(device.clone(), usize::MAX, device.queues.graphics);
        assert!(oversized.is_err());
        let pools = WorkerCommandPools::new(Arc::clone(&device), 4, device.queues.graphics)?;
        assert!(pools.acquire_secondary(4, 0).is_err());
        // Cross two overflow allocations. Resetting slot zero cannot rewind slot one.
        let acquire = |slot| {
            (0..13)
                .map(|_| pools.acquire_secondary(1, slot))
                .collect::<Result<Vec<_>>>()
        };
        let first = acquire(0)?;
        let second = acquire(1)?;
        let live: std::collections::HashSet<_> = first.iter().chain(&second).copied().collect();
        assert_eq!(live.len(), first.len() + second.len());
        pools.reset_frame_slot(0)?;
        assert_eq!(acquire(0)?, first);
        assert!(!live.contains(&pools.acquire_secondary(1, 1)?));
        pools.reset_frame_slot(1)?;
        assert_eq!(acquire(1)?, second);
        let rhi = RhiThread::spawn(
            Arc::clone(&device),
            Arc::clone(&bindless),
            Arc::clone(&deletions),
            None,
        )?;
        let mut staging = StagingRingBuffer::new(Arc::clone(&device), 65536)?;
        let dst_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Compute,
            "test-vpage-dst",
            65536,
            BufferUsage::TRANSFER_DST | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let page = vec![0xABu8; 65536];
        let spill_dst = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Readback,
            "test-spill-dst",
            16,
            BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuToCpu,
        )?;
        let mut transfer_copies = Vec::new();
        staging.stage_required(dst_buf.handle, &page, 1, &deletions, &mut transfer_copies)?;
        staging.stage_required(
            spill_dst.handle,
            &[0x5a; 16],
            1,
            &deletions,
            &mut transfer_copies,
        )?;
        assert_eq!(transfer_copies[0].src_buffer, staging.buffer.handle);
        assert_ne!(transfer_copies[1].src_buffer, staging.buffer.handle);
        assert_eq!(deletions.collect(0), 0);
        assert_eq!(deletions.stats().pending, 1);

        let img = GpuImage::new_2d(
            Arc::clone(&device),
            engine_rhi::RhiImageDesc {
                name: "m1-offscreen",
                width: 64,
                height: 64,
                format: Format::R8G8B8A8Unorm,
                usage: ImageUsage::COLOR_ATTACHMENT
                    | ImageUsage::TRANSFER_SRC
                    | ImageUsage::SAMPLED
                    | ImageUsage::STORAGE,
                aspect: ImageAspect::COLOR,
                mip_levels: 1,
                memory_class: MemoryClass::Target as u8,
            },
        )?;
        let readback = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Readback,
            "m1-readback",
            64 * 64 * 4,
            BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuToCpu,
        )?;

        pools.reset_frame_slot(0)?;
        let sec_cmd = pools.acquire_secondary(1, 0)?;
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
        )?;
        let finished_sec = rec.finish()?;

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
                                (
                                    StageFlags::TOP_OF_PIPE,
                                    AccessFlags::NONE,
                                    ImageLayout::Undefined,
                                ),
                                (
                                    StageFlags::COLOR_ATTACHMENT_OUTPUT,
                                    AccessFlags::COLOR_ATTACHMENT_WRITE,
                                    ImageLayout::ColorAttachmentOptimal,
                                ),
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
                                (
                                    StageFlags::COLOR_ATTACHMENT_OUTPUT,
                                    AccessFlags::COLOR_ATTACHMENT_WRITE,
                                    ImageLayout::ColorAttachmentOptimal,
                                ),
                                (
                                    StageFlags::COPY,
                                    AccessFlags::TRANSFER_READ,
                                    ImageLayout::TransferSrcOptimal,
                                ),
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
        let stats = rhi.submit_and_wait(packet)?;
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
        assert_eq!(spill_dst.read_mapped()?, &[0x5a; 16]);
        let px = readback.read_mapped()?;
        assert!((px[0] as i32 - 64).abs() <= 2);
        assert!((px[1] as i32 - 128).abs() <= 2);
        assert!((px[2] as i32 - 191).abs() <= 2);
        assert_eq!(px[3], 255);

        // With auditing disabled, stale or repeated retirement must never duplicate a free slot.
        let register =
            || bindless.register_sampled_image(img.view, ImageLayout::ShaderReadOnlyOptimal);
        let first = register()?;
        bindless.retire_sampled_image(first, 2);
        bindless.retire_sampled_image(first, 1);
        bindless.retire_sampled_image(first + 1, 1);
        assert_eq!(bindless.reclaim_completed(1), 0);
        assert_eq!(bindless.reclaim_completed(2), 1);
        bindless.retire_sampled_image(first, 2);
        assert_eq!(bindless.reclaim_completed(2), 0);
        let (reused, next) = (register()?, register()?);
        assert_eq!(reused, first);
        assert_ne!(reused, next);
        bindless.retire_sampled_image(reused, 3);
        bindless.retire_sampled_image(next, 3);
        assert_eq!(bindless.reclaim_completed(3), 2);
        exercise_bindless_pressure(&bindless, &img)?;
    }

    // Phase 3: Pipelined async frames in flight interleaved with immediate submits.
    {
        let deletions = Arc::new(DeferredDeletionQueue::default());
        let rhi = RhiThread::spawn(Arc::clone(&device), bindless, deletions, None)?;
        let mut last_tl = device.reserved_graphics_timeline();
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
            let tl = rhi.submit_async(pkt)?;
            device.immediate_submit(|_| {})?;
            device.immediate_transfer_submit(|_| {})?;
            assert_eq!(tl, last_tl + 1);
            assert!(device.completed_graphics_timeline()? <= tl);
            last_tl = tl;
        }
        rhi.flush()?;
        assert!(device.completed_graphics_timeline()? >= last_tl);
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
        rhi.flush()?;
        assert!(rhi.gpu_profiler.drain().is_empty());
    }
    Ok(())
}

#[test]
fn vulkan_1_4_calibrated_trace_and_same_frame_index_submissions() -> Result<()> {
    let trace = engine_core::trace::Trace::capture(1, 1, 512);
    let device = VulkanDevice::with_diagnostics(false, trace.clone(), Default::default())?;
    assert!(
        device.api_version >= vk::API_VERSION_1_3,
        "negotiated API version must be >= 1.3"
    );
    let bindless = BindlessHeap::new(Arc::clone(&device))?;
    let deletions = Arc::new(DeferredDeletionQueue::default());
    let rhi = RhiThread::spawn(Arc::clone(&device), bindless, deletions, None)?;

    // Submit 4 consecutive async packets with the SAME `frame_index` (multi-viewport pattern):
    // monotonic submission-slot indexing must alternate FrameSlots without aliasing active work.
    let empty_packet = || RhiFramePacket {
        resources: None,
        frame_index: 1,
        transfer_copies: vec![],
        image_copies: vec![],
        batches: vec![RhiSubmitBatch {
            queue: RhiQueueKind::Graphics,
            passes: vec![CompiledPassSubmit::BarrierOnly {
                name: "viewport_pass",
                barriers: BarrierPlan::default(),
            }],
            wait_batches: vec![],
            needs_signal: false,
            used_split_events: 0,
        }],
        present_blit_src: None,
    };
    let mut prev_tl = 0;
    for _ in 0..4 {
        let tl = rhi.submit_async(empty_packet())?;
        assert_eq!(tl, prev_tl + 1);
        prev_tl = tl;
    }
    rhi.flush()?;
    assert_eq!(rhi.latest_stats().total_frames_submitted, 4);

    let mut json_bytes = Vec::new();
    let summary = trace.export(&mut json_bytes)?;
    assert!(summary.gpu_passes >= 4);
    let data: serde_json::Value = serde_json::from_slice(&json_bytes)?;
    let expected_clock = if device.calibrated_timestamps.is_some() {
        "calibrated"
    } else {
        "frame_queue_relative"
    };
    assert_eq!(data["metadata"]["gpu_clock"], expected_clock);
    Ok(())
}
