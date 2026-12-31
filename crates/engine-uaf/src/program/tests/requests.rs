use super::*;

/// The request decoder must not confuse bank indices with reordered mesh
/// joints or publish partial results after encountering a bad request.
#[test]
fn requested_chains_are_local_to_the_actors_two_endpoints() {
    let mut bank = bank();
    let skeleton = lod::hierarchy(&bank);
    bank.bone_parents = Some(skeleton.parents.clone());
    bank.set_evaluation_graph(br#"{"root":"walk","nodes":[
        {"id":"walk","op":"sequence","clip":"walk_41","timeline":{"notifies":[{"name":"plant","phase":0.003}]}}
    ]}"#).unwrap();
    let unrelated = crate::test_motion::bank();
    with_warm_pose(&bank, |pool, job| {
        let mut full = job.instance.clone();
        let mut sparse = job.instance.clone();
        let expected = full.request_full_pose(&bank).unwrap().rotations.clone();
        let kept = sparse.evaluated_channels().unwrap().to_vec();
        assert_eq!(sparse.current_pose().rotation(8), None);
        assert!(sparse.request_pose(&bank, &[8, usize::MAX]).is_err());
        assert!(sparse.request_pose(&unrelated, &[8]).is_err());
        assert!(sparse.request_full_pose(&unrelated).is_err());
        assert_eq!(sparse.evaluated_channels(), Some(kept.as_slice()));
        assert_eq!(
            sparse.current_pose.rotations,
            job.instance.current_pose.rotations
        );
        assert_eq!(sparse.prev_pose.rotations, job.instance.prev_pose.rotations);

        for request in [&[8, 7, 8][..], &[8], &[]] {
            let view = sparse.request_pose(&bank, request).unwrap();
            for i in [5, 6, 7, 8] {
                assert_eq!(view.rotation(i), Some(expected[i]));
            }
            for i in [5, 6, 7, 8] {
                assert_eq!(
                    sparse.previous_pose().rotation(i),
                    full.previous_pose().rotation(i)
                );
            }
            assert_eq!(sparse.current_pose().rotation(12), None);
            assert_eq!(sparse.previous_pose().rotation(12), None);
            assert!(sparse.current_pose().full_rotations().is_none());
            assert_eq!(sparse.notify_serial(), full.notify_serial());
            assert_eq!(sparse.notifies(), full.notifies());
            assert_eq!(sparse.last_update, full.last_update);
            assert_eq!(sparse.last_evaluation, full.last_evaluation);
            assert_eq!(sparse.palette, full.palette);
        }
        assert_eq!(job.instance.current_pose().rotation(8), None);
        assert_eq!(sparse.request_full_pose(&bank).unwrap().rotations, expected);
        assert_eq!(
            sparse.previous_pose().full_rotations(),
            full.previous_pose().full_rotations()
        );

        job.instance.request_pose(&bank, &[8]).unwrap();
        assert_eq!(evaluate_pose_jobs(pool, std::slice::from_mut(job)), 0);
        assert_eq!(job.instance.current_pose().rotation(8), Some(expected[8]));
        job.reset = true;
        assert_eq!(evaluate_pose_jobs(pool, std::slice::from_mut(job)), 1);
        assert_eq!(job.instance.current_pose().rotation(8), None);
        assert_eq!(job.instance.evaluated_channels(), Some(kept.as_slice()));
    });
}

#[test]
fn read_requests_reject_unpublished_or_same_size_rebound_graphs() {
    let mut bank = bank();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 1);
    assert!(a.request_pose(&bank, &[0]).is_err());
    stack.tick(&context(&bank), &mut a);
    assert!(a.request_full_pose(&bank).is_ok());
    // A -> B -> A revisits the original generation without publishing a pose.
    let alternate = crate::test_motion::bank();
    stack.update(&context(&alternate), &mut a);
    stack.update(&context(&bank), &mut a);
    assert!(a.request_pose(&bank, &[0]).is_err());
    assert_eq!(a.previous_pose().rotation(0), None);
    assert!(a.current_pose().full_rotations().is_none());
    stack.evaluate(&context(&bank), &mut a);
    assert!(a.request_full_pose(&bank).is_ok());
    bank.set_evaluation_graph(br#"{"root":"rest","nodes":[{"id":"rest","op":"reference"}]}"#)
        .unwrap();
    stack.update(&context(&bank), &mut a);
    assert!(a.request_full_pose(&bank).is_err());
    stack.evaluate(&context(&bank), &mut a);
    assert!(a.request_pose(&bank, &[0]).unwrap().rotation(0).is_some());
}

#[test]
fn a_rebind_never_interprets_previous_bank_rotations_in_the_new_layout() {
    let mut old = bank();
    old.set_evaluation_graph(
        br#"{"root":"walk","nodes":[{"id":"walk","op":"sequence","clip":"walk_41"}]}"#,
    )
    .unwrap();
    let mut new = bank();
    new.set_evaluation_graph(br#"{"root":"rest","nodes":[{"id":"rest","op":"reference"}]}"#)
        .unwrap();
    with_warm_pose(&old, |_, job| {
        let mut expanded = job.instance.clone();
        let original = expanded.request_full_pose(&old).unwrap();
        assert_ne!(original.rotations[8], Quat::IDENTITY);
        for a in [&mut *job.instance, &mut expanded] {
            job.stack.tick(&context(&new), a);
            assert!(a.request_full_pose(&new).is_ok());
            assert_eq!(a.previous_pose().rotation(8), Some(Quat::IDENTITY));
            assert_eq!(a.current_pose().rotation(8), Some(Quat::IDENTITY));
        }
    });
}
