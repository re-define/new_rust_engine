use super::*;
use std::sync::Arc;

#[test]
fn interleaved_stack_and_cache_survive_growth_and_exchange_physical_slots() {
    let mut vm = EvaluationVm::default();
    let bank = crate::test_motion::bank();
    let graph = bank.graph.evaluation();
    let n = bank.bone_names.len();
    vm.begin_poses(graph, n);
    let pool = &mut vm.poses;
    let pose = pool.cache_slot(0, 0, n);
    pose.rotations[2] = Quat::from_rotation_x(0.4);
    let first = pose.rotations.as_ptr();
    for i in 0..4 {
        pool.stack_slot(i, n).hip.x = i as f32;
    }
    // A sparse solve can omit intermediate cache writes. A later write may
    // still force growth while the earlier cache and operation inputs are live.
    pool.cache_slot(5, 4, n).hip.z = 5.;
    assert_eq!(pool.cached(0).rotations.as_ptr(), first);
    assert_eq!(pool.cached(0).rotations[2], Quat::from_rotation_x(0.4));
    assert_eq!(pool.cached(5).hip.z, 5.);
    for (i, pose) in pool.stack()[..4].iter().enumerate() {
        assert_eq!(pose.hip.x, i as f32);
    }
    let slots = pool.slots.len();
    let front = pool.stack()[0].rotations.as_ptr();
    vm.begin_poses(graph, n);
    assert_eq!(vm.poses.stack_slot(slots - 1, n).rotations.as_ptr(), first);
    vm.begin_poses(graph, n);
    assert_eq!(
        vm.poses.cache_slot(slots - 1, 0, n).rotations.as_ptr(),
        front
    );
    assert_eq!(vm.poses.slots.len(), slots);
}

#[test]
fn rebind_retires_old_schema_and_sustained_small_solves_release_peak_storage() {
    let mut vm = EvaluationVm::default();
    let mut bank = crate::test_motion::bank();
    bank.set_evaluation_graph(
        br#"{
        "root":"a","channels":{"grip":{"default":0.0}},
        "nodes":[{"id":"a","op":"reference"}]
    }"#,
    )
    .unwrap();
    let graph = bank.graph.evaluation();
    let n = bank.bone_names.len();
    let schema = Arc::downgrade(&graph.schema);
    vm.begin_poses(graph, 512);
    vm.poses.cache_slot(30, 0, 512).values.reset(&graph.schema);
    let nested = vm.nested.get_or_insert_with(Default::default);
    nested.begin_poses(graph, n);
    let sub = nested.poses.stack_slot(0, n);
    sub.values.reset(&graph.schema);
    let child_buffer = sub.rotations.as_ptr();
    vm.mesh_a.resize(512, Quat::IDENTITY);
    vm.mesh_b.resize(512, Quat::IDENTITY);
    bank.set_evaluation_graph(br#"{"root":"b","nodes":[{"id":"b","op":"reference"}]}"#)
        .unwrap();
    assert!(schema.upgrade().is_some());
    let graph = bank.graph.evaluation();
    vm.begin_poses(graph, n);
    assert!(schema.upgrade().is_none());
    assert!(vm.poses.stack_slot(0, n).rotations.capacity() < 512);
    let retained = vm.poses.stack()[0].rotations.as_ptr();
    let nested = vm.nested.as_mut().unwrap();
    nested.begin_poses(graph, n);
    assert_eq!(
        nested.poses.stack_slot(0, n).rotations.as_ptr(),
        child_buffer
    );
    nested.poses.stack_slot(31, n);
    for _ in 0..512 {
        vm.begin_poses(graph, n);
        assert_eq!(vm.poses.stack_slot(0, n).rotations.as_ptr(), retained);
    }
    assert!(vm.poses.slots.capacity() < 31);
    assert!(vm.mesh_a.capacity() < 512 && vm.mesh_b.capacity() < 512);
    assert!(vm.nested.is_none());
}
