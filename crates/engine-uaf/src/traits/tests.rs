use super::*;
use crate::test_motion::bank as motion_bank;
use crate::warping::{WarpMode, WarpWindow};

#[test]
fn mirrored_sampling_swaps_pairs_and_reflects_the_interpolated_pose_once() {
    let mut bank = motion_bank();
    let names = ["arm_l", "arm_r", "spine"].map(String::from);
    bank.mirror_table = crate::MirrorBoneTable::from_bone_names(&names);
    bank.poses[0].hip = Vec3::ZERO;
    bank.poses[1].hip = Vec3::new(2., 4., 6.);
    let stride = bank.bone_names.len();
    bank.pose_rotations[..3].copy_from_slice(&[Quat::IDENTITY; 3]);
    bank.pose_rotations[stride..stride + 3].copy_from_slice(&[
        Quat::from_rotation_x(0.4),
        Quat::from_rotation_y(0.8),
        Quat::from_rotation_z(1.2),
    ]);
    let mut pose = CompactPose::identity(3);
    sample_pose(&bank, 0, 1, 0.5, true, &mut pose, Default::default());
    assert_eq!(pose.hip, Vec3::new(-1., 2., 3.));
    let expected = [
        Quat::from_rotation_y(-0.4),
        Quat::from_rotation_x(0.2),
        Quat::from_rotation_z(-0.6),
    ];
    for (q, want) in pose.rotations.iter().zip(expected) {
        assert!(q.abs_diff_eq(want, 1e-6));
    }

    // Arm 0 needs source 1 from both bank frames, even when destination 1 is absent.
    let mut sparse = CompactPose::identity(3);
    let sentinel = Quat::from_rotation_x(-1.4);
    sparse.rotations.fill(sentinel);
    sample_pose(
        &bank,
        0,
        1,
        0.5,
        true,
        &mut sparse,
        crate::BoneDemand::sparse(&[0, 2]),
    );
    assert_eq!(sparse.hip, pose.hip);
    assert_eq!(
        sparse.rotations,
        [pose.rotations[0], sentinel, pose.rotations[2]]
    );
}

fn grounded_context(bank: &MotionBank) -> UafEvalContext<'_> {
    UafEvalContext {
        dt: 1. / 60.,
        world_pos: DVec3::ZERO,
        world_rot: Quat::IDENTITY,
        mesh_to_world: Quat::IDENTITY,
        trajectory: Default::default(),
        warp_targets: &[],
        physics: PhysicsAnimFeedback {
            grounded: true,
            ..Default::default()
        },
        bank,
        leg_bone_lengths: [[0.42, 0.42]; 2],
    }
}

#[test]
fn sparse_modifiers_preserve_inactive_joints_and_always_adjust_hips() {
    let bank = motion_bank();
    let mut ctx = grounded_context(&bank);
    ctx.physics.ground_height_offset = 0.003;
    let n = bank.bone_names.len();
    let mut dense = UafInstance::new(EntityId::new(1, 1), n, 0.2, true);
    let demand = crate::BoneDemand::sparse(&[0, 1, 2, 5, 6, 13, 14]);
    let hip = dense.current_pose.hip;
    let (offset, bend) = FootIkTrait::adjustments(&ctx, &dense);
    assert!(bend.is_none());
    assert_eq!(hip + offset, hip + Vec3::Y * 0.003);
    dense.current_pose.hip += offset;
    assert!(
        dense
            .current_pose
            .rotations
            .iter()
            .all(|&q| q == Quat::IDENTITY)
    );

    ctx.physics.ground_height_offset = 0.12;
    dense.graph.hit_weight = 0.7;
    let inertia = InertializationTrait::default();
    dense.bind_inertialization(true);
    dense
        .current_pose
        .rotations
        .fill(Quat::from_rotation_x(0.2));
    dense.prev_pose.rotations.fill(Quat::from_rotation_y(0.1));
    dense.current_pose.hip += Vec3::Z * 0.1;
    inertia.cut(&bank, &mut dense, 1);
    assert!(inertia.advance(0.05, &mut dense));
    dense.current_pose = CompactPose::identity(n);
    dense.clip_time_s = 0.3;
    let mut sparse = dense.clone();
    let sentinel = Quat::from_rotation_y(-0.7);
    for (i, q) in sparse.current_pose.rotations.iter_mut().enumerate() {
        if !demand.contains(i) {
            *q = sentinel;
        }
    }
    inertia.apply(&mut dense, Default::default());
    inertia.apply(&mut sparse, demand);
    let before = dense.current_pose.clone();
    assert_ne!(before.rotations[1], Quat::IDENTITY);
    assert_ne!(before.hip.z, 0.);
    for (actor, requested) in [(&mut dense, Default::default()), (&mut sparse, demand)] {
        let (offset, bend) = FootIkTrait::adjustments(&ctx, actor);
        actor.current_pose.hip += offset;
        FootIkTrait::adjust_legs(
            ctx.bank,
            ctx.leg_bone_lengths,
            bend.unwrap(),
            &mut actor.current_pose,
            requested,
        );
        UpperBodyOverlayTrait::apply_wave(
            ctx.bank,
            UpperBodyOverlayTrait::wave(actor),
            &mut actor.current_pose,
            requested,
        );
    }
    assert_ne!(dense.current_pose.hip, before.hip);
    assert_eq!(sparse.current_pose.hip, dense.current_pose.hip);
    for i in [6, 10, 14, 18] {
        assert_ne!(dense.current_pose.rotations[i], before.rotations[i]);
    }
    for (i, &actual) in sparse.current_pose.rotations.iter().enumerate() {
        let expected = if demand.contains(i) {
            dense.current_pose.rotations[i]
        } else {
            sentinel
        };
        assert_eq!(actual, expected, "bone {i}");
    }
}

