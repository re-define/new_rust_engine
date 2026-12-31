use super::*;
use engine_core::EntityId;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn default_character_module_applies_worker_bindings_before_initialization() {
    let module = Arc::new(UafModule::default_character());
    let names: Vec<&str> = module.events().iter().map(|e| e.kind.name()).collect();
    assert_eq!(names, ["ExecuteBindings_GT", "PrePhysics", "PostPhysics"]);
    assert!(!module.events()[0].is_first_user_event);
    assert!(module.events()[1].is_first_user_event);
    assert!(module.events()[1].runs_initialize);
    assert!(module.events()[1].runs_wt_bindings);
    assert!(module.events()[2].is_last_user_event);

    let mut inst = UafModuleInstance::new(
        EntityId {
            index: 1,
            generation: 1,
        },
        module,
        ModuleInitMethod::InitializeAndRun,
    );
    assert_eq!(inst.init_state(), ModuleInitState::FirstUpdate);

    inst.run_tick_group(TickGroup::PrePhysics, 1.0 / 60.0, |_, _| {});
    assert_eq!(
        inst.frame_trace()
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<_>>(),
        [
            "ExecuteBindings_GT",
            "ExecuteBindings_WT",
            "Initialize",
            "PrePhysics"
        ]
    );
    // EndTick has not run yet because PostPhysics is the last user event.
    assert_eq!(inst.init_state(), ModuleInitState::FirstUpdate);

    inst.run_tick_group(TickGroup::PostPhysics, 1.0 / 60.0, |_, _| {});
    assert_eq!(inst.init_state(), ModuleInitState::Initialized);

    // Second frame must not re-run Initialize.
    inst.begin_frame();
    inst.run_tick_group(TickGroup::PrePhysics, 1.0 / 60.0, |_, _| {});
    assert_eq!(
        inst.frame_trace()
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<_>>(),
        ["ExecuteBindings_GT", "ExecuteBindings_WT", "PrePhysics"]
    );
}

