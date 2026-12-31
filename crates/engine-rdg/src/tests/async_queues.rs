use super::*;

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
    assert_eq!((rep.cross_queue_forks, rep.cross_queue_joins), (1, 1));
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
                .rhi_state_for_queue(RhiQueueKind::Graphics)
                .2
        )
    );
}

#[test]
fn three_queue_chain_preserves_intermediate_waits() {
    use engine_rhi::mock::MockResourceAudit;
    let mut graph = GpuSystemGraph::new();
    graph.validate_resources(Some(Box::new(MockResourceAudit::strict())));
    let [src, input, output, dst] =
        [1, 2, 3, 4].map(|id| graph.track_buffer(BufferHandle::from_raw(id)));
    graph.fill_buffer("Prepare", src, 0);
    graph.copy_buffer_on_queue("Upload", RdgQueue::Transfer, src, input, 64);
    graph.add_system(
        "Filter",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (input, RdgBufferUsage::ComputeStorageRead),
            (output, RdgBufferUsage::ComputeStorageWrite),
        ],
        dispatch(),
        false,
    );
    graph.copy_buffer_on_queue("Readback", RdgQueue::Transfer, output, dst, 64);
    graph.add_image_system("Independent", vec![], dispatch(), true);
    graph.add_system(
        "Consume",
        RdgQueue::Graphics,
        vec![],
        vec![(dst, RdgBufferUsage::ComputeStorageRead)],
        dispatch(),
        true,
    );
    let (packet, report) = graph.compile(0, vec![]).unwrap();
    assert_eq!(
        (report.transfer_passes, report.async_compute_passes),
        (2, 1)
    );
    let offloads: Vec<_> = packet
        .batches
        .iter()
        .enumerate()
        .filter(|(_, batch)| batch.queue != RhiQueueKind::Graphics)
        .collect();
    assert_eq!(offloads.len(), 3);
    for pair in offloads.windows(2) {
        let (source, _) = pair[0];
        let (_, consumer) = pair[1];
        assert!(
            consumer
                .wait_batches
                .iter()
                .any(|&(index, _)| index == source)
        );
    }
}

#[test]
fn queue_waits_preserve_all_edges_through_repeated_fallback_and_multiple_waves() {
    // Preserve the original two-queue corpus, then exercise the same DAGs with DMA.
    for allow_transfer in [false, true] {
        check_random_schedules(allow_transfer);
    }
}