#[test]
fn inertial_cuts_reuse_unique_offsets_and_preserve_a_live_checkpoint() {
    use super::inertialization::{Offsets, Residual};
    use std::sync::Arc;

    #[track_caller]
    fn capture(actor: &UafInstance) -> &Arc<[Residual]> {
        let Offsets::Captured(offsets) = &actor.hermite else {
            panic!("missing inertial capture")
        };
        offsets
    }

    let mut bank = motion_bank();
    let stack = TraitStack::default();
    let mut actor = UafInstance::new_layer(EntityId::new(6, 1), 0., false);
    actor.desired_clip_range = bank.sample_range_by_prefix("walk");
    stack.tick(&grounded_context(&bank), &mut actor);
    assert!(matches!(actor.hermite, Offsets::Ready));
    let clip = bank.sample_range_by_prefix("run").unwrap();
    let source = actor.current_pose.clone();
    let inertia = &stack.inertialization;
    inertia.cut(&bank, &mut actor, clip.start);
    let mut checkpoint = actor.clone();
    let held = capture(&checkpoint);
    assert!(Arc::ptr_eq(held, capture(&actor)));
    assert_eq!(held.len(), bank.bone_names.len() + 1);
    inertia.cut(&bank, &mut actor, clip.start + 1);
    let replacement = capture(&actor);
    assert!(!Arc::ptr_eq(held, replacement));
    let storage = replacement.as_ptr();
    inertia.cut(&bank, &mut actor, clip.start + 2);
    let reused = capture(&actor);
    assert_eq!(storage, reused.as_ptr());
    assert!(actor.can_restore(&checkpoint));
    sample_pose(
        &bank,
        clip.start,
        clip.start,
        0.,
        false,
        &mut checkpoint.current_pose,
        Default::default(),
    );
    inertia.apply(&mut checkpoint, Default::default());
    assert!(source.hip.abs_diff_eq(checkpoint.current_pose.hip, 1e-6));
    for (q, expected) in checkpoint
        .current_pose
        .rotations
        .iter()
        .zip(&source.rotations)
    {
        assert!(q.dot(*expected).abs() > 1. - 1e-6);
    }
    let retired = Arc::downgrade(reused);
    bank.set_evaluation_graph(
        br#"{"root":"stride","nodes":[{"id":"stride","op":"motion_match"}]}"#,
    )
    .unwrap();
    stack.tick(&grounded_context(&bank), &mut actor);
    assert!(retired.upgrade().is_none());
    assert!(!actor.can_restore(&checkpoint));
    let next = clip.start + 8;
    inertia.cut(&bank, &mut actor, next);
    assert_eq!(actor.current_sample, next);
    assert!(actor.reselect_history.contains(&next));
    assert!(matches!(actor.hermite, Offsets::Disabled));
    assert!(!inertia.advance(0., &mut actor));
}

