use super::*;
use crate::{PhysicsAnimFeedback, SkeletonBankBinding, TraitStack, UafEvalContext, UafInstance};
use engine_core::EntityId;
use glam::{DVec3, Mat4, Quat};
use std::cell::RefCell;

fn skeleton(bank: &MotionBank, n: usize) -> SkeletonAsset {
    SkeletonAsset {
        name: format!("rig-{n}"),
        joint_names: bank.bone_names[..n].to_vec(),
        parents: (0..n as u16).map(|i| i.checked_sub(1)).collect(),
        bind_local_transforms: vec![Mat4::IDENTITY; n],
        inverse_bind_matrices: vec![Mat4::IDENTITY; n],
    }
}

fn assert_same_pose(actual: &UafInstance, expected: &UafInstance) {
    assert_eq!(actual.entity, expected.entity);
    assert_eq!(actual.last_update, expected.last_update);
    assert_eq!(actual.last_evaluation, expected.last_evaluation);
    assert_eq!(actual.notify_serial(), expected.notify_serial());
    assert_eq!(actual.notifies(), expected.notifies());
    assert_eq!(actual.current_sample, expected.current_sample);
    assert_eq!(actual.sample_fraction, expected.sample_fraction);
    assert_eq!(actual.evaluated_channels(), expected.evaluated_channels());
    assert_eq!(actual.current_pose().hip(), expected.current_pose().hip());
    assert_eq!(actual.previous_pose().hip(), expected.previous_pose().hip());
    for j in 0..actual.current_pose.rotations.len() {
        assert_eq!(
            actual.current_pose().rotation(j),
            expected.current_pose().rotation(j)
        );
        assert_eq!(
            actual.previous_pose().rotation(j),
            expected.previous_pose().rotation(j)
        );
    }
    assert_eq!(actual.palette, expected.palette);
}

