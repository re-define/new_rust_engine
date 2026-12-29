//! Integration tests verifying UE6 UAF parity for PoseSearch (PCA KD-Tree, VP-Tree,
//! InterruptMode, BlockTransition, CostModifier, EventTag, Variable channels, WantedPlayRate,
//! PoseHistory node, InteractionAlign node), StateTree (enter conditions, selection behavior,
//! SetVariable/Custom tasks, re-entry, UE6 conditions, OnStateCompleted, capture transitions),
//! and Chooser / ProxyTable (EvaluationFrequency, multi-column filters, RandomWeighted,
//! OutputParameter, hierarchical ProxyTable).

use super::*;
use crate::{
    ActorAlignState, ChooserColumn, ChooserEvalContext, ChooserRow, ChooserTable,
    ContinuingPoseBiasCurve, MAX_BLEND_STACK_LAYERS, MotionMatchingTrait, OffsetRootBoneConfig,
    OffsetRootBoneTrait, OffsetRootMode, PoseQuery, PoseSearchIndexMode, PoseSearchInterruptMode,
    ProxyTable, StateTaskContext, StateTreeTask, solve_two_actor_interaction_alignment,
};
use engine_core::motion::{TrajectoryPoint, TrajectoryPrediction};
use glam::{DVec3, Quat, Vec3};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn pose_search_pca_kd_tree_and_vp_tree_match_brute_force_exactly() {
    let mut bank_brute = bank();
    let mut bank_kd = bank();
    let mut bank_vp = bank();
    let clip0 = bank_brute.clips()[0].1.clone();
    let clip1 = bank_brute.clips()[1].1.clone();
    let channels_json = format!(
        r#"[
        {{"feature":{{"kind":"trajectory_position","time_s":0.2}},"weight":1.0}},
        {{"feature":{{"kind":"trajectory_position","time_s":0.6}},"weight":1.2}},
        {{"feature":{{"kind":"trajectory_heading","time_s":0.4}},"weight":0.8}},
        {{"feature":{{"kind":"foot_position","side":"left"}},"weight":0.9}},
        {{"feature":{{"kind":"foot_position","side":"right"}},"weight":0.9}},
        {{"feature":{{"kind":"bone_position","bone":"Pelvis"}},"weight":0.5}},
        {{"feature":{{"kind":"variable_float","name":"stance","default":0.0,"clip_values":{{"{clip1}":1.0}}}},"weight":1.0}},
        {{"feature":{{"kind":"variable_bool","name":"crouched","default":false}},"weight":0.5}},
        {{"feature":{{"kind":"speed"}},"weight":0.7}}
    ]"#
    );
    let dbs_json = format!(
        r#"[{{
        "name":"loco",
        "clips":["*"],
        "bias":0.0,
        "block_transitions":[{{"clip":"{clip0}","start_phase":0.4,"end_phase":0.6}}],
        "cost_modifiers":[{{"clip":"{clip1}","start_phase":0.0,"end_phase":0.5,"cost_bias":-0.15}}],
        "events":[{{"clip":"{clip1}","tag":"sprint_start","start_phase":0.1,"end_phase":0.25}}]
    }}]"#
    );

    for (b, mode) in [
        (&mut bank_brute, "brute_force"),
        (&mut bank_kd, "pca_kd_tree"),
        (&mut bank_vp, "vp_tree"),
    ] {
        let cfg = format!(
            r#"{{"index":"{mode}","normalize":true,"channels":{channels_json},"databases":{dbs_json}}}"#
        );
        b.set_pose_search(cfg.as_bytes()).unwrap();
    }
    assert_eq!(
        bank_brute.pose_search_index_mode(),
        Some(PoseSearchIndexMode::BruteForce)
    );
    assert_eq!(
        bank_kd.pose_search_index_mode(),
        Some(PoseSearchIndexMode::PcaKdTree)
    );
    assert_eq!(
        bank_vp.pose_search_index_mode(),
        Some(PoseSearchIndexMode::VpTree)
    );

    let mut inst = actor(&bank_brute, 1);
    inst.desired_clip_range = None;
    for step in 0..8 {
        inst.current_sample = (step * 17) % bank_brute.poses.len();
        inst.set_pose_search_float_var("stance", if step % 2 == 0 { 0.0 } else { 1.0 });
        let speed = 1.0 + step as f32 * 0.6;
        let traj = TrajectoryPrediction {
            points: [
                TrajectoryPoint {
                    local_offset: Vec3::new(0.0, 0.0, speed * 0.2),
                    facing_dir: Vec3::Z,
                    time_offset_s: 0.2,
                },
                TrajectoryPoint {
                    local_offset: Vec3::new(0.0, 0.0, speed * 0.4),
                    facing_dir: Vec3::Z,
                    time_offset_s: 0.4,
                },
                TrajectoryPoint {
                    local_offset: Vec3::new(0.0, 0.0, speed * 0.6),
                    facing_dir: Vec3::Z,
                    time_offset_s: 0.6,
                },
            ],
            desired_speed: speed,
            ..Default::default()
        };
        let mut q = PoseQuery::new(&inst, &traj);
        q.continuing_bias = 0.2;
        let hit_b = bank_brute.match_pose(&q).unwrap();
        let hit_kd = bank_kd.match_pose(&q).unwrap();
        let hit_vp = bank_vp.match_pose(&q).unwrap();
        assert_eq!(
            hit_kd.sample_index, hit_b.sample_index,
            "kd mismatch step {step}"
        );
        assert_eq!(
            hit_vp.sample_index, hit_b.sample_index,
            "vp mismatch step {step}"
        );
        assert!((hit_kd.cost - hit_b.cost).abs() < 1e-4);
        assert!((hit_vp.cost - hit_b.cost).abs() < 1e-4);
        // Verify spatial indices actually prune candidates vs brute force.
        assert!(hit_kd.evaluated <= hit_b.evaluated);
        assert!(hit_vp.evaluated <= hit_b.evaluated);
    }

    // Event-tag query must restrict selection strictly to samples tagged with "sprint_start".
    let run_range = bank_kd.clips()[1].0.clone();
    let traj = TrajectoryPrediction::default();
    let mut ev_q = PoseQuery::new(&inst, &traj);
    ev_q.event_tag = Some("sprint_start");
    let ev_hit = bank_kd.match_pose(&ev_q).unwrap();
    assert!(run_range.contains(&ev_hit.sample_index));

    // InterruptMode::ForceInterruptAndInvalidateContinuingPose + EventTag + WantedPlayRate.
    inst.current_sample = 0;
    inst.search_cooldown_s = 10.0;
    inst.wanted_play_rate = Some((0.75, 1.5));
    inst.set_pose_search_interrupt_mode(
        PoseSearchInterruptMode::ForceInterruptAndInvalidateContinuingPose,
    );
    inst.request_pose_search_event("sprint_start");
    let mut ctx = context(&bank_kd);
    ctx.trajectory.desired_speed = 4.5;
    TraitStack::default().tick(&ctx, &mut inst);
    assert!(run_range.contains(&inst.current_sample));
    assert!(inst.playback_speed >= 0.75 && inst.playback_speed <= 1.5);
}

