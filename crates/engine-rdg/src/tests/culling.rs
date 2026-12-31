use super::*;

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
fn capture_tracks_live_mips_and_disabled_compute_without_phantom_edges() {
    let mut graph = GpuSystemGraph::new();
    graph.capture(GraphSnapshot::default());
    graph.set_group("MipTest");
    let image = graph.register_image(dummy_img(9, 4), ImageLayout::Undefined);
    for (mip, name) in ["A", "Dead", "B", "Unused"].into_iter().enumerate() {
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
    assert_eq!((report.executed_passes, report.culled_dead_passes), (3, 2));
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
    let skipped: Vec<_> = snapshot
        .gpu
        .nodes
        .iter()
        .filter(|node| node.skipped)
        .map(|node| node.name.as_str())
        .collect();
    assert_eq!(skipped, ["Dead", "Unused"]);
}

#[test]
fn p1_overwrite_culling_and_transfer_queue() {
    let mut g = GpuSystemGraph::new();
    g.set_debug_config(RdgDebugConfig {
        enable_async_compute: true,
        enable_transfer_queue: true,
        ..RdgDebugConfig::default()
    });
    let img = g.register_image(dummy_img(80, 1), ImageLayout::Undefined);
    let src_buf = g.track_buffer(BufferHandle::from_raw(81));
    let rb_buf = g.track_buffer(BufferHandle::from_raw(82));

    // Pass 0: writes `img` and `src_buf`
    g.add_system(
        "EarlyWrite",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(img, RdgUsage::ComputeStorageWrite)],
        vec![(src_buf, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    // Pass 1: writes `img`, later FULLY overwritten by Pass 2 -> culled!
    g.add_system(
        "OverwrittenPass",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(img, RdgUsage::ComputeStorageWrite)],
        vec![],
        dispatch(),
        false,
    );
    // Pass 2: Full overwrite of `img` -> truncates dependency on Pass 1!
    g.add_system(
        "FullOverwriteLive",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(img, RdgUsage::ComputeStorageWrite).with_overwrite(true)],
        vec![],
        dispatch(),
        false,
    );
    // Pass 3: Mid-frame Graphics work overlapping with Transfer DMA readback of `src_buf`!
    let out = g.register_image(dummy_img(83, 1), ImageLayout::Undefined);
    g.add_image_system(
        "MidWork",
        vec![
            (img, RdgUsage::ShaderSampledRead),
            (out, RdgUsage::ComputeStorageWrite),
        ],
        dispatch(),
        false,
    );
    g.add_image_system(
        "FinalWork",
        vec![(out, RdgUsage::ComputeStorageReadWrite)],
        dispatch(),
        false,
    );
    g.copy_buffer_on_queue("AsyncFeedbackCopy", RdgQueue::Transfer, src_buf, rb_buf, 64);
    g.mark_external_output(out);
    g.mark_external_buffer_output(rb_buf);

    let (_pkt, rep) = g.compile(1, vec![]).unwrap();
    assert_eq!(rep.culled_dead_passes, 1);
    assert_eq!(
        rep.transfer_passes, 1,
        "expected AsyncFeedbackCopy on Transfer queue"
    );
}