#[test]
fn mixed_graphs_and_plans_preserve_actor_clocks_publication_and_first_leader() {
    const N: usize = 144;
    let pool = WorkerPool::new("mixed-animation", 2);
    let mut idle = crate::test_motion::bank();
    idle.kd_tree = None; // An unindexed loop needs no actor-local foot history.
    let mut walk = crate::test_motion::bank();
    walk.set_evaluation_graph(
        br#"{"root":"walk","nodes":[
        {"id":"walk","op":"sequence","clip":"walk_41",
         "timeline":{"notifies":[{"name":"step","phase":0.006}]}}
    ]}"#,
    )
    .unwrap();
    let a = skeleton(&idle, 5);
    let b = skeleton(&idle, 4);
    let idle_a = SkeletonBankBinding::build(&a, &idle);
    let walk_a = SkeletonBankBinding::build(&a, &walk);
    let idle_b = SkeletonBankBinding::build(&b, &idle);
    let stack = TraitStack::default();
    let mut actors = (0..N as u32)
        .map(|id| {
            let mut actor =
                UafInstance::new(EntityId::new(id, 1), idle.bone_names.len(), 0., false);
            actor.desired_clip_range = idle.sample_range_by_prefix("idle");
            actor
        })
        .collect::<Vec<_>>();
    let mut reference = actors.clone();
    let [mut jobs, mut serial] = [&mut actors, &mut reference].map(|actors| {
        actors
            .iter_mut()
            .map(|instance| {
                let role = instance.entity.index % 6;
                let (bank, skeleton, binding) = match role {
                    1 => (&walk, &a, &walk_a),
                    4 | 5 => (&idle, &b, &idle_b),
                    _ => (&idle, &a, &idle_a),
                };
                PoseJob {
                    ctx: UafEvalContext {
                        dt: 1. / 60.,
                        world_pos: DVec3::ZERO,
                        world_rot: Quat::IDENTITY,
                        mesh_to_world: Quat::IDENTITY,
                        trajectory: Default::default(),
                        warp_targets: &[],
                        bank,
                        leg_bone_lengths: [[0.42; 2]; 2],
                        physics: PhysicsAnimFeedback {
                            grounded: true,
                            ..Default::default()
                        },
                    },
                    instance,
                    skeleton,
                    binding,
                    stack: &stack,
                    interval: 0.,
                    reset: false,
                    force_full_skeleton: role == 2,
                    bone_lod: 1,
                    mover_active: true,
                }
            })
            .collect::<Vec<_>>()
    });

    // Observe one worker's actual execution, then verify its callers never see
    // that ordering. Group A/far, walk/far, A/exact and B/far are interleaved.
    let order = RefCell::new(Vec::new());
    let initial = WORKER.with_borrow_mut(|worker| {
        worker.batch(&mut jobs, 0..N, |worker, job| {
            order.borrow_mut().push(job.instance.entity.index);
            worker.run(job)
        })
    });
    let mut expected = (0..N as u32).collect::<Vec<_>>();
    let group = |id: u32| [0, 1, 2, 0, 3, 3][(id % 6) as usize];
    for window in expected.chunks_mut(WINDOW) {
        let mut first = [u32::MAX; 4];
        for &id in window.iter() {
            first[group(id)] = first[group(id)].min(id);
        }
        window.sort_by_key(|&id| first[group(id)]);
    }
    assert_eq!(order.into_inner(), expected);

    // Reuse scratch with a new first group and a small tail, then grow again.
    for (frame, len) in [N, N, N, 5, N].into_iter().enumerate() {
        let mut followers = vec![false; len];
        let mut evaluations = initial;
        if frame == 1 {
            evaluations = evaluate_pose_jobs(&pool, &mut jobs);
        } else if frame > 1 {
            let mut first = HashMap::new();
            let mut published = 0;
            evaluations = PoseJob::evaluate_crowd(&pool, &mut jobs[..len], |i, job, leader| {
                assert_eq!(i, published);
                published += 1;
                let previous = &serial[i].instance;
                assert_eq!(job.instance.entity, previous.entity);
                assert_eq!(job.instance.palette, previous.palette);
                let rig = match previous.entity.index % 6 {
                    0 | 3 => 0,
                    4 | 5 => 1,
                    _ => {
                        assert_eq!(leader, None);
                        return;
                    }
                };
                // At 30 fps every 60 Hz step is exactly half a sample. The
                // five actors that ran while the rest slept lead new groups.
                let actor = &job.instance;
                let key = (rig, actor.current_sample, actor.sample_fraction.to_bits());
                let expected = first.entry(key).or_insert(i);
                assert_eq!(leader, (*expected != i).then_some(*expected));
                followers[i] = leader.is_some();
            });
            assert_eq!(published, len);
            assert!(followers.contains(&true));
        }
        let mut expected = 0;
        for (i, job) in serial[..len].iter_mut().enumerate() {
            expected += evaluate_pose_jobs(&pool, std::slice::from_mut(job));
            let actual = &jobs[i].instance;
            assert_same_pose(actual, job.instance);
            assert_eq!(
                actual.solved_joints,
                if followers[i] {
                    0
                } else {
                    job.instance.solved_joints
                }
            );
        }
        assert_eq!(evaluations, expected);
        if frame == 0 {
            assert_eq!(jobs[0].instance.solved_joints, 3);
            assert_eq!(jobs[2].instance.solved_joints, 5);
        }
        jobs.rotate_left(1);
        serial.rotate_left(1);
    }
    assert!(
        jobs.iter()
            .filter(|j| j.instance.entity.index % 6 == 1)
            .all(|j| j.instance.notify_serial() > 0)
    );

    // The next scene can have no distant actors for an arbitrary duration.
    let scratch = CROWD.take().expect("used a crowd leader table");
    assert!(scratch.solves.capacity() > 0);
    CROWD.set(Some(scratch));
    assert_eq!(
        PoseJob::evaluate_crowd(&pool, &mut [], |_, _, _| panic!("published empty crowd")),
        0
    );
    assert!(CROWD.take().is_none());
}
