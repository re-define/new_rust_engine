//! Integration tests for UE6 UAFWarping triad, bounded BlendStack overflow, InjectionSite
//! lifecycle, standalone ChooserTable, ContinuingPoseBiasCurve, and two-actor alignment.

use super::*;
use crate::{
    ActorAlignState, ChooserColumn, ChooserEvalContext, ChooserRow, ChooserTable,
    ContinuingPoseBiasCurve, MAX_BLEND_STACK_LAYERS, MotionMatchingTrait, OffsetRootBoneConfig,
    OffsetRootBoneTrait, OffsetRootMode, solve_two_actor_interaction_alignment,
};
use glam::{DVec3, Quat, Vec3};

#[test]
fn uaf_warping_triad_offset_root_steering_and_strafe_warping() {
    let mut bank = bank();
    let clip_a = bank.clips()[0].1.clone();
    let json = format!(
        r#"{{
            "root": "strafe",
            "nodes": [
                {{ "id": "base", "op": "sequence", "clip": "{clip_a}" }},
                {{
                    "id": "steer",
                    "op": "steering",
                    "input": "base",
                    "min_root_motion_scale": 0.5,
                    "max_root_motion_scale": 1.5,
                    "look_ahead_index": 1,
                    "angular_stiffness": 12.0,
                    "max_additive_yaw_rate_rad": 8.0
                }},
                {{
                    "id": "offset",
                    "op": "offset_root_bone",
                    "input": "steer",
                    "mode": "accumulate",
                    "max_translation_offset": 0.5,
                    "max_yaw_offset_rad": 0.785,
                    "teleport_reset_dist": 2.0
                }},
                {{
                    "id": "strafe",
                    "op": "strafe_warping",
                    "input": "offset",
                    "max_pelvis_twist_rad": 0.785,
                    "min_speed": 0.2,
                    "spine_compensation": 1.0
                }}
            ]
        }}"#
    );
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    let stack = TraitStack::default();
    let mut inst = actor(&bank, 21);
    let mut ctx = context(&bank);
    ctx.dt = 1.0 / 60.0;
    // Future trajectory faces +45 deg right; lateral velocity strafes right (+X) while aiming +Z.
    ctx.trajectory.points[1].facing_dir = Vec3::new(0.707, 0.0, 0.707);
    ctx.physics.velocity = Vec3::new(2.0, 0.0, 2.0); // +45 deg strafe

    // Tick 1: initializes OffsetRootBone & runs Steering + StrafeWarping.
    let root = stack.tick(&ctx, &mut inst);
    assert!(
        root.yaw_delta > 0.01,
        "SteeringTrait should steer yaw toward +45 deg future heading, got {}",
        root.yaw_delta
    );
    assert!(inst.offset_root.initialized);
    // StrafeWarping twists root pelvis (+Y) and counter-rotates spine (-Y) to preserve aim lock.
    let net_upper = (inst.current_pose.rotations[0] * inst.current_pose.rotations[1]).normalize();
    let net_fwd = net_upper * Vec3::Z;
    assert!(
        net_fwd.z > 0.7,
        "spine counter-rotation should keep upper-body facing forward, got {net_fwd:?}"
    );

    // Tick 2: capsule jitters +0.2 m while authored root stays small -> OffsetRoot accumulates.
    ctx.world_pos = DVec3::new(0.2, 0.0, 0.0);
    stack.tick(&ctx, &mut inst);
    assert!(
        inst.offset_root.translation_offset.length() > 0.05
            && inst.offset_root.translation_offset.length() <= 0.501
    );

    // Tick 3: Interpolate mode smoothly decays accumulated offset toward zero.
    let before_decay = inst.offset_root.translation_offset.length();
    let interp_cfg = OffsetRootBoneConfig {
        mode: OffsetRootMode::Interpolate,
        ..Default::default()
    };
    OffsetRootBoneTrait::update_and_apply(&interp_cfg, &ctx, &mut inst);
    assert!(inst.offset_root.translation_offset.length() < before_decay);

    // Tick 4: Teleport discontinuity (> 2.0 m) resets OffsetRootBone cleanly to zero.
    ctx.world_pos = DVec3::new(10.0, 0.0, 0.0);
    stack.tick(&ctx, &mut inst);
    assert_eq!(inst.offset_root.translation_offset, Vec3::ZERO);
    assert_eq!(inst.offset_root.yaw_offset, 0.0);
}