#[test]
fn uaf_motion_matching_cubic_hermite_skew_warp_and_ik_on_generated_bank() {
    let bank = motion_bank();
    for (range, name) in bank.clips() {
        if !range.is_empty() {
            assert_eq!(bank.clip_range_of(range.start), *range);
            assert_eq!(bank.clip_range_of(range.end - 1), *range);
            assert!(bank.sample_range_by_prefix(name).is_some());
        }
    }
    assert!(bank.sample_range_by_prefix("missing-style").is_none());
    assert_eq!(bank.bone_names.len(), 21);
    assert!(bank.poses.len() >= 4000);
    assert!(bank.kd_tree.is_some());
    assert_eq!(bank.cumulative_root_xz.len(), bank.poses.len());
    assert_eq!(bank.mirror_table.paired_bone.len(), bank.bone_names.len());
    assert_eq!(bank.upper_body_mask.weights.len(), bank.bone_names.len());

    // Verify Cubic Hermite boundary conditions: W0(0)=1, W1(0)=0, W0(D)=0, W1(D)=0
    let (w0_start, w1_start) = InertializationTrait::hermite_weights(0.0, 0.22);
    let (w0_end, w1_end) = InertializationTrait::hermite_weights(0.22, 0.22);
    assert!((w0_start - 1.0).abs() < 1e-6 && w1_start.abs() < 1e-6);
    assert!(w0_end.abs() < 1e-6 && w1_end.abs() < 1e-6);

    // Verify analytic 2-Bone Leg IK bends knee proportionally when crouching / uneven terrain
    let (dt_crouch, dk_crouch) = FootIkTrait::solve_two_bone_knee_delta(0.42, 0.42, 0.14);
    assert!(dk_crouch > 0.1 && dt_crouch < -0.05);

    let mut warper = MotionWarpingTrait::default();
    warper
        .windows
        .push(WarpWindow::new("VaultApex", 0.0, 0.5, WarpMode::SkewWarp));
    let stack = TraitStack::default_locomotion(warper);
    let mut inst = UafInstance::new(EntityId::new(1, 1), bank.bone_names.len(), 0.0, true);
    let target = WarpTarget::new("VaultApex", DVec3::new(0.0, 1.2, 2.0), Quat::IDENTITY);

    let mut ctx = grounded_context(&bank);
    ctx.dt = 1. / 30.;
    ctx.warp_targets = std::slice::from_ref(&target);
    ctx.physics.ground_height_offset = 0.05;
    let rm = stack.tick(&ctx, &mut inst);
    assert!(rm.translation.y > 0.0);
    assert!(rm.translation.z > 0.0);
}

#[test]
fn uaf_walk_and_run_cycles_advance_continuously_with_alternating_leg_motion() {
    let bank = motion_bank();
    let stack = TraitStack::default();
    let mut ctx = grounded_context(&bank);
    ctx.dt = 1. / 30.;

    for style in [
        "run",
        "walk",
        "jog-left",
        "walk-left",
        "strafe-left",
        "strafe-right",
        "backward",
        "slow-walk",
    ] {
        let range = bank
            .sample_range_by_prefix(style)
            .unwrap_or_else(|| panic!("missing {style} range"));

        for &phase in &[0.2f32, 1.9, 3.7, 5.4] {
            let mut inst =
                UafInstance::new(EntityId::new(1, 1), bank.bone_names.len(), phase, false);
            inst.desired_clip_range = Some(range.clone());

            let mut recent_window: Vec<usize> = Vec::with_capacity(240);
            let mut rknee_min = f32::MAX;
            let mut rknee_max = 0.0f32;
            let mut lknee_min = f32::MAX;
            let mut lknee_max = 0.0f32;

            for tick in 0..240 {
                stack.tick(&ctx, &mut inst);
                recent_window.push(inst.current_sample);
                if tick >= 120 {
                    let rk_idx = bank.leg_ik_bones[1].expect("right knee bone");
                    let lk_idx = bank.leg_ik_bones[3].expect("left knee bone");
                    let rk = (2.0
                        * inst.current_pose.rotations[rk_idx]
                            .w
                            .abs()
                            .clamp(0.0, 1.0)
                            .acos())
                    .to_degrees();
                    let lk = (2.0
                        * inst.current_pose.rotations[lk_idx]
                            .w
                            .abs()
                            .clamp(0.0, 1.0)
                            .acos())
                    .to_degrees();
                    rknee_min = rknee_min.min(rk);
                    rknee_max = rknee_max.max(rk);
                    lknee_min = lknee_min.min(lk);
                    lknee_max = lknee_max.max(lk);
                }
            }
            let tail_unique: std::collections::HashSet<usize> =
                recent_window[120..].iter().copied().collect();
            assert!(
                tail_unique.len() >= 45,
                "{style} (phase={phase}) froze after clip boundary! Only {} distinct frames in ticks 120..240",
                tail_unique.len()
            );
            assert!(
                (rknee_max - rknee_min) >= 22.0 && (lknee_max - lknee_min) >= 22.0,
                "{style} (phase={phase}) knee swing stalled in ticks 120..240: R={:.1}..{:.1}, L={:.1}..{:.1}",
                rknee_min,
                rknee_max,
                lknee_min,
                lknee_max
            );
        }
    }
}