#[test]
fn pose_history_and_interaction_align_graph_nodes_operate_end_to_end() {
    let mut bank = bank();
    let clip = bank.clips()[0].1.clone();
    let json = format!(
        r#"{{
            "root": "align",
            "channels": {{
                "energy": {{ "default": 0.0 }}
            }},
            "nodes": [
                {{
                    "id": "seq",
                    "op": "sequence",
                    "clip": "{clip}",
                    "tracks": {{
                        "energy": [[0.0, 0.2], [0.5, 0.9]]
                    }}
                }},
                {{
                    "id": "hist",
                    "op": "pose_history",
                    "input": "seq",
                    "pose_count": 6,
                    "sampling_interval_s": 0.0,
                    "collected_bones": ["Pelvis"],
                    "collected_curves": ["energy"],
                    "root_bone_recovery_time_s": 0.15
                }},
                {{
                    "id": "align",
                    "op": "interaction_align",
                    "input": "hist",
                    "blend_duration_s": 0.25,
                    "curve": "smooth",
                    "warp_translation": true,
                    "warp_rotation": true,
                    "max_translation_speed": 10.0,
                    "max_rotation_speed_rad": 10.0
                }}
            ]
        }}"#
    );
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    let mut inst = actor(&bank, 7);
    inst.set_interaction_align_target(DVec3::new(0.0, 0.0, 2.0), Quat::from_rotation_y(0.6), 0.25);
    let mut ctx = context(&bank);
    ctx.dt = 0.05;
    let delta = TraitStack::default().tick(&ctx, &mut inst);
    assert_eq!(inst.history.capacity(), 6);
    assert!(
        delta.translation.z > 0.0,
        "interaction_align should steer translation toward target"
    );
    assert!(
        delta.yaw_delta > 0.0,
        "interaction_align should steer yaw toward target"
    );
    // Curve value was captured by the pose_history VM task!
    let energy = inst.history.curve_value("energy", 0.0);
    assert!(
        energy.is_some(),
        "expected pose_history to capture curve 'energy'"
    );
}

