use super::*;

#[test]
fn merged_gpu_scope_preserves_all_executed_names() {
    let mut rdg = GpuSystemGraph::new();
    for (name, pinned) in [("first", true), ("unused", false), ("second", true)] {
        rdg.add_image_system(
            name,
            vec![],
            GpuCommand::GraphicsSecondary {
                rendering: DynamicRenderingPassDesc {
                    render_area: Rect2D::default(),
                    color_attachments: Vec::new(),
                    depth_attachment: None,
                },
                secondary_cmds: Vec::new(),
            },
            pinned,
        );
    }
    let (packet, report) = rdg.compile(1, vec![]).unwrap();
    assert_eq!(report.merged_render_passes, 1);
    assert!(matches!(
        &packet.batches[0].passes[..],
        [CompiledPassSubmit::GraphicsSecondary { name, .. }] if name == "first + second"
    ));
}

#[test]
fn rdg_split_barriers_and_renderpass_merging() {
    let mut rdg = GpuSystemGraph::new();
    let a = rdg.register_image(dummy_img(30, 1), ImageLayout::Undefined);
    let b = rdg.register_image(dummy_img(31, 1), ImageLayout::Undefined);
    let out = rdg.register_image(dummy_img(32, 1), ImageLayout::Undefined);

    // Pass 0 writes `a`, Pass 1 does independent work on `b`, Pass 2 reads `a` -> Split Barrier!
    rdg.add_image_system(
        "p0",
        vec![(a, RdgUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    rdg.add_image_system(
        "p1_independent",
        vec![(b, RdgUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    rdg.add_image_system(
        "p2_consumer",
        vec![
            (a, RdgUsage::ShaderSampledRead),
            (b, RdgUsage::ShaderSampledRead),
            (out, RdgUsage::ComputeStorageWrite),
        ],
        dispatch(),
        false,
    );
    rdg.mark_external_output(out);

    let (_pkt, rep) = rdg.compile(1, vec![]).unwrap();
    assert_eq!(
        rep.split_barrier_events, 1,
        "a's P0->P2 RAW barrier should split across P1!"
    );
}


#[test]
fn p1_merge_render_passes_with_prologue_barrier_hoisting() {
    use engine_rhi::{
        ClearColorValue, ClearValue, DynamicAttachmentDesc, Extent2D, ImageViewHandle, Offset2D,
        Rect2D, StoreOp,
    };

    let mut g = GpuSystemGraph::new();
    let b1 = g.track_buffer(BufferHandle::from_raw(10));
    let b2 = g.track_buffer(BufferHandle::from_raw(11));
    let vis = g.track_buffer(BufferHandle::from_raw(12));
    let depth = g.register_image(dummy_img(70, 1), ImageLayout::Undefined);

    // Compute producers write disjoint buffers `b1` and `b2` before the render passes.
    g.add_system(
        "CullIndexed",
        RdgQueue::Graphics,
        vec![],
        vec![(b1, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    g.add_system(
        "CullClusters",
        RdgQueue::Graphics,
        vec![],
        vec![(b2, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );

    let make_ren = |load_op| DynamicRenderingPassDesc {
        render_area: Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D {
                width: 64,
                height: 64,
            },
        },
        color_attachments: vec![DynamicAttachmentDesc {
            view: ImageViewHandle::from_raw(300),
            layout: ImageLayout::ColorAttachmentOptimal,
            load_op,
            store_op: StoreOp::Store,
            clear_value: ClearValue::Color(ClearColorValue::Float([0.0; 4])),
        }],
        depth_attachment: None,
    };

    // Draw1 reads `b1` and atomically writes `vis`.
    g.add_system(
        "DrawIndexed",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(depth, RdgUsage::ColorAttachmentWrite)],
        vec![
            (b1, RdgBufferUsage::GraphicsStorageRead),
            (vis, RdgBufferUsage::GraphicsAtomicOverlap),
        ],
        GpuCommand::GraphicsSecondary {
            rendering: make_ren(LoadOp::Clear),
            secondary_cmds: vec![CommandBufferHandle::from_raw(1)],
        },
        false,
    );
    // Draw2 reads `b2` (needs RAW barrier hoisted BEFORE Draw1!) and atomically writes `vis`.
    g.add_system(
        "DrawClusters",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(depth, RdgUsage::ColorAttachmentWrite)],
        vec![
            (b2, RdgBufferUsage::GraphicsStorageRead),
            (vis, RdgBufferUsage::GraphicsAtomicOverlap),
        ],
        GpuCommand::GraphicsSecondary {
            rendering: make_ren(LoadOp::Load),
            secondary_cmds: vec![CommandBufferHandle::from_raw(2)],
        },
        false,
    );
    g.mark_external_output(depth);
    g.mark_external_buffer_output(vis);

    let (pkt, rep) = g.compile(1, vec![]).unwrap();
    assert_eq!(rep.merged_render_passes, 1);
    assert_eq!(
        rep.merged_render_passes_hoisted, 1,
        "expected b2 RAW prologue barrier to be hoisted before DrawIndexed so both draws fuse!"
    );
    let merged = pkt.batches[0]
        .passes
        .iter()
        .find(|p| matches!(p, CompiledPassSubmit::GraphicsSecondary { .. }))
        .unwrap();
    if let CompiledPassSubmit::GraphicsSecondary {
        secondary_cmds,
        barriers,
        ..
    } = merged
    {
        assert_eq!(secondary_cmds.len(), 2);
        assert!(
            barriers
                .buffer_barriers
                .iter()
                .any(|b| b.buffer == BufferHandle::from_raw(11))
        );
    }
}


#[test]
fn rdg_headless_mock_rhi_multi_queue_audit() {
    use engine_rhi::mock::MockResourceAudit;

    let mut g = GpuSystemGraph::new();
    g.set_debug_config(RdgDebugConfig {
        enable_async_compute: true,
        enable_transfer_queue: true,
        ..RdgDebugConfig::default()
    });
    g.validate_resources(Some(Box::new(MockResourceAudit::strict())));

    let staging_buf = g.track_buffer(BufferHandle::from_raw(500));
    let dst_buf = g.track_buffer(BufferHandle::from_raw(501));
    let gbuf = g.register_image(dummy_img(599, 1), ImageLayout::Undefined);
    let shadow = g.register_image(dummy_img(600, 1), ImageLayout::Undefined);
    let output = g.register_image(dummy_img(601, 1), ImageLayout::Undefined);

    // Fork pass on Graphics so Transfer and AsyncCompute overlap with real Graphics work.
    g.set_group("Setup");
    g.add_system(
        "FramePrep",
        RdgQueue::Graphics,
        vec![],
        vec![(staging_buf, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );

    g.set_group("TransferUpload");
    g.add_system(
        "DmaCopy",
        RdgQueue::Transfer,
        vec![],
        vec![],
        GpuCommand::CopyBuffer {
            src: staging_buf,
            src_offset: 0,
            dst: dst_buf,
            dst_offset: 0,
            size: 1024,
        },
        false,
    );

    g.set_group("AsyncLighting");
    g.add_system(
        "ComputeShadow",
        RdgQueue::AsyncCompute,
        vec![(shadow, RdgUsage::ComputeStorageWrite).into()],
        vec![(dst_buf, RdgBufferUsage::ComputeStorageRead)],
        dispatch(),
        false,
    );

    // Concurrent Graphics pass overlapping with both Transfer and AsyncCompute.
    g.set_group("Geometry");
    g.add_system(
        "MainGBuffer",
        RdgQueue::Graphics,
        vec![(gbuf, RdgUsage::ComputeStorageWrite).into()],
        vec![],
        dispatch(),
        false,
    );

    g.set_group("MainComposite");
    g.add_system(
        "Composite",
        RdgQueue::Graphics,
        vec![
            (gbuf, RdgUsage::ShaderSampledRead).into(),
            (shadow, RdgUsage::ShaderSampledRead).into(),
            (output, RdgUsage::ComputeStorageWrite).into(),
        ],
        vec![],
        dispatch(),
        false,
    );
    g.mark_external_output(output);

    let (mut pkt, rep) = g.compile(7, vec![]).expect("headless multi-queue compile");
    pkt.prepare_submission().expect("valid submission packet");
    assert_eq!(rep.executed_passes, 5);
    assert_eq!(rep.transfer_passes, 1);
    assert_eq!(rep.async_compute_passes, 1);
    assert!(pkt.batches.len() >= 4);

    let audit = pkt
        .resources
        .as_ref()
        .and_then(|r| r.as_any().downcast_ref::<MockResourceAudit>())
        .expect("MockResourceAudit preserved in packet");
    assert_eq!(audit.imported_images.len(), 3);
    assert_eq!(audit.imported_buffers.len(), 2);
    assert_eq!(audit.image_audits.len(), 5);
    assert_eq!(audit.buffer_audits.len(), 4);
}

#[test]
fn rdg_linear_arena_reset_and_compile_in_place_reuses_capacity_across_frames() {
    let mut g = GpuSystemGraph::new();
    let mut prev_barriers = None;
    let mut cap_imgs = 0usize;
    let mut cap_bufs = 0usize;
    let mut cap_subs = 0usize;

    for frame in 1..=4u64 {
        g.reset();
        let a = g.register_image(dummy_img(10, 4), ImageLayout::Undefined);
        let b = g.register_image(dummy_img(11, 1), ImageLayout::Undefined);
        let buf = g.track_buffer(BufferHandle::from_raw(99));
        g.add_system(
            "ProduceA",
            RdgQueue::Graphics,
            vec![RdgImageAccess::mip(a, 0, RdgUsage::ComputeStorageWrite)],
            vec![(buf, RdgBufferUsage::ComputeStorageWrite)],
            dispatch(),
            false,
        );
        g.add_system(
            "ConsumeA",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::mip(a, 0, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(b, RdgUsage::ComputeStorageWrite),
            ],
            vec![(buf, RdgBufferUsage::ComputeStorageRead)],
            dispatch(),
            false,
        );
        g.mark_external_output(b);

        let (pkt, rep) = g.compile_in_place(frame, vec![]).expect("compile_in_place");
        assert_eq!(pkt.frame_index, frame);
        assert_eq!(rep.executed_passes, 2);
        if let Some(expected) = prev_barriers {
            assert_eq!(rep.generated_barriers, expected);
            assert!(g.pass_images.capacity() >= cap_imgs);
            assert!(g.pass_buffers.capacity() >= cap_bufs);
            assert!(g.image_subresources.capacity() >= cap_subs);
        } else {
            prev_barriers = Some(rep.generated_barriers);
            cap_imgs = g.pass_images.capacity();
            cap_bufs = g.pass_buffers.capacity();
            cap_subs = g.image_subresources.capacity();
            assert!(cap_imgs >= 3);
            assert!(cap_bufs >= 2);
            assert!(cap_subs >= 5);
        }
    }
}

#[test]
fn wave_a_graphics_atomic_overlap_preserves_producer_and_overlap_images_skip_waw() {
    let mut g = GpuSystemGraph::new();
    let vis = g.track_buffer(BufferHandle::from_raw(201));
    let gbuf = g.register_image(dummy_img(202, 1), ImageLayout::Undefined);
    let out = g.register_image(dummy_img(203, 1), ImageLayout::Undefined);

    g.add_system(
        "ClearVis",
        RdgQueue::Graphics,
        vec![],
        vec![(vis, RdgBufferUsage::TransferDst)],
        dispatch(),
        false,
    );
    // GraphicsAtomicOverlap with full_overwrite must NOT cull ClearVis!
    g.add_system_ranged(
        "DrawVisAtomic",
        RdgQueue::Graphics,
        vec![],
        vec![RdgBufferRange {
            id: vis,
            usage: RdgBufferUsage::GraphicsAtomicOverlap,
            offset: 0,
            size: WHOLE_SIZE,
            full_overwrite: true,
        }],
        dispatch(),
        false,
    );
    g.add_system(
        "ClearGBuf",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(gbuf, RdgUsage::ComputeStorageWrite)],
        vec![(vis, RdgBufferUsage::ComputeStorageRead)],
        dispatch(),
        false,
    );
    // Two disjoint-pixel ComputeStorageOverlap passes must NOT serialize via WAW edges.
    g.add_system(
        "ShadeBin0",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(gbuf, RdgUsage::ComputeStorageOverlap)],
        vec![],
        dispatch(),
        false,
    );
    g.add_system(
        "ShadeBin1",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(gbuf, RdgUsage::ComputeStorageOverlap)],
        vec![],
        dispatch(),
        false,
    );
    g.add_system(
        "Lighting",
        RdgQueue::Graphics,
        vec![
            RdgImageAccess::all(gbuf, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(out, RdgUsage::ComputeStorageWrite),
        ],
        vec![],
        dispatch(),
        false,
    );
    g.mark_external_output(out);

    let plan = g.schedule().unwrap();
    assert_eq!(plan.systems.len(), 6, "ClearVis must survive GraphicsAtomicOverlap");
    // ShadeBin0 (idx 3) and ShadeBin1 (idx 4) both depend on ClearGBuf (idx 2), NOT on each other!
    assert!(!plan.dependencies.predecessors(4).contains(&3));
    assert!(plan.dependencies.predecessors(3).contains(&2));
    assert!(plan.dependencies.predecessors(4).contains(&2));
    // Lighting (idx 5) depends on BOTH overlap writers.
    assert!(plan.dependencies.predecessors(5).contains(&3));
    assert!(plan.dependencies.predecessors(5).contains(&4));
}

#[test]
fn wave_a_cross_queue_epilogue_flushes_dirty_buffer_subranges() {
    let mut g = GpuSystemGraph::new();
    g.set_debug_config(RdgDebugConfig {
        enable_async_compute: true,
        ..RdgDebugConfig::default()
    });
    let seed = g.register_image(dummy_img(299, 1), ImageLayout::Undefined);
    let buf = g.track_buffer(BufferHandle::from_raw(301));
    let other = g.register_image(dummy_img(300, 1), ImageLayout::Undefined);
    let out = g.register_image(dummy_img(302, 1), ImageLayout::Undefined);

    // Wave 0 Graphics producer creates the fork point for Wave 1 Graphics || AsyncCompute.
    g.add_system(
        "GfxFork",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(seed, RdgUsage::ComputeStorageWrite)],
        vec![],
        dispatch(),
        false,
    );
    // Wave 1 Graphics pass overlaps with AsyncPartialWrite.
    g.add_system(
        "GfxWork",
        RdgQueue::Graphics,
        vec![
            RdgImageAccess::all(seed, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(other, RdgUsage::ComputeStorageWrite),
        ],
        vec![],
        dispatch(),
        false,
    );
    // Wave 1 AsyncCompute pass writes ONLY a partial byte range `[0..64)` of `buf`.
    g.add_system_ranged(
        "AsyncPartialWrite",
        RdgQueue::AsyncCompute,
        vec![RdgImageAccess::all(seed, RdgUsage::ShaderSampledRead)],
        vec![RdgBufferRange::range(
            buf,
            RdgBufferUsage::ComputeStorageWrite,
            0,
            64,
        )],
        dispatch(),
        false,
    );
    // Wave 2 Graphics pass reads `other` + `buf` across queues (forcing cross-queue join + epilogue).
    g.add_system(
        "GfxConsume",
        RdgQueue::Graphics,
        vec![
            RdgImageAccess::all(other, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(out, RdgUsage::ComputeStorageWrite),
        ],
        vec![(buf, RdgBufferUsage::ComputeStorageRead)],
        dispatch(),
        false,
    );
    g.mark_external_output(out);

    let (pkt, _rep) = g.compile(1, vec![]).unwrap();
    let async_batch = pkt
        .batches
        .iter()
        .find(|b| b.queue == RhiQueueKind::AsyncCompute)
        .expect("async batch");
    let has_epilogue_subrange = async_batch.passes.iter().any(|p| {
        matches!(
            p,
            CompiledPassSubmit::BarrierOnly {
                name: "RdgCrossQueueEpilogueTransition",
                barriers
            } if barriers
                .buffer_barriers
                .iter()
                .any(|bb| bb.buffer == BufferHandle::from_raw(301) && bb.offset == 0 && bb.size == 64)
        )
    });
    assert!(
        has_epilogue_subrange,
        "cross-queue epilogue must emit a barrier for dirty partial buffer subranges"
    );
}
