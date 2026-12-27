use super::*;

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
fn p0_transient_buffer_aliasing_and_conflict_detection() {
    let mut g = GpuSystemGraph::new();
    let reg = RdgAliasRegion {
        heap_id: 1024,
        byte_start: 0,
        byte_end: 4096,
    };
    let a = g.register_aliased_buffer(BufferHandle::from_raw(50), reg, "ScratchA");
    let b = g.register_aliased_buffer(BufferHandle::from_raw(51), reg, "ScratchB");
    let out = g.track_buffer(BufferHandle::from_raw(52));

    g.add_system(
        "WriteA",
        RdgQueue::Graphics,
        vec![],
        vec![(a, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    g.add_system(
        "ReadA",
        RdgQueue::Graphics,
        vec![],
        vec![
            (a, RdgBufferUsage::ComputeStorageRead),
            (out, RdgBufferUsage::ComputeStorageWrite),
        ],
        dispatch(),
        false,
    );
    g.add_system(
        "WriteB_ReuseHeap",
        RdgQueue::Graphics,
        vec![],
        vec![(b, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        false,
    );
    g.add_system(
        "ReadB",
        RdgQueue::Graphics,
        vec![],
        vec![
            (b, RdgBufferUsage::ComputeStorageRead),
            (out, RdgBufferUsage::ComputeStorageReadWrite),
        ],
        dispatch(),
        false,
    );
    g.mark_external_buffer_output(out);
    let (_pkt, rep) = g.compile(1, vec![]).unwrap();
    assert_eq!(rep.executed_passes, 4);
    assert_eq!(rep.generated_aliasing_barriers, 1);
    assert!(
        rep.observed_lifetimes
            .buffer_intervals
            .contains_key("ScratchA")
    );
    assert!(
        rep.observed_lifetimes
            .buffer_intervals
            .contains_key("ScratchB")
    );

    // Overlapping aliased buffers MUST fail compilation cleanly.
    let mut bad = GpuSystemGraph::new();
    let ba = bad.register_aliased_buffer(BufferHandle::from_raw(60), reg, "BadA");
    let bb = bad.register_aliased_buffer(BufferHandle::from_raw(61), reg, "BadB");
    bad.add_system(
        "W1",
        RdgQueue::Graphics,
        vec![],
        vec![(ba, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        true,
    );
    bad.add_system(
        "W2",
        RdgQueue::Graphics,
        vec![],
        vec![(bb, RdgBufferUsage::ComputeStorageWrite)],
        dispatch(),
        true,
    );
    bad.add_system(
        "R1_Overlap",
        RdgQueue::Graphics,
        vec![],
        vec![(ba, RdgBufferUsage::ComputeStorageRead)],
        dispatch(),
        true,
    );
    assert!(bad.compile(1, vec![]).is_err());
}


#[test]
fn p2_multilayer_subresource_byte_range_and_clobber_poisoning() {
    let mut g = GpuSystemGraph::new();
    g.set_clobber_resources(true);
    let alias_img_reg = RdgAliasRegion {
        heap_id: 0,
        byte_start: 0,
        byte_end: 1024,
    };
    let arr = g.register_aliased_image(
        dummy_array_img(90, 2, 2),
        ImageLayout::Undefined,
        alias_img_reg,
    );
    let buf = g.track_buffer(BufferHandle::from_raw(91));

    // Disjoint layer writes + disjoint buffer byte ranges should NOT create false RAW/WAW edges.
    g.add_system_ranged(
        "WriteLayer0_Range0",
        RdgQueue::Graphics,
        vec![RdgImageAccess::subresource(
            arr,
            RdgUsage::ComputeStorageWrite,
            0,
            1,
            0,
            1,
        )],
        vec![RdgBufferRange::range(
            buf,
            RdgBufferUsage::ComputeStorageWrite,
            0,
            256,
        )],
        dispatch(),
        false,
    );
    g.add_system_ranged(
        "WriteLayer1_Range1",
        RdgQueue::Graphics,
        vec![RdgImageAccess::subresource(
            arr,
            RdgUsage::ComputeStorageWrite,
            0,
            1,
            1,
            1,
        )],
        vec![RdgBufferRange::range(
            buf,
            RdgBufferUsage::ComputeStorageWrite,
            256,
            256,
        )],
        dispatch(),
        false,
    );
    g.add_system_ranged(
        "ReadBoth",
        RdgQueue::Graphics,
        vec![
            RdgImageAccess::subresource(arr, RdgUsage::ShaderSampledRead, 0, 1, 0, 1),
            RdgImageAccess::subresource(arr, RdgUsage::ShaderSampledRead, 0, 1, 1, 1),
        ],
        vec![RdgBufferRange::range(
            buf,
            RdgBufferUsage::ComputeStorageRead,
            0,
            512,
        )],
        dispatch(),
        true,
    );

    let (pkt, rep) = g.compile(1, vec![]).unwrap();
    assert_eq!(rep.executed_passes, 3);
    assert!(
        rep.clobber_passes_injected >= 1,
        "clobber_resources must inject NaN clear passes for aliased color images"
    );
    assert!(
        pkt.batches[0]
            .passes
            .iter()
            .any(|p| matches!(p, CompiledPassSubmit::ClearColorImage { .. }))
    );
}