#[test]
fn simultaneous_crowds_spread_over_whole_period_without_delaying_resets() {
    const N: usize = 1150;
    for stride in [1, 4, 7] {
        for period in [2usize, 4] {
            let dt = 1. / 60.;
            let interval = period as f32 * dt;
            let mut pool = vec![PoseCadence::default(); N];
            for frame in 0..=96 {
                let force = frame % 48 == 0;
                let mut due = 0;
                for (i, rate) in pool.iter_mut().enumerate() {
                    let (step, alpha) = rate.tick(dt, interval, i as u32 * stride, force);
                    assert!((0.0..=1.).contains(&alpha));
                    if force {
                        assert_eq!(alpha, 1.);
                    }
                    if let Some(delta) = step {
                        assert!(delta > 0. && delta <= interval + 1e-6);
                        due += 1;
                    }
                }
                if force {
                    assert_eq!(due, N);
                } else {
                    assert!(
                        due.abs_diff(N / period) <= 7,
                        "period {period}, stride {stride}, frame {frame}, due {due}"
                    );
                }
            }
        }
    }
}

#[test]
fn cadence_carried_error_survives_variable_rate_pauses_and_hitches() {
    let mut rate = PoseCadence::default();
    let mut sum = 0.;
    let mut clock = 0.;
    let target = 1. / 15.;
    for i in 0..1200 {
        let dt = match i % 121 {
            0 => 0.16,
            1 => 0.,
            2..=18 => 1. / 48.,
            19..=72 => 1. / 120.,
            _ => 1. / 144.,
        };
        let (step, alpha) = rate.tick(dt, target, 27, false);
        if dt >= target {
            assert_eq!(alpha, 1.);
            assert!(step.is_some());
        }
        if dt == 0. {
            assert!(step.is_none());
        }
        clock += dt as f64;
        if let Some(delta) = step {
            sum += delta as f64;
        }
        assert!((clock - sum).abs() <= target as f64 + 1e-5);
    }
    let (step, alpha) = rate.tick(0., target, 27, true);
    assert_eq!(alpha, 1.);
    assert!((clock - sum - step.unwrap() as f64).abs() < 1e-5);
    // Zero interval always ticks immediately without throttling lag.
    let (zero_step, zero_alpha) = rate.tick(1. / 60., 0., 27, false);
    assert_eq!(zero_alpha, 1.);
    assert!((zero_step.unwrap() - 1. / 60.).abs() < 1e-6);
}

#[test]
fn cadence_advances_continuously_across_variable_dt_and_tier_shrinks() {
    let var_dts = [0.013f32, 0.018, 0.015, 0.011, 0.021, 0.016, 0.014, 0.019];
    let mut rate = PoseCadence::default();
    let mut sim_t = 0.0f32;
    let mut t_prev = 0.0f32;
    let mut t_curr = 0.0f32;
    let mut prev_disp: Option<f32> = None;

    for f in 0..320 {
        let dt = var_dts[f % var_dts.len()];
        let iv = match f {
            0..80 => 1.0 / 15.0,
            80..160 => 1.0 / 30.0,
            160..240 => 0.0,
            _ => 1.0 / 30.0,
        };
        let (step, alpha) = rate.tick(dt, iv, 42, false);
        assert!((0.0..=1.0).contains(&alpha));
        if let Some(delta) = step {
            sim_t += delta;
            t_prev = t_curr;
            t_curr = sim_t;
        }
        let disp = t_prev + alpha * (t_curr - t_prev);
        if f > 8
            && let Some(prev) = prev_disp
        {
            let adv = disp - prev;
            assert!(
                adv >= -1e-5 && adv <= dt * 1.60 + 1e-4,
                "frame {f} (iv={iv:.3}, dt={dt:.4}) display jump out of bounds: adv={adv:.4} ({:.2}x dt)",
                adv / dt
            );
        }
        // Verify smooth wake-up from 30 Hz -> Full does not snap immediately on frame 160.
        if f == 160 {
            assert!(
                alpha < 0.99,
                "warm 30 Hz -> Full transition must catch up smoothly instead of snapping alpha to 1.0"
            );
        }
        prev_disp = Some(disp);
    }
    // After settling at Full rate and finishing catch-up, zero-lag display holds.
    let mut wake = PoseCadence::default();
    for _ in 0..10 {
        let _ = wake.tick(1.0 / 120.0, 1.0 / 30.0, 7, false);
    }
    let mut caught_up = false;
    for _ in 0..12 {
        let (step, alpha) = wake.tick(1.0 / 120.0, 0.0, 7, false);
        if step.is_some() && alpha == 1.0 {
            caught_up = true;
            break;
        }
    }
    assert!(
        caught_up,
        "warm 30 Hz -> Full catch-up must converge to alpha=1.0 within 100 ms"
    );
}
