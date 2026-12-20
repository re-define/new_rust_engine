use super::*;
use engine_rhi::{Extent3D, Format, ImageAspect, ImageHandle, ImageLayout, Rect2D};

fn dummy_img(handle: u64, mips: u32) -> RenderImageResource {
    RenderImageResource {
        image: ImageHandle::from_raw(handle),
        view: engine_rhi::ImageViewHandle::null(),
        format: Format::R16G16B16A16Sfloat,
        aspect: ImageAspect::COLOR,
        extent: Extent3D {
            width: 64,
            height: 64,
            depth: 1,
        },
        mip_levels: mips,
        sampled_slot: 0,
        storage_slot: 0,
    }
}

#[test]
fn rdg_dead_pass_culling_and_barrier_synthesis() {
    let mut rdg = GpuSystemGraph::new();
    let a = rdg.register_image(dummy_img(1, 1), ImageLayout::Undefined);
    let b = rdg.register_image(dummy_img(2, 1), ImageLayout::Undefined);
    let dead = rdg.register_image(dummy_img(3, 1), ImageLayout::Undefined);

    rdg.add_image_system(
        "produce_a",
        vec![(a, RdgUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    rdg.add_image_system(
        "unused_debug_pass",
        vec![(dead, RdgUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    assert!(rdg.writes_image(a));
    assert!(!rdg.writes_image(b));
    rdg.add_image_system(
        "consume_a_produce_b",
        vec![
            (a, RdgUsage::ShaderSampledRead),
            (b, RdgUsage::ComputeStorageWrite),
        ],
        dispatch(),
        false,
    );
    rdg.mark_external_output(b);

    let (packet, report) = rdg.compile(1, vec![]).unwrap();
    assert_eq!(report.total_declared_passes, 3);
    assert_eq!(report.executed_passes, 2);
    assert_eq!(report.culled_dead_passes, 1);
    assert!(report.generated_barriers >= 3);
    assert_eq!(packet.batches.len(), 1);
    assert_eq!(packet.batches[0].passes.len(), 2);
}

#[test]
fn rdg_buffer_culling_read_read_elision_and_per_mip_bloom() {
    let mut rdg = GpuSystemGraph::new();
    rdg.set_split_barriers_enabled(false);
    let buf_live = rdg.track_buffer(BufferHandle::from_raw(100));
    let buf_dead = rdg.track_buffer(BufferHandle::from_raw(101));
    let bloom = rdg.register_image(dummy_img(200, 3), ImageLayout::Undefined);

    rdg.add_system(
        "write_live_buf",
        RdgQueue::Graphics,
        vec![],
        vec![(buf_live, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    rdg.add_system(
        "write_dead_buf",
        RdgQueue::Graphics,
        vec![],
        vec![(buf_dead, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    rdg.add_system(
        "bloom_mip0",
        RdgQueue::Graphics,
        vec![RdgImageAccess::mip(bloom, 0, RdgUsage::ComputeStorageWrite)],
        vec![(buf_live, RdgBufferUsage::ComputeStorageRead)],
        dispatch(),
        false,
    );
    // Second reader of `buf_live` + per-mip Bloom Mip0->Mip1 transition
    rdg.add_system(
        "bloom_mip1",
        RdgQueue::Graphics,
        vec![
            RdgImageAccess::mip(bloom, 0, RdgUsage::ShaderSampledRead),
            RdgImageAccess::mip(bloom, 1, RdgUsage::ComputeStorageWrite),
        ],
        vec![(buf_live, RdgBufferUsage::ComputeStorageRead)],
        dispatch(),
        false,
    );
    // Third reader of `bloom` Mip 0 -> Read->Read elided!
    rdg.add_system(
        "bloom_mip2",
        RdgQueue::Graphics,
        vec![
            RdgImageAccess::mip(bloom, 0, RdgUsage::ShaderSampledRead),
            RdgImageAccess::mip(bloom, 1, RdgUsage::ShaderSampledRead),
            RdgImageAccess::mip(bloom, 2, RdgUsage::ComputeStorageWrite),
        ],
        vec![],
        dispatch(),
        false,
    );
    rdg.mark_external_output_with_usage(bloom, RdgUsage::TransferSrc);

    let (_pkt, rep) = rdg.compile(1, vec![]).unwrap();
    assert_eq!(
        rep.culled_dead_passes, 1,
        "dead buffer producer must be culled"
    );
    assert_eq!(rep.executed_passes, 4);
    assert_eq!(
        rep.generated_buffer_barriers, 1,
        "only RAW write->read emits a buffer barrier; second read is elided!"
    );
    assert!(
        rep.merged_read_barriers_saved >= 2,
        "expected both buffer and image Read->Read barriers elided, got {}",
        rep.merged_read_barriers_saved
    );
}

#[test]
fn rdg_async_compute_fork_join_and_transient_aliasing() {
    let mut rdg = GpuSystemGraph::new();
    rdg.set_async_compute_enabled(true);
    let gbuf = rdg.register_aliased_image(
        dummy_img(10, 1),
        ImageLayout::Undefined,
        RdgAliasRegion {
            heap_id: 0,
            byte_start: 0,
            byte_end: 16_000_000,
        },
    );
    let smap = rdg.register_image(dummy_img(11, 1), ImageLayout::Undefined);
    let gtao = rdg.register_image(dummy_img(12, 1), ImageLayout::Undefined);
    let hdr = rdg.register_aliased_image(
        dummy_img(13, 1),
        ImageLayout::Undefined,
        RdgAliasRegion {
            heap_id: 0,
            byte_start: 0,
            byte_end: 16_000_000,
        },
    );

    // Pass 0 (Graphics): Material writes `gbuf`
    rdg.add_image_system(
        "Material",
        vec![(gbuf, RdgUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    // Pass 1 (Graphics): Shadow writes `smap` (independent of GTAO!)
    rdg.add_image_system(
        "Shadow",
        vec![(smap, RdgUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    // Pass 2 (AsyncCompute): GTAO reads `gbuf`, writes `gtao` -> hoisted to overlap Shadow!
    rdg.add_system(
        "AsyncGtao",
        RdgQueue::AsyncCompute,
        vec![
            RdgImageAccess::all(gbuf, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(gtao, RdgUsage::ComputeStorageWrite),
        ],
        vec![],
        dispatch(),
        false,
    );
    // Pass 3 (Graphics): Lighting joins `smap` + `gtao` + `gbuf` (last use of `gbuf`!)
    let lit = rdg.register_image(dummy_img(14, 1), ImageLayout::Undefined);
    rdg.add_image_system(
        "Lighting",
        vec![
            (gbuf, RdgUsage::ShaderSampledRead),
            (smap, RdgUsage::ShaderSampledRead),
            (gtao, RdgUsage::ShaderSampledRead),
            (lit, RdgUsage::ComputeStorageWrite),
        ],
        dispatch(),
        false,
    );
    // Pass 4 (Graphics): Effects aliases `hdr` over dead `gbuf` heap!
    rdg.add_image_system(
        "Effects",
        vec![
            (lit, RdgUsage::ShaderSampledRead),
            (hdr, RdgUsage::ComputeStorageWrite),
        ],
        dispatch(),
        false,
    );
    rdg.mark_external_output(hdr);

    let (pkt, rep) = rdg.compile(1, vec![]).unwrap();
    assert_eq!(rep.async_compute_passes, 1);
    assert_eq!(
        rep.submit_batches, 4,
        "Fork Gfx + AsyncCompute + Overlap Shadow Gfx + Join Gfx"
    );
    assert_eq!(pkt.batches[1].queue, RhiQueueKind::AsyncCompute);
    assert_eq!(pkt.batches[1].wait_batches[0].0, 0);
    assert_eq!(pkt.batches[3].wait_batches[0].0, 1);
    assert_eq!(
        rep.generated_aliasing_barriers, 1,
        "expected automatic MemoryBarrier2 aliasing handoff from gbuf -> hdr"
    );
    let memory = pkt.batches[3]
        .passes
        .iter()
        .find_map(|pass| match pass {
            CompiledPassSubmit::ComputeDispatch { name, barriers, .. } if *name == "Effects" => {
                barriers.memory_barriers.first()
            }
            _ => None,
        })
        .unwrap();
    assert!(memory.dst_access.contains(AccessFlags::MEMORY_READ));
    assert!(
        memory.dst_access.contains(
            RdgUsage::ComputeStorageWrite
                .vk_state_for_queue(RhiQueueKind::Graphics)
                .2
        )
    );
}

#[test]
fn rdg_partial_alias_does_not_forget_the_rest_of_the_heap() {
    let mut graph = GpuSystemGraph::new();
    for (id, (name, byte_start, byte_end)) in [
        ("Full", 0, 256),
        ("Middle", 64, 128),
        ("Left", 0, 64),
        ("Right", 128, 256),
    ]
    .into_iter()
    .enumerate()
    {
        let image = graph.register_aliased_image(
            dummy_img(id as u64 + 1, 1),
            ImageLayout::Undefined,
            RdgAliasRegion {
                heap_id: 0,
                byte_start,
                byte_end,
            },
        );
        graph.add_image_system(
            name,
            vec![(image, RdgUsage::ComputeStorageWrite)],
            dispatch(),
            true,
        );
    }
    let (_, report) = graph.compile(1, vec![]).unwrap();
    assert_eq!(report.generated_aliasing_barriers, 3);
}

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

fn dispatch() -> GpuCommand {
    GpuCommand::compute(PipelineHandle::null(), &(), [1; 3])
}

#[test]
fn capture_tracks_live_mips_and_disabled_compute_without_phantom_edges() {
    let mut graph = GpuSystemGraph::new();
    graph.capture(GraphSnapshot::default());
    graph.set_group("MipTest");
    let image = graph.register_image(dummy_img(9, 3), ImageLayout::Undefined);
    for (mip, name) in ["A", "Dead", "B"].into_iter().enumerate() {
        graph.add_system(
            name,
            RdgQueue::AsyncCompute,
            vec![RdgImageAccess::mip(
                image,
                mip as u32,
                RdgUsage::ComputeStorageWrite,
            )],
            vec![],
            dispatch(),
            false,
        );
    }
    graph.add_system(
        "Read",
        RdgQueue::Graphics,
        vec![
            RdgImageAccess::mip(image, 0, RdgUsage::ShaderSampledRead),
            RdgImageAccess::mip(image, 2, RdgUsage::ShaderSampledRead),
        ],
        vec![],
        dispatch(),
        true,
    );
    let (_, report) = graph.compile(55, vec![]).unwrap();
    assert_eq!((report.executed_passes, report.culled_dead_passes), (3, 1));
    let snapshot = report.graph.unwrap();
    assert_eq!(snapshot.frame_index, 55);
    assert_eq!(snapshot.batches.len(), 1);
    assert_eq!(snapshot.batches[0].members, [0, 1, 2]);
    assert_eq!(snapshot.gpu.edges.len(), 2);
    assert!(
        snapshot
            .gpu
            .edges
            .iter()
            .all(|e| e.label.starts_with("RAW Image ") && e.to == 2)
    );
    assert!(
        snapshot.gpu.nodes[..3]
            .iter()
            .all(|n| n.batch == Some(0) && n.queue == "Graphics")
    );
    assert!(snapshot.gpu.nodes.iter().all(|n| n.group == "MipTest"));
    assert!(snapshot.gpu.nodes[3].skipped && snapshot.gpu.nodes[3].name == "Dead");
}

#[test]
fn queue_waits_preserve_all_edges_through_repeated_fallback_and_multiple_waves() {
    use engine_core::system_graph::Dependencies;
    let mut seed = 101u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize
    };
    let mut multi = 0;
    for _ in 0..3000 {
        let n = 2 + next() % 40;
        let mut deps = Dependencies::new(n);
        let mut systems = Vec::with_capacity(n);
        for i in 0..n {
            let queue = if next() % 3 == 0 {
                RdgQueue::AsyncCompute
            } else {
                RdgQueue::Graphics
            };
            systems.push(GpuSystem {
                name: "Test",
                group: "",
                image_accesses: vec![],
                buffer_accesses: vec![],
                kind: dispatch(),
                queue,
                pinned: true,
            });
            for j in 0..i {
                if next() % 9 == 0 {
                    deps.add(j, i);
                }
            }
        }
        let (batches, count, fence_plan) = batches::schedule_batches(&systems, &deps, true);
        assert_eq!(fence_plan.fork_count(), fence_plan.join_count());
        multi += usize::from(batches.len() > 4);
        let mut completed = vec![0u64; batches.len()];
        let mut queues = [0u64; 2];
        let mut seen = vec![0; n];
        let mut on_compute = 0;
        for (index, batch) in batches.iter().enumerate() {
            assert!(!batch.pass_indices.is_empty());
            let is_compute = batch.queue == RhiQueueKind::AsyncCompute;
            let done = &mut queues[usize::from(is_compute)];
            for &(wait, stages) in &batch.wait_batches {
                assert!(wait < index && batches[wait].needs_signal && !stages.is_empty());
                *done |= completed[wait];
            }
            for &i in &batch.pass_indices {
                seen[i] += 1;
                if is_compute {
                    assert_eq!(systems[i].queue, RdgQueue::AsyncCompute);
                    on_compute += 1;
                }
                for &prev in deps.predecessors(i) {
                    assert_ne!(*done & (1 << prev), 0, "missing edge {prev} -> {i}");
                }
                *done |= 1 << i;
            }
            completed[index] = *done;
        }
        assert_eq!(on_compute, count);
        assert!(seen.iter().all(|&v| v == 1));
        assert_eq!(queues[0], (1u64 << n) - 1);
    }
    assert!(multi > 100, "expected multiple waves to be exercised");
}

#[test]
fn transfer_and_indirect_operands_create_their_own_dependencies() {
    let mut g = GpuSystemGraph::new();
    g.capture(GraphSnapshot::default());
    let a = g.track_buffer(BufferHandle::from_raw(1));
    let b = g.track_buffer(BufferHandle::from_raw(2));
    g.fill_buffer("Zero", a, 0);
    g.copy_buffer("Copy", a, b, 12);
    g.add_system(
        "Draw",
        RdgQueue::AsyncCompute,
        vec![],
        vec![],
        DispatchSize::indirect(b).command(PipelineHandle::null(), &(), false),
        true,
    );
    let (_, report) = g.compile(0, vec![]).unwrap();
    assert_eq!(report.executed_passes, 3);
    let graph = report.graph.unwrap();
    assert_eq!(graph.gpu.edges.len(), 2);
    assert_eq!(report.generated_buffer_barriers, 2);
}

#[test]
fn invalid_resources_mips_and_alias_lifetimes_report_the_system() {
    let fail = |g: GpuSystemGraph| g.compile(0, vec![]).err().unwrap().to_string();
    let mut g = GpuSystemGraph::new();
    g.fill_buffer("UnknownBuffer", RdgBufferId(100), 0);
    assert!(fail(g).contains("UnknownBuffer"));
    let mut g = GpuSystemGraph::new();
    let img = g.register_image(dummy_img(1, 3), ImageLayout::Undefined);
    g.add_system(
        "OutOfRange",
        RdgQueue::Graphics,
        vec![RdgImageAccess::mip(
            img,
            u32::MAX,
            RdgUsage::ComputeStorageWrite,
        )],
        vec![],
        dispatch(),
        false,
    );
    assert!(fail(g).contains("OutOfRange"));
    let mut g = GpuSystemGraph::new();
    let heap = RdgAliasRegion {
        heap_id: 2,
        byte_start: 0,
        byte_end: 8,
    };
    let a = g.register_aliased_image(dummy_img(1, 1), ImageLayout::Undefined, heap);
    let b = g.register_aliased_image(dummy_img(2, 1), ImageLayout::Undefined, heap);
    for (name, id) in [("First", a), ("Conflict", b), ("Last", a)] {
        g.add_image_system(
            name,
            vec![(id, RdgUsage::ComputeStorageWrite)],
            dispatch(),
            true,
        );
    }
    let msg = fail(g);
    assert!(msg.contains("Last") && msg.contains("Conflict"));
}

#[test]
fn indirect_ray_queries_consume_arguments_and_shader_data() {
    let mut g = GpuSystemGraph::new();
    g.capture(GraphSnapshot::default());
    let args = g.import_graphics_compute(BufferHandle::from_raw(1), true);
    assert!(
        g.buffers[args.0 as usize]
            .stage
            .contains(StageFlags::DRAW_INDIRECT)
    );
    g.add_system(
        "Schedule",
        RdgQueue::Graphics,
        vec![],
        vec![(args, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    g.add_system(
        "Trace",
        RdgQueue::Graphics,
        vec![],
        vec![(args, RdgBufferUsage::ComputeStorageRead)],
        DispatchSize::indirect(args).command(PipelineHandle::null(), &(), true),
        true,
    );
    assert!(matches!(
        g.passes[1].buffer_accesses[0].1,
        RdgBufferUsage::IndirectAndComputeRead
    ));
    let (_, report) = g.compile(0, vec![]).unwrap();
    assert_eq!(report.executed_passes, 2);
    assert_eq!(report.graph.unwrap().gpu.edges.len(), 1);
    assert_eq!(report.generated_buffer_barriers, 2);
}

#[test]
fn work_dimensions_and_tlas_reads_are_independent() {
    use RdgBufferUsage::{ComputeStorageRead as Read, ComputeStorageWrite as Write};
    for (indirect, ray, label) in [
        (false, false, "Dispatch"),
        (true, false, "DispatchIndirect"),
        (false, true, "RayQuery"),
        (true, true, "RayQueryIndirect"),
    ] {
        let mut g = GpuSystemGraph::new();
        g.set_async_compute_enabled(true);
        g.capture(GraphSnapshot::default());
        let handle = BufferHandle::from_raw(9);
        let args = g.import_graphics_compute(handle, true);
        let dst = g.import_graphics_compute(BufferHandle::from_raw(10), false);
        g.add_system(
            "Producer",
            RdgQueue::Graphics,
            vec![],
            vec![(args, Write)],
            dispatch(),
            false,
        );
        g.add_image_system("Independent", vec![], dispatch(), true);
        let size = if indirect {
            DispatchSize::Indirect {
                args_buffer: args,
                args_offset: 64,
            }
        } else {
            DispatchSize::Groups([9, 3, 1])
        };
        g.add_system(
            "Kernel",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(args, Read), (dst, Write)],
            size.command(PipelineHandle::null(), &7u32, ray),
            false,
        );
        g.add_system(
            "Consume",
            RdgQueue::Graphics,
            vec![],
            vec![(dst, Read)],
            dispatch(),
            true,
        );
        let (packet, report) = g.compile(0, vec![]).unwrap();
        assert_eq!(report.async_compute_passes, if ray { 0 } else { 1 });
        let graph = report.graph.unwrap();
        let node = graph.gpu.nodes.iter().find(|n| n.name == "Kernel").unwrap();
        assert_eq!(node.detail.split_whitespace().next(), Some(label));
        assert_eq!(
            node.reads.iter().any(|s| s == "Acceleration structures"),
            ray
        );
        assert!(
            packet
                .batches
                .iter()
                .flat_map(|b| &b.passes)
                .any(|pass| match pass {
                    CompiledPassSubmit::ComputeDispatchIndirect {
                        name: "Kernel",
                        args_offset,
                        args_buffer,
                        ..
                    } => indirect && *args_offset == 64 && *args_buffer == handle,
                    CompiledPassSubmit::ComputeDispatch {
                        name: "Kernel",
                        groups,
                        ..
                    } => !indirect && *groups == [9, 3, 1],
                    _ => false,
                })
        );
    }
}

#[test]
fn reject_misaligned_dispatch_offset_before_submission() {
    for ray in [false, true] {
        let mut graph = GpuSystemGraph::new();
        let args = graph.import_graphics_compute(BufferHandle::from_raw(11), true);
        let size = DispatchSize::Indirect {
            args_buffer: args,
            args_offset: 3,
        };
        graph.add_image_system(
            "BadArgs",
            vec![],
            size.command(PipelineHandle::null(), &(), ray),
            true,
        );
        let err = graph.compile(0, vec![]).err().unwrap();
        assert!(
            err.to_string()
                .contains("BadArgs indirect offset is not word aligned")
        );
    }
}

#[test]
fn two_pass_cross_queue_fences_and_adjacent_render_pass_merging() {
    use engine_rhi::{
        ClearColorValue, ClearValue, DynamicAttachmentDesc, Extent2D, ImageViewHandle, Offset2D,
        Rect2D, StoreOp,
    };

    let mut g = GpuSystemGraph::new();
    g.set_async_compute_enabled(true);
    let img_a = g.register_image(dummy_img(1, 1), ImageLayout::Undefined);
    let img_b = g.register_image(dummy_img(2, 1), ImageLayout::Undefined);
    let img_c = g.register_image(dummy_img(3, 1), ImageLayout::Undefined);

    g.add_image_system(
        "GfxProduceA",
        vec![(img_a, RdgUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    g.add_system(
        "AsyncWorkB",
        RdgQueue::AsyncCompute,
        vec![
            RdgImageAccess::all(img_a, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(img_b, RdgUsage::ComputeStorageWrite),
        ],
        vec![],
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
    g.add_image_system(
        "GfxOverlapDraw1",
        vec![(img_c, RdgUsage::ColorAttachmentWrite)],
        GpuCommand::GraphicsSecondary {
            rendering: make_ren(LoadOp::Clear),
            secondary_cmds: vec![CommandBufferHandle::from_raw(10)],
        },
        false,
    );
    g.add_image_system(
        "GfxOverlapDraw2",
        vec![],
        GpuCommand::GraphicsSecondary {
            rendering: make_ren(LoadOp::DontCare),
            secondary_cmds: vec![CommandBufferHandle::from_raw(11)],
        },
        true,
    );
    g.add_image_system(
        "GfxJoinFinal",
        vec![
            (img_b, RdgUsage::ShaderSampledRead),
            (img_c, RdgUsage::ColorAttachmentWrite),
        ],
        dispatch(),
        false,
    );
    g.mark_external_output(img_c);

    let (_packet, report) = g.compile(1, Vec::new()).expect("RDG compiles cleanly");
    assert_eq!(report.async_compute_passes, 1);
    assert_eq!(report.cross_queue_forks, 1);
    assert_eq!(report.cross_queue_joins, 1);
    assert_eq!(report.merged_render_passes, 1);
}
