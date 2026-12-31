use super::*;
use glam::Vec4;

#[test]
fn transition_duration_is_frozen_at_entry_and_scales_with_pose_distance() {
    let bank = crate::test_motion::bank();
    let mut player = GraphPlayer::default();
    let mut pose = CompactPose::identity(1);
    let idle = PhysicsAnimFeedback {
        grounded: true,
        ..Default::default()
    };
    let run = PhysicsAnimFeedback {
        velocity: Vec3::Z * 4.,
        ..idle
    };
    player.advance(&bank, &idle, 0., &pose);
    pose.hip = Vec3::Y * -0.65;
    assert!(player.advance(&bank, &run, 0., &pose));
    player.fit_transition(&bank, None, Some(Vec3::Y * -0.05));
    assert_eq!(player.transition_weight(&bank), 0.);
    let speed = bank.graph.rules.max_blend_hip_speed_mps.unwrap();
    let duration = player.blend_duration;
    assert!(duration > bank.graph.rules.blend_s);
    for fps in [30., 60., 120., 144.] {
        let mut last = 0.;
        for i in 0..=(fps * duration).ceil() as u32 {
            player.time = i as f32 / fps;
            let w = player.transition_weight(&bank);
            assert!(w >= last && (w - last) * 0.6 * fps <= speed + 1e-4);
            last = w;
        }
        assert_eq!(last, 1.);
    }
    assert!(player.advance(&bank, &idle, 0., &pose));
    player.fit_transition(&bank, None, Some(pose.hip + Vec3::X * 0.01));
    assert_eq!(player.blend_duration, bank.graph.rules.blend_s);
}

#[test]
fn invalid_traversal_tracks_fail_before_movement() {
    let fixture = crate::test_motion::directory();
    let dir = fixture.path();
    let bank = MotionBank::load_from_dir(dir).unwrap();
    let profile = bank.profile.as_ref().unwrap();
    let valid = serde_json::to_value(&profile.actions["vault"].motion).unwrap();
    let load = || {
        Clip::load(
            &mut BankFiles::standalone(dir),
            "vault",
            bank.bone_names.len(),
            Some(profile),
        )
        .unwrap()
        .unwrap()
    };
    for (field, value) in [
        ("markers", serde_json::json!([0.7, 0.2])),
        (
            "contacts",
            serde_json::json!([[0.3, 0.2, 0.4, 0.5], null, null, null]),
        ),
        ("rate", serde_json::json!(0.0)),
    ] {
        let mut spec = valid.clone();
        spec[field] = value;
        assert!(
            Variant::new(
                "vault",
                load(),
                serde_json::from_value(spec).unwrap(),
                bank.fps
            )
            .is_err()
        );
    }
    let mut clip = load();
    clip.root.fill(Vec4::ZERO);
    assert!(
        Variant::new(
            "vault",
            clip,
            serde_json::from_value(valid).unwrap(),
            bank.fps
        )
        .is_err()
    );
}

#[test]
fn no_solver_step_preserves_contact_but_a_measured_gap_rearms_it() {
    let bank = crate::test_motion::bank();
    let mut player = GraphPlayer::default();
    let last = CompactPose::identity(bank.bone_names.len());
    let mut update = |peak, end| {
        player.advance(
            &bank,
            &PhysicsAnimFeedback {
                grounded: true,
                impact_impulse: peak,
                impact_end: end,
                ..Default::default()
            },
            1. / 120.,
            &last,
        )
    };
    assert!(update(3., Some(3.)));
    assert!(!update(0., None));
    assert!(!update(3., Some(3.)));
    assert!(!update(0., Some(0.)));
    assert!(update(3., Some(0.)));
    assert!(update(3., Some(3.)));
}