struct CountingTask {
    enters: Arc<AtomicUsize>,
    ticks: Arc<AtomicUsize>,
    exits: Arc<AtomicUsize>,
}
impl StateTreeTask for CountingTask {
    fn on_enter(&self, _ctx: &StateTaskContext<'_, '_>) {
        self.enters.fetch_add(1, Ordering::Relaxed);
    }
    fn on_tick(&self, _ctx: &StateTaskContext<'_, '_>) {
        self.ticks.fetch_add(1, Ordering::Relaxed);
    }
    fn on_exit(&self, _ctx: &StateTaskContext<'_, '_>) {
        self.exits.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn state_tree_enter_conditions_tasks_reentry_ue6_conditions_and_capture_blend() {
    let mut bank = bank();
    let clip_a = bank.clips()[0].1.clone();
    let clip_b = bank.clips()[1].1.clone();

    let enters = Arc::new(AtomicUsize::new(0));
    let ticks = Arc::new(AtomicUsize::new(0));
    let exits = Arc::new(AtomicUsize::new(0));
    let mut registry = TraitRegistry::default();
    {
        let (e, t, x) = (enters.clone(), ticks.clone(), exits.clone());
        registry
            .register_state_task::<serde_json::Value, _>("counter", move |_| {
                Ok(CountingTask {
                    enters: e.clone(),
                    ticks: t.clone(),
                    exits: x.clone(),
                })
            })
            .unwrap();
    }

    let json = format!(
        r#"{{
            "root": "tree",
            "parameters": {{
                "armed": true,
                "in_combat": false,
                "combo_ready": false
            }},
            "nodes": [
                {{
                    "id": "seq_a",
                    "op": "sequence",
                    "clip": "{clip_a}",
                    "loop_mode": "force_non_loop",
                    "timeline": {{
                        "notifies": [{{ "name": "combo_window", "phase": 0.0, "end": 0.8 }}]
                    }}
                }},
                {{
                    "id": "seq_b",
                    "op": "sequence",
                    "clip": "{clip_b}",
                    "loop_mode": "force_loop"
                }},
                {{
                    "id": "attack_chooser",
                    "op": "chooser",
                    "fallback": "seq_a",
                    "rows": [
                        {{
                            "input": "seq_b",
                            "filters": [{{ "kind": "bool_equals", "parameter": "armed", "value": true }}]
                        }}
                    ]
                }},
                {{
                    "id": "tree",
                    "op": "state_tree",
                    "entry": "root_group",
                    "states": [
                        {{ "name": "root_group", "selection_behavior": "try_select_children_in_order" }},
                        {{
                            "name": "combat_state",
                            "parent": "root_group",
                            "input": "attack_chooser",
                            "enter_conditions": [
                                {{ "parameter": {{ "name": "armed", "value": true }} }},
                                {{ "state_anim_task_is_valid": {{ "target": "attack_chooser" }} }}
                            ],
                            "tasks": [
                                {{ "kind": "set_variable", "when": "on_enter", "parameter": "in_combat", "value": true }},
                                {{ "kind": "custom", "name": "counter" }}
                            ],
                            "default_transition": {{ "blend_s": 0.2, "curve": "smooth", "method": "freeze" }}
                        }},
                        {{
                            "name": "idle_state",
                            "parent": "root_group",
                            "input": "seq_a",
                            "tasks": [
                                {{ "kind": "emit_notify", "when": "on_enter", "name": "entered_idle" }}
                            ]
                        }}
                    ],
                    "transitions": [
                        {{
                            "from": "combat_state",
                            "to": "combat_state",
                            "reenter": true,
                            "when": {{ "event": "retrigger" }}
                        }},
                        {{
                            "from": "combat_state",
                            "to": "idle_state",
                            "when": {{ "time_in_state": {{ "op": "ge", "value": 0.08, "ignore_reentry": true }} }},
                            "blend_s": 0.25,
                            "method": "freeze"
                        }},
                        {{
                            "from": "idle_state",
                            "to": "combat_state",
                            "when": {{
                                "all": [
                                    {{ "in_branch_window": {{ "name": "combo_window" }} }},
                                    {{ "is_looping": {{ "expected": false }} }},
                                    {{ "event": "go_combat" }}
                                ]
                            }}
                        }}
                    ]
                }}
            ]
        }}"#
    );
    bank.set_graph_with_registry(json.as_bytes(), &registry)
        .unwrap();
    let graph = bank.graph.evaluation();
    let in_combat = graph.parameter("in_combat").unwrap();
    let retrigger = graph.event("retrigger").unwrap();
    let go_combat = graph.event("go_combat").unwrap();
    let mut inst = actor(&bank, 9);
    let mut ctx = context(&bank);
    ctx.dt = 0.05;
    let stack = TraitStack::default();