fn check_random_schedules(allow_transfer: bool) {
    use engine_core::system_graph::Dependencies;
    let mut seed = 101u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize
    };
    let mut multi = 0;
    let mut cross_offload_waits = 0;
    for _ in 0..3000 {
        let n = 2 + next() % 40;
        let mut deps = Dependencies::new(n);
        let mut systems = Vec::with_capacity(n);
        for i in 0..n {
            let queue = match next() % 3 {
                0 => RdgQueue::AsyncCompute,
                1 if allow_transfer => RdgQueue::Transfer,
                _ => RdgQueue::Graphics,
            };
            systems.push(GpuSystem {
                name: "Test",
                group: "",
                image_accesses: 0..0,
                buffer_accesses: 0..0,
                kind: if queue == RdgQueue::Transfer {
                    GpuCommand::FillBuffer {
                        buffer: RdgBufferId(0),
                        offset: 0,
                        size: 4,
                        value: 0,
                    }
                } else {
                    dispatch()
                },
                queue,
                pinned: true,
            });
            for j in 0..i {
                if next() % 9 == 0 {
                    deps.add(j, i);
                }
            }
        }
        let (batches, count, xfer, fence_plan) = batches::schedule_batches(
            &systems,
            &[],
            &[],
            &deps,
            RdgDebugConfig {
                enable_async_compute: true,
                enable_compute_ray_query: true,
                ..RdgDebugConfig::default()
            },
        );
        assert_eq!(fence_plan.fork_count(), fence_plan.join_count());
        multi += usize::from(batches.len() > 4);
        let mut completed = vec![0u64; batches.len()];
        let mut queues = [0u64; 3];
        let mut seen = vec![0; n];
        let mut executed = [0usize; 3];
        for (index, batch) in batches.iter().enumerate() {
            assert!(!batch.pass_indices.is_empty());
            let (slot, queue) = match batch.queue {
                RhiQueueKind::Graphics => (0, RdgQueue::Graphics),
                RhiQueueKind::AsyncCompute => (1, RdgQueue::AsyncCompute),
                RhiQueueKind::Transfer => (2, RdgQueue::Transfer),
            };
            let done = &mut queues[slot];
            for &(wait, stages) in &batch.wait_batches {
                assert!(wait < index && batches[wait].needs_signal && !stages.is_empty());
                let source = &batches[wait];
                if slot != 0 && source.queue != RhiQueueKind::Graphics {
                    assert_ne!(source.queue, batch.queue);
                    assert!(
                        batch.pass_indices.iter().any(|&pass| {
                            deps.predecessors(pass)
                                .iter()
                                .any(|p| source.pass_indices.contains(p))
                        }),
                        "independent offload waves must not wait on each other"
                    );
                    cross_offload_waits += 1;
                }
                *done |= completed[wait];
            }
            for &i in &batch.pass_indices {
                seen[i] += 1;
                executed[slot] += 1;
                if slot != 0 {
                    assert_eq!(systems[i].queue, queue);
                }
                for &prev in deps.predecessors(i) {
                    assert_ne!(*done & (1 << prev), 0, "missing edge {prev} -> {i}");
                }
                *done |= 1 << i;
            }
            completed[index] = *done;
        }
        assert_eq!((executed[1], executed[2]), (count, xfer));
        assert!(seen.iter().all(|&v| v == 1));
        assert_eq!(queues[0], (1u64 << n) - 1);
    }
    assert!(multi > 100, "expected multiple waves to be exercised");
    assert_eq!(cross_offload_waits > 0, allow_transfer);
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
            .whole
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
    assert_eq!(
        g.passes[1].buffer_slice(&g.pass_buffers)[0].usage,
        RdgBufferUsage::IndirectAndComputeRead
    );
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
        // With compute inline RayQuery unlocked (`enable_compute_ray_query: true` by default),
        // BOTH standard compute and RayQuery passes run cleanly on AsyncCompute!
        assert_eq!(report.async_compute_passes, 1);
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
fn ranged_indirect_dispatch_tracks_three_words_without_unrelated_bytes() {
    for (offset, size) in [(0, 4), (64, 4), (68, 4), (64, 12)] {
        let mut graph = GpuSystemGraph::new();
        graph.capture(GraphSnapshot::default());
        let args = graph.track_buffer(BufferHandle::from_raw(1));
        graph.fill_buffer_range("Unrelated", RdgQueue::Graphics, args, 128, 4, 0);
        graph.fill_buffer_range("Prepare", RdgQueue::Graphics, args, 64, 12, 1);
        graph.add_system_ranged(
            "Dispatch",
            RdgQueue::Graphics,
            vec![],
            vec![RdgBufferRange::range(
                args,
                RdgBufferUsage::ComputeStorageRead,
                offset,
                size,
            )],
            DispatchSize::Indirect {
                args_buffer: args,
                args_offset: 64,
            }
            .command(PipelineHandle::null(), &(), false),
            true,
        );
        let (packet, report) = graph.compile(0, vec![]).unwrap();
        let capture = report.graph.unwrap();
        let edges: Vec<_> = capture
            .gpu
            .edges
            .iter()
            .map(|edge| (edge.from, edge.to))
            .collect();
        assert_eq!(edges, [(1, 2)], "shader range {offset} + {size}");
        let Some(CompiledPassSubmit::ComputeDispatchIndirect { barriers, .. }) =
            packet.batches[0].passes.last()
        else {
            panic!("indirect dispatch missing");
        };
        assert!(
            barriers.buffer_barriers.iter().any(|barrier| {
                barrier.offset == 64
                    && barrier.size == 12
                    && barrier.dst_stage.contains(StageFlags::DRAW_INDIRECT)
                    && barrier
                        .dst_access
                        .contains(AccessFlags::INDIRECT_COMMAND_READ)
                    && barrier.src_access.contains(AccessFlags::TRANSFER_WRITE)
            }),
            "incomplete argument visibility for shader range {offset} + {size}"
        );
    }
}

#[test]
fn reject_wrapping_indirect_argument_range_before_submission() {
    let mut graph = GpuSystemGraph::new();
    let args = graph.track_buffer(BufferHandle::from_raw(1));
    graph.add_image_system(
        "WrappedArgs",
        vec![],
        DispatchSize::Indirect {
            args_buffer: args,
            args_offset: u64::MAX - 3,
        }
        .command(PipelineHandle::null(), &(), false),
        true,
    );
    let err = graph
        .compile(0, vec![])
        .err()
        .expect("wrapped argument address accepted");
    assert!(
        err.to_string()
            .contains("WrappedArgs indirect argument range overflows")
    );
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
fn queue_fork_needs_more_than_a_single_group_buffer_initialization() {
    use RdgBufferUsage::{ComputeStorageRead, ComputeStorageWrite};
    for groups in [1, 2] {
        let mut g = GpuSystemGraph::new();
        g.set_async_compute_enabled(true);
        let [source, result, header] = [1, 2, 3].map(|h| g.track_buffer(BufferHandle::from_raw(h)));
        g.add_system(
            "Produce",
            RdgQueue::Graphics,
            vec![],
            vec![(source, ComputeStorageWrite)],
            dispatch(),
            false,
        );
        g.add_system(
            "Candidate",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(source, ComputeStorageRead), (result, ComputeStorageWrite)],
            dispatch(),
            false,
        );
        g.add_system(
            "Initialize",
            RdgQueue::Graphics,
            vec![],
            vec![(header, ComputeStorageWrite)],
            GpuCommand::compute(PipelineHandle::null(), &(), [groups, 1, 1]),
            false,
        );
        g.add_system(
            "Consume",
            RdgQueue::Graphics,
            vec![],
            vec![(result, ComputeStorageRead), (header, ComputeStorageRead)],
            dispatch(),
            true,
        );
        let (mut packet, report) = g.compile(1, vec![]).unwrap();
        packet.prepare_submission().unwrap();
        assert_eq!(report.async_compute_passes, usize::from(groups > 1));
        assert_eq!(packet.batches.len(), if groups == 1 { 1 } else { 4 });
    }
}
