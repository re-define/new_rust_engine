use super::*;

fn id(index: u32) -> EntityId {
    EntityId::new(index, 1)
}

#[test]
fn dynamic_churn_keeps_surviving_slots_and_tombstones_departures() -> Result<()> {
    let mut insts = Instances::with_capacity(64);
    insts.assign([id(1), id(2), id(3)].into_iter(), 0)?;
    assert_eq!(insts.slots, [0, 1, 2]);
    assert_eq!(insts.dyn_high_water, 3);
    insts.previous[1] = GpuDrawInstance {
        bounds_sphere: [1.0, 2.0, 3.0, 4.0],
        ..Default::default()
    };

    // Reordering across the epoch wrap leaves all destinations intact.
    insts.assign_epoch = u32::MAX;
    insts.assign([id(3), id(1), id(2)].into_iter(), 0)?;
    assert_eq!(insts.slots, [2, 0, 1]);
    assert!(insts.patches.is_empty());

    // Removing entity 2 keeps entity 3 at slot 2 and emits a tombstone for slot 1.
    insts.assign([id(1), id(3)].into_iter(), 0)?;
    assert_eq!(insts.slots, [0, 2]);
    assert_eq!(insts.dyn_high_water, 3);
    assert_eq!(insts.patches.len(), 1);
    assert_eq!(insts.patches[0].dst_slot, 1);
    assert!(insts.patches[0].inst.bounds_sphere[3] < 0.0);

    // New entity 4 reuses freed slot 1 without bumping high-water.
    insts.assign([id(1), id(3), id(4)].into_iter(), 0)?;
    assert_eq!(insts.slots, [0, 2, 1]);
    assert_eq!(insts.dyn_high_water, 3);
    let live4 = GpuDrawInstance {
        bounds_sphere: [5.0, 6.0, 7.0, 2.0],
        mesh_and_material: GpuDrawInstance::pack_mesh_and_material(0, 9),
        ..Default::default()
    };
    insts.previous[1] = live4;
    insts.patch_tracker.push(&mut insts.patches, 1, live4);

    // Same-frame depart + reuse of slot 1 must emit ONLY ONE patch (the live entity),
    // never both a tombstone and a live instance racing in `GpuSceneDirtyScatterPass`.
    insts.assign([id(1), id(3), id(5)].into_iter(), 0)?;
    assert_eq!(insts.slots, [0, 2, 1]);
    let live5 = GpuDrawInstance {
        bounds_sphere: [8.0, 9.0, 10.0, 3.0],
        mesh_and_material: GpuDrawInstance::pack_mesh_and_material(0, 12),
        ..Default::default()
    };
    insts.previous[1] = live5;
    insts.patch_tracker.push(&mut insts.patches, 1, live5);
    assert_eq!(insts.patches.len(), 1);
    assert_eq!(insts.patches[0].dst_slot, 1);
    assert_eq!(insts.patches[0].inst, live5);
    Ok(())
}

#[test]
fn spatial_order_tracks_streaming_slots_motion_and_draw_class() {
    let mut order = DagOrder::default();
    let rigid = |x: f32| GpuDrawInstance {
        skin_offset: u32::MAX,
        prev_model_and_group: PREV_MODEL_NONE,
        bounds_sphere: [x, 0., 0., 1.],
        ..Default::default()
    };
    let skinned = GpuDrawInstance {
        skin_offset: 0,
        ..rigid(-35.)
    };
    let assembly = GpuDrawInstance {
        assembly_slice: GpuDrawInstance::pack_assembly_slice(0, 3),
        ..rigid(-43.)
    };
    order.begin(16, 16);
    for (slot, row) in [(8, rigid(9.)), (2, rigid(-1.)), (7, assembly), (4, skinned)] {
        order.add(slot, &row);
    }
    assert_eq!(order.finish(), &[2, 8, 4, 7]);
    let v1 = order.version();
    order.begin(16, 16);
    for (slot, row) in [
        (8, rigid(11.)),
        (2, rigid(-3.)),
        (7, assembly),
        (4, skinned),
    ] {
        order.add(slot, &row);
    }
    assert!(
        order.updates.is_empty(),
        "movement inside one tile should preserve the cached order"
    );
    assert_eq!(order.finish(), &[2, 8, 4, 7]);
    assert_eq!(order.version(), v1, "unchanged order must not bump version");
    order.begin(16, 16);
    for (slot, row) in [
        (8, rigid(-12.)),
        (2, rigid(-3.)),
        (1, skinned),
        (4, rigid(9.)),
    ] {
        order.add(slot, &row);
    }
    assert_eq!(order.finish(), &[8, 2, 4, 1]);
    assert_ne!(order.version(), v1);
    order.begin(16, 16);
    order.add(8, &rigid(-12.));
    assert_eq!(order.finish(), &[8]);
    order.begin(16, 16);
    assert!(order.finish().is_empty());
}

#[test]
fn spatial_merge_matches_full_sort_during_reorder_and_slot_reuse() {
    let mut order = DagOrder::default();
    for frame in 0..128 {
        order.begin(128, 128);
        let mut expected = Vec::new();
        for i in 0..127 {
            let slot = (i * 13 + frame) % 127;
            if (slot ^ frame) % 5 == 1 || frame % 20 == 19 {
                continue;
            }
            let x = ((slot * 17 + frame / 8) % 61) as f32 - 30.;
            let z = (slot % 17) as f32;
            let moving = (slot + frame / 13) % 7 == 0;
            let inst = GpuDrawInstance {
                skin_offset: u32::MAX,
                prev_model_and_group: if moving { 0 } else { PREV_MODEL_NONE },
                bounds_sphere: [x, 0., z, 1.],
                ..Default::default()
            };
            order.add(slot as u32, &inst);
            let key = (
                u64::from(moving),
                u64::from(DagOrder::spread(x) | (DagOrder::spread(z) << 1)),
                slot as u32,
            );
            expected.push((key, slot as u32));
        }
        expected.sort_unstable();
        let want: Vec<u32> = expected.into_iter().map(|(_, s)| s).collect();
        assert_eq!(order.finish(), want.as_slice());
    }
}

#[test]
fn duplicate_and_recycled_ids_are_rejected() {
    let mut insts = Instances::with_capacity(8);
    assert!(insts.assign([id(4), id(4)].into_iter(), 0).is_err());
    assert!(
        insts
            .assign([id(4), EntityId::new(4, 2)].into_iter(), 0)
            .is_err()
    );
}