    // Tick 1: enters combat_state via TrySelectChildrenInOrder + priming check, sets in_combat=true.
    stack.tick(&ctx, &mut inst);
    assert_eq!(
        inst.active_states("tree").last().unwrap().state.as_ref(),
        "combat_state"
    );
    assert_eq!(
        inst.program.inputs.get(in_combat),
        Some(Parameter::Bool(true))
    );
    assert_eq!(enters.load(Ordering::Relaxed), 1);
    assert_eq!(ticks.load(Ordering::Relaxed), 1);

    // Tick 2: self-reentry resets elapsed_s but preserves time_ignoring_reentry_s!
    graph.trigger(&mut inst, retrigger).unwrap();
    stack.tick(&ctx, &mut inst);
    let active = inst.active_states("tree").last().unwrap();
    assert_eq!(active.state.as_ref(), "combat_state");
    assert_eq!(active.elapsed_s, 0.0);
    assert!(active.time_ignoring_reentry_s >= 0.049);
    assert_eq!(enters.load(Ordering::Relaxed), 2);
    assert_eq!(exits.load(Ordering::Relaxed), 1);

    // Tick 3: time_ignoring_reentry_s >= 0.08 triggers Freeze transition to idle_state!
    stack.tick(&ctx, &mut inst);
    assert_eq!(
        inst.active_states("tree").last().unwrap().state.as_ref(),
        "idle_state"
    );
    assert!(
        inst.notifies()
            .iter()
            .any(|n| n.name.as_ref() == "entered_idle")
    );
    // Tick 4: Freeze capture became ready after Tick 3's evaluation -> outgoing branch pruned!
    stack.tick(&ctx, &mut inst);
    assert!(
        !inst.last_update.active.contains(
            graph
                .nodes
                .iter()
                .position(|n| n.name.as_ref() == "attack_chooser")
                .unwrap()
        ),
        "Freeze capture transition should prune outgoing branch once captured"
    );

    // Tick 5: InBranchWindow("combo_window") + IsLooping(false) + event returns to combat_state.
    graph.trigger(&mut inst, go_combat).unwrap();
    stack.tick(&ctx, &mut inst);
    assert_eq!(
        inst.active_states("tree").last().unwrap().state.as_ref(),
        "combat_state"
    );
}