#[test]
fn blend_stack_overflow_collapses_into_dead_blend_and_injection_site_lifecycle() {
    let mut bank = bank();
    let clip_a = bank.clips()[0].1.clone();
    let clip_b = bank.clips()[1].1.clone();
    let json = format!(
        r#"{{
            "root": "inject",
            "nodes": [
                {{ "id": "base", "op": "sequence", "clip": "{clip_a}" }},
                {{
                    "id": "stack",
                    "op": "blend_stack",
                    "base": "base",
                    "max_active_layers": 4,
                    "actions": {{
                        "act": {{
                            "blend_in_s": 0.25,
                            "blend_out_s": 0.2,
                            "graph": {{
                                "root": "s",
                                "nodes": [{{ "id": "s", "op": "sequence", "clip": "{clip_b}" }}]
                            }}
                        }}
                    }}
                }},
                {{
                    "id": "inject",
                    "op": "injection_site",
                    "input": "stack",
                    "site": "montage_slot",
                    "blend_in_s": 0.12,
                    "blend_out_s": 0.15
                }}
            ]
        }}"#
    );
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    let graph = bank.graph.evaluation();
    let stack = TraitStack::default();
    let mut inst = actor(&bank, 22);
    let mut ctx = context(&bank);
    ctx.dt = 1.0 / 30.0;

    // 1. Push 6 overlapping layers onto BlendStack (cap = MAX_BLEND_STACK_LAYERS = 4).
    for _ in 0..6 {
        graph.push_layer(&mut inst, "stack", "act").unwrap();
        stack.tick(&ctx, &mut inst);
    }
    let live_layers = graph.layers(&inst).count();
    assert!(
        live_layers <= MAX_BLEND_STACK_LAYERS,
        "BlendStack must cap live layers at {}, got {live_layers}",
        MAX_BLEND_STACK_LAYERS
    );
    assert!(
        inst.current_pose
            .rotations
            .iter()
            .all(|q| q.is_normalized())
    );

    // 2. Named runtime InjectionSite: mount clip -> checkpoint -> eject with DeadBlend -> rollback.
    let inj_id = graph
        .inject_clip(&mut inst, "montage_slot", &clip_b, &bank, true, Some(0.1))
        .unwrap();
    for _ in 0..4 {
        stack.tick(&ctx, &mut inst);
    }
    let active = graph.active_injection(&inst, "montage_slot").unwrap();
    assert_eq!(active.id, inj_id);
    assert_eq!(active.clip_name, Some(clip_b.as_str()));
    assert!(active.weight > 0.5 && !active.leaving);

    let snapshot = inst.clone();
    assert!(graph.eject_site(&mut inst, "montage_slot", Some(0.12)));
    // During DeadBlend decay after ejection, site remains briefly live and produces valid rotations.
    stack.tick(&ctx, &mut inst);
    assert!(
        inst.current_pose
            .rotations
            .iter()
            .all(|q| q.is_normalized())
    );
    for _ in 0..8 {
        stack.tick(&ctx, &mut inst);
    }
    assert!(graph.active_injection(&inst, "montage_slot").is_none());

    // Rollback restores mounted InjectionSite deterministically.
    inst = snapshot;
    assert_eq!(
        graph.active_injection(&inst, "montage_slot").unwrap().id,
        inj_id
    );
}

#[test]
fn chooser_distinguishes_author_order_from_rank_at_the_angle_seam() {
    let reg = engine_core::GameplayTagRegistry::new();
    let tags = engine_core::GameplayTagContainer::new();
    let mut table = ChooserTable::new();
    for (name, priority, weight) in [
        ("low", 1, 10.0),
        ("first", 2, 1.0),
        ("a", 2, 2.0),
        ("b", 2, 2.0),
    ] {
        table.add_row(
            ChooserRow::new(name)
                .with_column(ChooserColumn::angle_sector(135.0, -135.0))
                .with_priority(priority)
                .with_weight(weight),
        );
    }
    for angle in [-180.0, 180.0] {
        let ctx = ChooserEvalContext::new(&tags, &reg, 2.0, angle);
        assert_eq!(table.evaluate_first(&ctx), Some(&"first"));
        assert_eq!(
            table.evaluate_ranked(&ctx),
            [(&"a", 2.0), (&"b", 2.0), (&"first", 1.0), (&"low", 10.0)]
        );
    }
}

