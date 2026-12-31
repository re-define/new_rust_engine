use super::*;

#[test]
fn indirect_build_preserves_command_scope_scratch_and_result_dependencies() {
    use RdgBufferUsage::*;
    struct Build;
    impl engine_rhi::AccelerationKernel for Build {
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    let mut graph = GpuSystemGraph::new();
    let [commands, vertices, scratch, clusters, addresses] =
        [1, 2, 3, 4, 5].map(|id| graph.track_buffer(BufferHandle::from_raw(id)));
    graph.add_system(
        "prepare",
        RdgQueue::Graphics,
        vec![],
        vec![
            (commands, ComputeStorageWrite),
            (vertices, ComputeStorageWrite),
        ],
        dispatch(),
        false,
    );
    graph.add_system(
        "build clusters",
        RdgQueue::Graphics,
        vec![],
        vec![
            (commands, AccelerationIndirectInput),
            (vertices, AccelerationInput),
            (scratch, AccelerationScratch),
            (clusters, AccelerationOutput),
        ],
        GpuCommand::acceleration(Build),
        false,
    );
    graph.add_system(
        "build instances",
        RdgQueue::Graphics,
        vec![],
        vec![
            (clusters, AccelerationInput),
            (scratch, AccelerationScratch),
            (addresses, AccelerationOutput),
        ],
        GpuCommand::acceleration(Build),
        false,
    );
    graph.add_system(
        "publish",
        RdgQueue::Graphics,
        vec![],
        vec![(addresses, ComputeStorageRead)],
        dispatch(),
        true,
    );
    let (packet, _) = graph.compile_in_place(1, vec![]).unwrap();
    let [
        CompiledPassSubmit::ComputeDispatch { .. },
        CompiledPassSubmit::Acceleration {
            barriers: first, ..
        },
        CompiledPassSubmit::Acceleration {
            barriers: second, ..
        },
        CompiledPassSubmit::ComputeDispatch {
            barriers: publish, ..
        },
    ] = &packet.batches[0].passes[..]
    else {
        panic!("the live output must retain both builds and their input producer");
    };
    let barrier = |plan: &BarrierPlan, id: RdgBufferId| {
        *plan
            .buffer_barriers
            .iter()
            .find(|b| b.buffer == graph.buffers[id.0 as usize].handle)
            .unwrap()
    };
    let build = StageFlags::ACCELERATION_STRUCTURE_BUILD;
    let write = AccessFlags::ACCELERATION_STRUCTURE_WRITE;
    let cmd = barrier(first, commands);
    assert_eq!(cmd.src_access, AccessFlags::SHADER_STORAGE_WRITE);
    assert_eq!(cmd.dst_stage, build);
    assert_eq!(cmd.dst_access, AccessFlags::INDIRECT_COMMAND_READ);
    let direct = barrier(first, vertices);
    assert!(direct.dst_access.contains(AccessFlags::SHADER_READ));
    assert!(
        !direct
            .dst_access
            .contains(AccessFlags::INDIRECT_COMMAND_READ)
    );
    let reuse = barrier(second, scratch);
    assert_eq!((reuse.src_stage, reuse.dst_stage), (build, build));
    assert_eq!(
        reuse.dst_access,
        AccessFlags::ACCELERATION_STRUCTURE_READ | write
    );
    assert_eq!(reuse.src_access, reuse.dst_access);
    assert_eq!(barrier(second, clusters).src_access, write);
    let output = barrier(publish, addresses);
    assert_eq!((output.src_stage, output.src_access), (build, write));
    assert_eq!(output.dst_access, AccessFlags::SHADER_STORAGE_READ);
}

#[test]
fn atlas_and_table_barriers_cover_supported_pre_rasterization_stages() {
    let mut graph = GpuSystemGraph::new();
    let atlas = graph.register_image(dummy_img(41, 1), ImageLayout::Undefined);
    let table = graph.track_buffer(BufferHandle::from_raw(42));
    graph.add_system(
        "FinalizeTiles",
        RdgQueue::Graphics,
        vec![(atlas, RdgUsage::ComputeStorageWrite).into()],
        vec![(table, RdgBufferUsage::TransferDst)],
        dispatch(),
        false,
    );
    graph.add_system(
        "SampleAtlas",
        RdgQueue::Graphics,
        vec![(atlas, RdgUsage::ShaderSampledRead).into()],
        vec![(table, RdgBufferUsage::GraphicsStorageRead)],
        dispatch(),
        true,
    );
    let (packet, _) = graph.compile_in_place(1, vec![]).unwrap();
    let CompiledPassSubmit::ComputeDispatch { barriers, .. } = &packet.batches[0].passes[1] else {
        panic!("missing atlas consumer");
    };
    let required = StageFlags::PRE_RASTERIZATION_SHADERS | StageFlags::FRAGMENT_SHADER;
    assert!(
        barriers
            .image_barriers
            .iter()
            .any(|b| b.dst_stage.contains(required)
                && b.dst_access.contains(AccessFlags::SHADER_SAMPLED_READ))
    );
    assert!(
        barriers
            .buffer_barriers
            .iter()
            .any(|b| b.dst_stage.contains(required)
                && b.dst_access.contains(AccessFlags::SHADER_STORAGE_READ))
    );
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
    assert_eq!(
        plan.systems.len(),
        6,
        "ClearVis must survive GraphicsAtomicOverlap"
    );
    // ShadeBin0 (idx 3) and ShadeBin1 (idx 4) both depend on ClearGBuf (idx 2), NOT on each other!
    assert!(!plan.dependencies.predecessors(4).contains(&3));
    assert!(plan.dependencies.predecessors(3).contains(&2));
    assert!(plan.dependencies.predecessors(4).contains(&2));
    // Lighting (idx 5) depends on BOTH overlap writers.
    assert!(plan.dependencies.predecessors(5).contains(&3));
    assert!(plan.dependencies.predecessors(5).contains(&4));
}

#[test]
fn replacing_a_buffer_range_keeps_all_unsynchronized_source_stages() {
    use RdgBufferUsage::{
        ComputeAtomicOverlap, ComputeStorageRead, ComputeStorageWrite, GraphicsAtomicOverlap,
        GraphicsStorageRead,
    };
    for widen in [false, true] {
        let mut graph = GpuSystemGraph::new();
        let [read, atomic] = [211, 212].map(|id| graph.track_buffer(BufferHandle::from_raw(id)));
        let partial = |id, usage| RdgBufferRange::range(id, usage, 16, 32);
        let later = |id, usage| {
            if widen {
                RdgBufferRange::whole(id, usage)
            } else {
                partial(id, usage)
            }
        };
        graph.add_system_ranged(
            "Raster",
            RdgQueue::Graphics,
            vec![],
            vec![
                partial(read, GraphicsStorageRead),
                partial(atomic, GraphicsAtomicOverlap),
            ],
            GpuCommand::GraphicsSecondary {
                rendering: DynamicRenderingPassDesc {
                    render_area: Rect2D::default(),
                    color_attachments: Vec::new(),
                    depth_attachment: None,
                },
                secondary_cmds: Vec::new(),
            },
            true,
        );
        for (name, a, b) in [
            ("Parallel", ComputeStorageRead, ComputeAtomicOverlap),
            ("Consume", ComputeStorageWrite, ComputeStorageRead),
        ] {
            graph.add_system_ranged(
                name,
                RdgQueue::Graphics,
                vec![],
                vec![later(read, a), later(atomic, b)],
                dispatch(),
                true,
            );
        }

        let (packet, _) = graph.compile(1, vec![]).unwrap();
        let [
            CompiledPassSubmit::GraphicsSecondary { .. },
            CompiledPassSubmit::ComputeDispatch {
                barriers: parallel, ..
            },
            CompiledPassSubmit::ComputeDispatch {
                barriers: consume, ..
            },
        ] = &packet.batches[0].passes[..]
        else {
            panic!("expected a raster pass and two dispatches");
        };
        assert!(parallel.buffer_barriers.is_empty());
        assert_eq!(consume.buffer_barriers.len(), 2);
        for barrier in &consume.buffer_barriers {
            let both = StageFlags::FRAGMENT_SHADER | StageFlags::COMPUTE_SHADER;
            assert!(
                barrier.src_stage.contains(both),
                "widen={widen}, {barrier:?}"
            );
        }
    }
}

#[test]
fn ranged_feedback_keeps_the_clear_and_orders_readers_around_atomic_runs() {
    use RdgBufferUsage::{ComputeAtomicOverlap, ComputeStorageRead, GraphicsAtomicOverlap};
    let mut graph = GpuSystemGraph::new();
    let counters = graph.track_buffer(BufferHandle::from_raw(222));
    graph.fill_buffer("Clear", counters, 0);
    for (name, usage, offset, size) in [
        ("Raster", GraphicsAtomicOverlap, 0, 8),
        ("Resolve", ComputeAtomicOverlap, 0, 8),
        ("ReadLow", ComputeStorageRead, 0, 8),
        ("ReadHigh", ComputeStorageRead, 8, 8),
        ("UpdateHigh", ComputeAtomicOverlap, 8, 8),
        ("UpdateBoth", ComputeAtomicOverlap, 0, 16),
        ("ReadBoth", ComputeStorageRead, 0, 16),
    ] {
        graph.add_system_ranged(
            name,
            RdgQueue::Graphics,
            vec![],
            vec![RdgBufferRange::range(counters, usage, offset, size)],
            dispatch(),
            true,
        );
    }
    let plan = graph.schedule().unwrap();
    // Raster and Resolve commute, as do UpdateHigh and UpdateBoth. Reads
    // only depend on overlapping writes and must be ordered before the next one.
    let expected: &[&[usize]] = &[
        &[],
        &[0],
        &[0],
        &[0, 1, 2],
        &[0],
        &[0, 4],
        &[0, 3, 4],
        &[0, 1, 2, 5, 6],
    ];
    assert_eq!(plan.systems.len(), expected.len());
    for (i, producers) in expected.iter().enumerate() {
        assert_eq!(plan.dependencies.predecessors(i), *producers, "pass {i}");
    }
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