#[test]
fn module_tasks_trait_event_lifetimes_actions_and_published_outputs() {
    let mut vars = std::collections::BTreeMap::new();
    vars.insert(
        "speed".into(),
        VariableSpec {
            scope: VariableScope::Input,
            default: VariableValue::Float(0.0),
        },
    );
    vars.insert(
        "foot_planted".into(),
        VariableSpec {
            scope: VariableScope::Output,
            default: VariableValue::Bool(false),
        },
    );
    let module = Arc::new(
        UafModule::compile(UafModuleSpec {
            name: "Locomotion".into(),
            has_initialize: true,
            has_gt_bindings: true,
            has_wt_bindings: true,
            events: vec![UserEventSpec {
                name: "PrePhysics".into(),
                tick_group: TickGroup::PrePhysics,
                end_tick_group: None,
                sort_order: 0,
                is_game_thread_task: false,
            }],
            dependencies: vec![],
            variables: vars,
        })
        .unwrap(),
    );
    let speed = module.variables().handle("speed").unwrap();
    let planted = module.variables().handle("foot_planted").unwrap();

    let mut inst = UafModuleInstance::new(
        EntityId {
            index: 7,
            generation: 1,
        },
        module,
        ModuleInitMethod::InitializeAndRun,
    );
    inst.set_input_variable(speed, VariableValue::Float(4.5))
        .unwrap();
    inst.queue_input_trait_event(TraitEvent::new("transient"));
    inst.queue_input_trait_event(
        TraitEvent::new("two_ticks").with_lifetime(TraitEventLifetime::Ticks(2)),
    );
    inst.queue_input_trait_event(
        TraitEvent::new("sticky").with_lifetime(TraitEventLifetime::Infinite),
    );

    let order = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
    let o1 = order.clone();
    inst.queue_task(
        "PrePhysics",
        TaskRunLocation::Before,
        Box::new(move |_| o1.lock().unwrap().push("before")),
    )
    .unwrap();
    let o2 = order.clone();
    inst.queue_task(
        "PrePhysics",
        TaskRunLocation::After,
        Box::new(move |_| o2.lock().unwrap().push("after")),
    )
    .unwrap();

    let wt_action = Arc::new(AtomicUsize::new(0));
    let gt_action = Arc::new(AtomicUsize::new(0));
    let wt_c = wt_action.clone();
    let gt_c = gt_action.clone();
    let o3 = order.clone();
    // A later gameplay write must not replace this frame's captured input.
    inst.run_tick_group_phase(
        TickGroup::PrePhysics,
        ScriptEventPhase::PreExecute,
        1.0 / 60.0,
        |_, _| {},
    );
    inst.set_input_variable(speed, VariableValue::Float(7.))
        .unwrap();
    inst.run_tick_group_phase(
        TickGroup::PrePhysics,
        ScriptEventPhase::Execute,
        1.0 / 60.0,
        |name, ctx| {
            if name == "PrePhysics" {
                o3.lock().unwrap().push("event");
                assert_eq!(ctx.get_var(speed), Some(&VariableValue::Float(4.5)));
                ctx.set_var(planted, VariableValue::Bool(true)).unwrap();
                let wt = wt_c.clone();
                ctx.queue_action(ModuleActionEvent::any_thread("wt", move || {
                    wt.fetch_add(1, Ordering::Relaxed);
                }));
                let gt = gt_c.clone();
                ctx.queue_action(ModuleActionEvent::game_thread("gt", move || {
                    gt.fetch_add(1, Ordering::Relaxed);
                }));
            }
        },
    );

    assert_eq!(*order.lock().unwrap(), ["before", "event", "after"]);
    // Thread-safe action ran immediately in EndTick; game-thread action stayed deferred.
    assert_eq!(wt_action.load(Ordering::Relaxed), 1);
    assert_eq!(gt_action.load(Ordering::Relaxed), 0);
    assert_eq!(inst.pending_main_thread_actions(), 1);
    assert_eq!(inst.flush_main_thread_actions(), 1);
    assert_eq!(gt_action.load(Ordering::Relaxed), 1);

    // Published output reflects EndTick commit.
    assert_eq!(
        inst.variables().get_published(planted),
        Some(&VariableValue::Bool(true))
    );
    assert_eq!(inst.variables().output_revision(), 1);

    // Transient event expired; two_ticks & sticky remain after 1 tick.
    let remaining: Vec<&str> = inst
        .input_events()
        .iter()
        .map(|e| e.name.as_ref())
        .collect();
    assert_eq!(remaining, ["two_ticks", "sticky"]);

    // Second tick applies the newer input and expires two_ticks.
    inst.run_tick_group(TickGroup::PrePhysics, 1.0 / 60.0, |_, _| {});
    assert_eq!(inst.variables().get(speed), Some(&VariableValue::Float(7.)));
    let remaining: Vec<&str> = inst
        .input_events()
        .iter()
        .map(|e| e.name.as_ref())
        .collect();
    assert_eq!(remaining, ["sticky"]);
}

#[test]
fn initialize_and_pause_disables_after_first_update_and_rejects_cycles() {
    let module = Arc::new(UafModule::default_character());
    let mut inst = UafModuleInstance::new(
        EntityId {
            index: 2,
            generation: 1,
        },
        module,
        ModuleInitMethod::InitializeAndPause,
    );
    assert!(inst.is_enabled());
    inst.run_tick_group(TickGroup::PrePhysics, 0.016, |_, _| {});
    inst.run_tick_group(TickGroup::PostPhysics, 0.016, |_, _| {});
    assert_eq!(inst.init_state(), ModuleInitState::Initialized);
    assert!(!inst.is_enabled());
    assert_eq!(
        inst.run_tick_group(TickGroup::PrePhysics, 0.016, |_, _| {}),
        0
    );

    // Intra-module dependency cycle must fail compilation.
    let err = UafModule::compile(UafModuleSpec {
        name: "Cyclic".into(),
        events: vec![
            UserEventSpec {
                name: "A".into(),
                tick_group: TickGroup::PrePhysics,
                end_tick_group: None,
                sort_order: 0,
                is_game_thread_task: false,
            },
            UserEventSpec {
                name: "B".into(),
                tick_group: TickGroup::PrePhysics,
                end_tick_group: None,
                sort_order: 1,
                is_game_thread_task: false,
            },
        ],
        dependencies: vec![
            ModuleEventDependency::module_event("A", EventDependencyOrdering::Before, None, "B"),
            ModuleEventDependency::module_event("B", EventDependencyOrdering::Before, None, "A"),
        ],
        ..Default::default()
    })
    .unwrap_err();
    assert!(err.to_string().contains("cycle"));
}