#[test]
fn chooser_table_continuing_pose_bias_curve_and_two_actor_interaction_alignment() {
    let mut bank = bank();
    let clip_a = bank.clips()[0].1.clone();
    let clip_b = bank.clips()[1].1.clone();

    // 1. Standalone multi-column ChooserTable<DatabaseSet> with GameplayTag hierarchy, speed & wrap-around angle sector.
    let mut reg = engine_core::GameplayTagRegistry::new();
    let combat = reg.register("State.Combat");
    let combat_guard = reg.register("State.Combat.Guard");
    let mut tags = engine_core::GameplayTagContainer::new();
    tags.add(combat_guard);

    let mut table = ChooserTable::<&'static str>::new().with_fallback("locomotion_default");
    table
        .add_row(
            ChooserRow::new("combat_backpedal")
                .with_column(ChooserColumn::gameplay_tag(combat, false))
                .with_column(ChooserColumn::speed_range(0.5, 4.0))
                .with_column(ChooserColumn::angle_sector(135.0, -135.0))
                .with_priority(10),
        )
        .add_row(
            ChooserRow::new("combat_forward")
                .with_column(ChooserColumn::gameplay_tag(combat, false))
                .with_column(ChooserColumn::speed_range(0.5, 6.0))
                .with_column(ChooserColumn::angle_sector(-60.0, 60.0))
                .with_priority(5),
        );
    let back_ctx = ChooserEvalContext::new(&tags, &reg, 2.0, 170.0);
    assert_eq!(table.evaluate_first(&back_ctx), Some(&"combat_backpedal"));
    let fwd_ctx = ChooserEvalContext::new(&tags, &reg, 3.0, 15.0);
    assert_eq!(table.evaluate_first(&fwd_ctx), Some(&"combat_forward"));
    let idle_ctx = ChooserEvalContext::new(&tags, &reg, 0.0, 0.0);
    assert_eq!(table.evaluate_first(&idle_ctx), Some(&"locomotion_default"));

    // 2. JSON Chooser node using new `gameplay_tag`, `speed_range`, and `angle_sector` filter columns.
    let json = format!(
        r#"{{
            "root": "pick",
            "nodes": [
                {{ "id": "a", "op": "sequence", "clip": "{clip_a}" }},
                {{ "id": "b", "op": "sequence", "clip": "{clip_b}" }},
                {{
                    "id": "pick",
                    "op": "chooser",
                    "fallback": "a",
                    "rows": [
                        {{
                            "input": "b",
                            "filters": [
                                {{ "kind": "gameplay_tag", "tag": "State.Combat" }},
                                {{ "kind": "speed_range", "min": 1.0, "max": 5.0 }},
                                {{ "kind": "angle_sector", "min_deg": -45.0, "max_deg": 45.0 }}
                            ]
                        }}
                    ]
                }}
            ]
        }}"#
    );
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    let mut inst = actor(&bank, 23);
    inst.add_gameplay_tag("State.Combat.Guard");
    let mut ctx = context(&bank);
    ctx.physics.velocity = Vec3::new(0.0, 0.0, 3.0);
    let stack = TraitStack::default();
    stack.tick(&ctx, &mut inst);
    assert!(
        inst.last_update
            .active
            .contains(node_index(bank.graph.evaluation(), "b"))
    );

    // 3. ContinuingPoseBiasCurve piecewise-linear decay.
    let mm = MotionMatchingTrait {
        continuing_pose_bias_curve: Some(ContinuingPoseBiasCurve::linear_decay(3.0, 0.5, 0.5)),
        ..Default::default()
    };
    assert!((mm.effective_continuing_bias(0.0) - 3.0).abs() < 1e-5);
    assert!((mm.effective_continuing_bias(0.25) - 1.75).abs() < 1e-5);
    assert!((mm.effective_continuing_bias(0.8) - 0.5).abs() < 1e-5);

    // 4. Symmetric & asymmetric two-actor InteractionAlignment solver.
    let rel_pos = Vec3::new(0.0, 0.0, 1.2);
    let rel_rot = Quat::from_rotation_y(std::f32::consts::PI);
    let sym = solve_two_actor_interaction_alignment(
        ActorAlignState {
            world_pos: DVec3::new(0.0, 0.0, 0.0),
            world_rot: Quat::IDENTITY,
            weight: 0.5,
        },
        ActorAlignState {
            world_pos: DVec3::new(0.0, 0.0, 2.0),
            world_rot: Quat::from_rotation_y(std::f32::consts::PI),
            weight: 0.5,
        },
        rel_pos,
        rel_rot,
        0.3,
    );
    assert!((sym.target_a.target_pos.z - 0.4).abs() < 1e-4);
    assert!((sym.target_b.target_pos.z - 1.6).abs() < 1e-4);
    let achieved_rel = sym.target_a.target_rot.inverse()
        * (sym.target_b.target_pos - sym.target_a.target_pos).as_vec3();
    assert!(achieved_rel.abs_diff_eq(rel_pos, 1e-4));

    // Asymmetric (0.0 heavy boss vs 1.0 agile player): boss stays put, player covers full offset.
    let asym = solve_two_actor_interaction_alignment(
        ActorAlignState {
            world_pos: DVec3::new(5.0, 0.0, 0.0),
            world_rot: Quat::IDENTITY,
            weight: 0.0,
        },
        ActorAlignState {
            world_pos: DVec3::new(5.0, 0.0, 3.0),
            world_rot: Quat::from_rotation_y(std::f32::consts::PI),
            weight: 1.0,
        },
        rel_pos,
        rel_rot,
        0.3,
    );
    assert_eq!(asym.target_a.target_pos, DVec3::new(5.0, 0.0, 0.0));
    assert!((asym.target_b.target_pos - DVec3::new(5.0, 0.0, 1.2)).length() < 1e-4);
}