#[test]
fn chooser_frequency_columns_outputs_and_hierarchical_proxy_table() {
    let mut bank = bank();
    let clip_a = bank.clips()[0].1.clone();
    let clip_b = bank.clips()[1].1.clone();
    let json = format!(
        r#"{{
            "root": "blend_root",
            "parameters": {{
                "speed": 3.0,
                "chosen_fast": false
            }},
            "nodes": [
                {{ "id": "walk_seq", "op": "sequence", "clip": "{clip_a}" }},
                {{ "id": "run_seq", "op": "sequence", "clip": "{clip_b}" }},
                {{
                    "id": "gait_chooser",
                    "op": "chooser",
                    "fallback": "walk_seq",
                    "frequency": "on_create",
                    "selection_mode": "first_match",
                    "blend_s": 0.1,
                    "rows": [
                        {{
                            "input": "run_seq",
                            "filters": [
                                {{ "kind": "float_range", "parameter": "speed", "min": 2.0, "max": 6.0 }}
                            ],
                            "settings": {{
                                "outputs": {{ "chosen_fast": true }}
                            }}
                        }}
                    ]
                }},
                {{
                    "id": "weapon_proxy",
                    "op": "proxy_player",
                    "key": "LightAttack",
                    "fallback": "walk_seq",
                    "options": {{
                        "sword": "run_seq",
                        "unarmed": "walk_seq"
                    }},
                    "frequency": "on_update",
                    "blend_s": 0.15,
                    "method": "inertial"
                }},
                {{
                    "id": "blend_root",
                    "op": "blend",
                    "a": "gait_chooser",
                    "b": "weapon_proxy",
                    "weight": 0.5
                }}
            ]
        }}"#
    );
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    let graph = bank.graph.evaluation();
    let speed = graph.parameter("speed").unwrap();
    let chosen_fast = graph.parameter("chosen_fast").unwrap();

    // Hierarchical ProxyTable: base defines LightAttack -> unarmed; child overrides -> sword.
    let mut base_table = ProxyTable::new();
    base_table.insert("LightAttack", "unarmed");
    let base_table = Arc::new(base_table);
    let mut sword_table = ProxyTable::with_parent(base_table.clone());
    sword_table.insert("LightAttack", "sword");
    let sword_table = Arc::new(sword_table);

    let mut inst = actor(&bank, 12);
    graph.set_proxy_table(&mut inst, Some(base_table));
    let mut ctx = context(&bank);
    ctx.dt = 1.0 / 30.0;
    let stack = TraitStack::default();

    // Tick 1: OnCreate chooser picks run_seq and writes OutputParameter chosen_fast=true.
    stack.tick(&ctx, &mut inst);
    assert_eq!(
        inst.program.inputs.get(chosen_fast),
        Some(Parameter::Bool(true))
    );

    // Lower speed to 0.5 -> OnCreate chooser keeps locked selection (run_seq stays active).
    graph
        .set_parameter(&mut inst, speed, Parameter::Float(0.5))
        .unwrap();
    stack.tick(&ctx, &mut inst);
    let run_idx = graph
        .nodes
        .iter()
        .position(|n| n.name.as_ref() == "run_seq")
        .unwrap();
    assert!(inst.last_update.active.contains(run_idx));

    // Swap ProxyTable from unarmed -> sword at runtime with Inertial capture blend!
    graph.set_proxy_table(&mut inst, Some(sword_table));
    for _ in 0..4 {
        stack.tick(&ctx, &mut inst);
    }
    assert!(inst.last_evaluation.samples >= 1);
    assert!(
        inst.current_pose
            .rotations
            .iter()
            .all(|q| q.is_normalized())
    );
}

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
    let b_idx = bank
        .graph
        .evaluation()
        .nodes
        .iter()
        .position(|n| n.name.as_ref() == "b")
        .unwrap();
    assert!(inst.last_update.active.contains(b_idx));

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