#[test]
fn cross_module_waves_order_prerequisites_and_detect_cycles() {
    let module = Arc::new(
        UafModule::compile(UafModuleSpec {
            name: "Simple".into(),
            events: vec![UserEventSpec {
                name: "PrePhysics".into(),
                tick_group: TickGroup::PrePhysics,
                end_tick_group: None,
                sort_order: 0,
                is_game_thread_task: false,
            }],
            ..Default::default()
        })
        .unwrap(),
    );
    let leader = EntityId {
        index: 1,
        generation: 1,
    };
    let follower = EntityId {
        index: 2,
        generation: 1,
    };
    let a = UafModuleInstance::new(leader, module.clone(), ModuleInitMethod::InitializeAndRun);
    let mut b = UafModuleInstance::new(follower, module, ModuleInitMethod::InitializeAndRun);
    b.add_system_dependency(
        "PrePhysics",
        leader,
        "PrePhysics",
        SystemDependency::Prerequisite,
    )
    .unwrap();

    let waves = schedule_module_waves(&[&b, &a], TickGroup::PrePhysics).unwrap();
    assert_eq!(waves.len(), 2);
    assert_eq!(waves[0][0].entity, leader);
    assert_eq!(waves[1][0].entity, follower);

    let mut a_cycle = a;
    a_cycle
        .add_system_dependency(
            "PrePhysics",
            follower,
            "PrePhysics",
            SystemDependency::Prerequisite,
        )
        .unwrap();
    assert!(schedule_module_waves(&[&a_cycle, &b], TickGroup::PrePhysics).is_err());
}

#[test]
fn waves_reject_duplicate_owners_missing_live_events_and_reverse_boundaries() -> anyhow::Result<()>
{
    let base = Arc::new(UafModule::default_character());
    let a = UafModuleInstance::new(
        EntityId::new(0, 3),
        base.clone(),
        ModuleInitMethod::InitializeAndRun,
    );
    let mut b = UafModuleInstance::new(
        EntityId::new(1, 1),
        base,
        ModuleInitMethod::InitializeAndRun,
    );
    assert!(schedule_module_waves(&[&a, &a], TickGroup::PrePhysics).is_err());
    for bad in ["Renamed", "PostPhysics"] {
        b.initialize();
        b.add_system_dependency(
            "PrePhysics",
            a.entity(),
            bad,
            SystemDependency::Prerequisite,
        )?;
        // A sleeping or unloaded prerequisite is weak. A live one must bind exactly.
        schedule_module_waves(&[&b], TickGroup::PrePhysics)?;
        let error = schedule_module_waves(&[&b, &a], TickGroup::PrePhysics).unwrap_err();
        assert!(error.to_string().contains(bad), "{error}");
    }
    let invalid = UafModule::from_json(br#"{
        "events":[{"name":"Read","tick_group":"pre_physics"},{"name":"Write","tick_group":"post_physics"}],
        "dependencies":[{"event_name":"Read","ordering":"before","target":{"kind":"module_event","event":"Write"}}]
    }"#);
    assert!(invalid.unwrap_err().to_string().contains("Write"));
    Ok(())
}