const REBIND_SITE: &[u8] = br#"{
        "root":"socket","nodes":[
            {"id":"base","op":"sequence","clip":"idle_41"},
            {"id":"socket","op":"injection_site","site":"hand","input":"base"}
        ]
    }"#;

#[test]
fn injection_rebind_isolates_the_same_site_before_the_new_graphs_first_update() {
    let mut old_bank = bank();
    old_bank.set_evaluation_graph(REBIND_SITE).unwrap();
    let stack = TraitStack::default();
    let mut a = actor(&old_bank, 24);
    let graph = old_bank.graph.evaluation();
    let old = graph
        .inject_clip(&mut a, "hand", "walk_41", &old_bank, true, Some(0.))
        .unwrap();
    stack.tick(&context(&old_bank), &mut a);
    assert_eq!(graph.active_injection(&a, "hand").unwrap().id, old);
    let captured = |a: &UafInstance| {
        a.program.injections.as_ref().unwrap().slots[0]
            .as_ref()
            .unwrap()
            .dead_blend
            .is_some()
    };
    let mut same = a.clone();
    graph
        .inject_clip(&mut same, "hand", "run_41", &old_bank, true, Some(0.1))
        .unwrap();
    assert!(
        captured(&same),
        "same-generation replacements must still decay"
    );
    let mut recycled = a.clone();
    recycled.entity = EntityId::new(24, 2);
    assert!(graph.active_injection(&recycled, "hand").is_none());
    assert!(!graph.eject_site(&mut recycled, "hand", Some(0.1)));

    let mut next_bank = bank();
    next_bank.set_evaluation_graph(REBIND_SITE).unwrap();
    let next = next_bank.graph.evaluation();
    assert!(next.active_injection(&a, "hand").is_none());
    assert!(!next.eject_site(&mut a, "hand", Some(0.1)));
    let new = next
        .inject_clip(&mut a, "hand", "run_41", &next_bank, true, Some(0.1))
        .unwrap();
    assert!(!captured(&a), "a recompiled site cannot reuse the old pose");
    assert!(graph.active_injection(&a, "hand").is_none());
    assert!(!graph.eject_site(&mut a, "hand", None));
    stack.tick(&context(&next_bank), &mut a);
    assert_eq!(next.active_injection(&a, "hand").unwrap().id, new);
}

#[test]
fn new_injection_waits_for_its_graph_when_mounted_between_update_and_evaluation() {
    let mut old = bank();
    old.set_evaluation_graph(REBIND_SITE).unwrap();
    let mut next = bank();
    next.set_evaluation_graph(REBIND_SITE).unwrap();
    let stack = TraitStack::default();
    let mut a = actor(&old, 25);
    stack.update(&context(&old), &mut a);
    let mut baseline = a.clone();
    stack.evaluate(&context(&old), &mut baseline);
    next.graph
        .evaluation()
        .inject_clip(&mut a, "hand", "run_41", &next, true, Some(0.))
        .unwrap();
    stack.evaluate(&context(&old), &mut a);
    assert_eq!(a.current_pose.rotations, baseline.current_pose.rotations);
    assert_eq!(a.last_evaluation.samples, baseline.last_evaluation.samples);
    stack.tick(&context(&next), &mut a);
    assert_eq!(
        a.last_evaluation.samples,
        baseline.last_evaluation.samples + 1
    );
}