#[test]
fn sparse_traversal_interpolates_only_requested_joints_and_skips_inactive_hit() {
    let bank = crate::test_motion::bank();
    let player = GraphPlayer {
        time: 0.16,
        hit_weight: 0.75,
        ..Default::default()
    };
    let sample = TraversalSample {
        action: AnimState::DOUBLE_JUMP,
        clip_id: None,
        frame: 3.375,
    };
    let evaluate = |demand| {
        let mut pose = CompactPose::identity(bank.bone_names.len());
        bank.graph.sample_action(sample, &mut pose, demand);
        GraphPlayer::double_jump(player.time, &bank, &mut pose, demand);
        GraphPlayer::apply_hit(player.hit_weight, &bank, &mut pose, demand);
        pose
    };
    let dense = evaluate(Default::default());
    let demand = crate::BoneDemand::sparse(&[0, 1, 13, 14]);
    let sparse = evaluate(demand);
    assert_eq!(sparse.hip, dense.hip);
    assert_ne!(dense.rotations[bank.graph.chest.unwrap()], Quat::IDENTITY);
    assert_ne!(
        dense.rotations[bank.leg_ik_bones[3].unwrap()],
        Quat::IDENTITY
    );
    for (i, &actual) in sparse.rotations.iter().enumerate() {
        let expected = if demand.contains(i) {
            dense.rotations[i]
        } else {
            Quat::IDENTITY
        };
        assert_eq!(actual, expected, "bone {i}");
    }
}

#[test]
fn movement_selects_traversal_then_landing_with_independent_hit_layer() {
    let bank = crate::test_motion::bank();
    assert!(bank.graph.jump.is_some() && bank.graph.variants.len() == 4);
    let mut player = GraphPlayer::default();
    let pose = bank.poses[0];
    let mut last = CompactPose {
        rotations: bank.pose_rotations(0).to_vec(),
        values: Default::default(),
        hip: pose.hip,
    };
    let mut feedback = PhysicsAnimFeedback {
        traversal: Some(crate::TraversalPose::test_vault(0.5)),
        ..Default::default()
    };
    for (expected, grounded, velocity, jumps, phase, landed) in [
        (AnimState::IDLE, true, Vec3::ZERO, 0, None, false),
        (AnimState::WALK, true, Vec3::Z, 0, None, false),
        (AnimState::RUN, true, Vec3::Z * 3., 0, None, false),
        (AnimState::JUMP, false, Vec3::Y * 4., 1, None, false),
        (AnimState::DOUBLE_JUMP, false, Vec3::Y * 4., 2, None, false),
        (AnimState::FALL, false, -Vec3::Y * 2., 2, None, false),
        (AnimState::LAND, true, Vec3::Z, 0, None, true),
        (AnimState::LAND, true, Vec3::Z, 0, None, false),
        (AnimState::VAULT, false, Vec3::Z * 4., 0, Some(0.5), false),
    ] {
        let feedback = PhysicsAnimFeedback {
            grounded,
            velocity,
            jumps,
            traversal: phase.map(crate::TraversalPose::test_vault),
            landed,
            ..Default::default()
        };
        player.advance(&bank, &feedback, 0.1, &last);
        assert_eq!(player.state, expected);
        if let Some(sample) = player.traversal_sample(&bank, &feedback) {
            bank.graph
                .sample_action(sample, &mut last, Default::default());
        }
        assert!(last.rotations.iter().all(|q| q.is_normalized()));
    }
    feedback.impact_impulse = 8.;
    assert!(player.advance(&bank, &feedback, 0.12, &last));
    assert_eq!(player.state, AnimState::VAULT);
    assert!(player.hit_weight > 0.);
    let before = last.clone();
    GraphPlayer::apply_hit(player.hit_weight, &bank, &mut last, Default::default());
    let chest = bank.graph.chest.unwrap();
    assert_ne!(last.rotations[chest], before.rotations[chest]);
    assert_eq!(last.rotations[0], before.rotations[0]);
    assert!(!player.advance(&bank, &feedback, 1., &last));
    assert_eq!(player.hit_weight, 0.);
    feedback = PhysicsAnimFeedback {
        grounded: true,
        landed: true,
        ..Default::default()
    };
    player.advance(&bank, &feedback, 0.02, &last);
    assert_eq!(player.state, AnimState::LAND);
    feedback.landed = false;
    player.advance(&bank, &feedback, 1., &last);
    assert_eq!(player.state, AnimState::IDLE);
}

#[test]
fn custom_anim_states_intern_and_deserialize_openly() {
    let swim_a = AnimState::from_name("swim_underwater");
    let swim_b: AnimState = serde_json::from_str("\"swim_underwater\"").unwrap();
    assert_eq!(swim_a, swim_b);
    assert_eq!(swim_a.name(), "swim_underwater");
    assert!(swim_a.id() >= AnimState::FIRST_CUSTOM);
    assert_eq!(
        serde_json::from_str::<AnimState>("\"double_jump\"").unwrap(),
        AnimState::DOUBLE_JUMP
    );
}
