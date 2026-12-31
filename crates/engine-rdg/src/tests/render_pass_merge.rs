use super::*;

fn graphics_pass() -> GpuCommand {
    GpuCommand::GraphicsSecondary {
        rendering: DynamicRenderingPassDesc {
            render_area: Rect2D::default(),
            color_attachments: Vec::new(),
            depth_attachment: None,
        },
        secondary_cmds: Vec::new(),
    }
}

#[test]
fn render_pass_merging_preserves_names_and_respects_buffer_dependencies() {
    let mut rdg = GpuSystemGraph::new();
    for (name, pinned) in [("first", true), ("unused", false), ("second", true)] {
        rdg.add_image_system(name, vec![], graphics_pass(), pinned);
    }
    let (packet, report) = rdg.compile(1, vec![]).unwrap();
    assert_eq!(report.merged_render_passes, 1);
    assert!(matches!(
        &packet.batches[0].passes[..],
        [CompiledPassSubmit::GraphicsSecondary { name, .. }] if name == "first + second"
    ));

    let mut rdg = GpuSystemGraph::new();
    let handle = BufferHandle::from_raw(18);
    let buffer = rdg.track_buffer(handle);
    for (name, usage) in [
        ("read", RdgBufferUsage::GraphicsStorageRead),
        ("modify", RdgBufferUsage::GraphicsStorageReadWrite),
    ] {
        rdg.add_system(
            name,
            RdgQueue::Graphics,
            vec![],
            vec![(buffer, usage)],
            graphics_pass(),
            true,
        );
    }
    let (packet, report) = rdg.compile(1, vec![]).unwrap();
    assert_eq!(report.merged_render_passes, 0);
    assert!(matches!(&packet.batches[0].passes[..],
        [CompiledPassSubmit::GraphicsSecondary { .. }, CompiledPassSubmit::GraphicsSecondary { barriers, .. }]
        if barriers.buffer_barriers.iter().any(|barrier| barrier.buffer == handle)
    ));
}

#[test]
fn merged_graphics_pass_sinks_one_set_for_both_image_transitions() {
    let mut rdg = GpuSystemGraph::new();
    let a = rdg.register_image(dummy_img(30, 1), ImageLayout::Undefined);
    let b = rdg.register_image(dummy_img(31, 1), ImageLayout::Undefined);
    rdg.add_image_system(
        "produce",
        vec![
            (a, RdgUsage::ColorAttachmentWrite),
            (b, RdgUsage::ColorAttachmentWrite),
        ],
        graphics_pass(),
        false,
    );
    rdg.add_image_system("independent", vec![], graphics_pass(), true);
    rdg.add_image_system(
        "consume",
        vec![
            (a, RdgUsage::ShaderSampledRead),
            (b, RdgUsage::ShaderSampledRead),
        ],
        dispatch(),
        true,
    );
    let (mut packet, report) = rdg.compile(1, vec![]).unwrap();
    packet.prepare_submission().unwrap();
    assert_eq!(report.merged_render_passes, 1);
    assert_eq!(report.split_barrier_events, 1);
    let [
        CompiledPassSubmit::GraphicsSecondary { .. },
        CompiledPassSubmit::SetSplitEvent { barriers: set, .. },
        CompiledPassSubmit::WaitSplitEvent { barriers: wait, .. },
        CompiledPassSubmit::ComputeDispatch { .. },
    ] = &packet.batches[0].passes[..]
    else {
        panic!("split events must stay between producer and consumer")
    };
    for plan in [set, wait] {
        assert_eq!(
            plan.image_barriers
                .iter()
                .map(|barrier| barrier.image)
                .collect::<Vec<_>>(),
            [ImageHandle::from_raw(30), ImageHandle::from_raw(31)]
        );
    }
}

#[test]
fn saturated_split_budget_keeps_later_pairs_inline() {
    let mut rdg = GpuSystemGraph::new();
    let mut reads = Vec::new();
    let also_first = rdg.register_image(dummy_img(100, 1), ImageLayout::Undefined);
    for i in 0..=MAX_SPLIT_BARRIER_EVENTS {
        let img = rdg.register_image(dummy_img(i as u64 + 1, 1), ImageLayout::Undefined);
        let mut writes = vec![(img, RdgUsage::ComputeStorageWrite)];
        if i == 0 {
            writes.push((also_first, RdgUsage::ComputeStorageWrite));
        }
        rdg.add_image_system("produce", writes, dispatch(), false);
        reads.push((img, RdgUsage::ShaderSampledRead));
    }
    // After the overflow, an existing pair must still accept more transitions.
    reads.push((also_first, RdgUsage::ShaderSampledRead));
    rdg.add_image_system("gap", vec![], dispatch(), true);
    rdg.add_image_system("consume", reads, dispatch(), true);
    let (mut packet, report) = rdg.compile(1, vec![]).unwrap();
    packet.prepare_submission().unwrap();
    assert_eq!(report.split_barrier_events, MAX_SPLIT_BARRIER_EVENTS);
    assert!(packet.batches[0].passes.iter().any(|pass| matches!(pass,
        CompiledPassSubmit::WaitSplitEvent { event_idx: 0, barriers, .. }
        if barriers.image_barriers.len() == 2 &&
           barriers.image_barriers[1].image == ImageHandle::from_raw(100)
    )));
    assert!(
        matches!(packet.batches[0].passes.last(), Some(CompiledPassSubmit::ComputeDispatch { barriers, .. })
        if barriers.image_barriers.len() == 1 && barriers.image_barriers[0].image == ImageHandle::from_raw(MAX_SPLIT_BARRIER_EVENTS as u64 + 1))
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
