use super::*;
use engine_core::time::{EngineClock, FrameInput};
use glam::DVec3;

#[test]
fn ready_jobs_move_to_the_first_legal_wave_without_crossing_a_fence() -> Result<()> {
    let mut graph = WorldSystemGraph::default();
    let anchor = |name| {
        SystemSpec::new(name)
            .after(&["StreamingCommit"])
            .before(&["PreSimulation"])
    };
    for spec in [
        anchor("A").writes(&["Collision"]),
        anchor("B").reads(&["Collision"]).writes(&["Locomotion"]),
        anchor("C").reads(&["Locomotion"]),
        anchor("D").reads(&["Wind"]),
        anchor("E").reads(&["Collision"]),
        anchor("Fence"),
        anchor("F").reads(&["Wind"]),
    ] {
        graph.add(spec, |_, _, _| {});
    }
    let batches = graph.batches()?;
    let batch = |name| {
        batches
            .iter()
            .position(|ids| ids.iter().any(|&i| graph.graph.specs()[i].name == name))
            .unwrap()
    };
    assert_eq!(batch("A"), batch("D"));
    assert_eq!(batch("B"), batch("E"));
    assert_eq!(batch("A") + 2, batch("C"));
    assert!(batch("C") < batch("Fence") && batch("Fence") < batch("F"));
    Ok(())
}

#[test]
fn named_systems_have_hard_boundaries_and_one_feedback_edge() -> Result<()> {
    let mut graph = WorldSystemGraph::default();
    let mut schedule = Schedule::default();
    let empty = graph.frame_batches(&schedule)?;
    assert!(
        empty
            .iter()
            .flatten()
            .all(|&i| graph.node_builtin(i).is_some())
    );
    assert!(Arc::ptr_eq(&empty, &graph.frame_batches(&schedule)?));
    let a = schedule.add_write::<u32>(|_, _, _, _| {});
    let b = schedule.add_read::<u32>(|_, _, _, _| {});
    let active = graph.frame_batches(&schedule)?;
    assert_eq!(active.len(), empty.len() + 1);
    schedule.set_phase(a, Phase::FixedSimulation);
    let fixed = graph.frame_batches(&schedule)?;
    assert_eq!(fixed.len(), empty.len() + 2);
    let fixed_index = fixed
        .iter()
        .flatten()
        .copied()
        .find(|&i| graph.node_name(i) == "FixedSimulation")
        .unwrap();
    graph.record_node_elapsed(fixed_index, 7.25, &mut FrameTimings::default());
    schedule.set_phase(a, Phase::PreSimulation);
    assert_eq!(graph.frame_batches(&schedule)?.len(), active.len());
    let skipped = &graph.describe(&schedule)?.nodes[fixed_index];
    assert!(skipped.skipped);
    assert_eq!(skipped.detail, "0.0000 ms");
    schedule.set_name(a, "intent");
    schedule.set_name(b, "read intent");
    graph.add(
        SystemSpec::new("sense")
            .after(&["SceneQuery"])
            .before(&["PreMovement"])
            .reads(&["Queries"]),
        |_, _, _| {},
    );
    assert_eq!(graph.frame_batches(&schedule)?.len(), active.len() + 1);
    let view = graph.describe(&schedule)?;
    let level = |name: &str| view.nodes.iter().find(|n| n.name == name).unwrap().level;
    assert!(level("SceneQuery") < level("sense"));
    assert!(level("read intent") < level("SceneQuery"));
    assert!(level("sense") < level("NpcMover"));
    assert!(level("CharacterQueries") < level("Animation"));
    assert!(level("BoneQueries") < level("PhysicsSimulation"));
    assert!(level("intent") < level("read intent"));
    assert!(level("read intent") < level("NpcMover"));
    assert!(level("EvaluateAnimation") < level("PhysicsSimulation"));
    assert!(level("PhysicsSimulation") < level("AnimationPostPhysics"));
    assert!(level("AnimationPostPhysics") < level("BoneSockets"));
    assert_eq!(view.edges.iter().filter(|e| e.next_frame).count(), 1);
    let uaf_module = engine_uaf::UafModule::default_character();
    graph.add_uaf_module_event(
        "CustomPostPhysicsUaf",
        &uaf_module,
        "PostPhysics",
        &["Poses"],
        &["CustomUafOut"],
        |_, _, _| {},
    )?;
    let view_with_uaf = graph.describe(&schedule)?;
    let lvl = |name: &str| {
        view_with_uaf
            .nodes
            .iter()
            .find(|n| n.name == name)
            .unwrap()
            .level
    };
    assert!(lvl("PhysicsSimulation") < lvl("CustomPostPhysicsUaf"));
    assert!(lvl("CustomPostPhysicsUaf") < lvl("BoneSockets"));
    graph.add(
        SystemSpec::new("invalid")
            .after(&["PhysicalPose"])
            .before(&["NpcMover"]),
        |_, _, _| {},
    );
    assert!(
        graph
            .validate()
            .unwrap_err()
            .to_string()
            .contains("invalid")
    );
    Ok(())
}

#[test]
fn missing_world_target_does_not_register_the_uaf_callback() -> Result<()> {
    use engine_uaf::{EventDependencyOrdering, ModuleEventDependency, UafModule, UafModuleSpec};

    let mut graph = WorldSystemGraph::default();
    let initial = graph.batches()?.clone();
    let module = UafModule::compile(UafModuleSpec {
        events: vec![engine_uaf::UserEventSpec {
            name: "FootIK".into(),
            tick_group: engine_uaf::TickGroup::PrePhysics,
            end_tick_group: None,
            sort_order: 0,
            is_game_thread_task: false,
        }],
        dependencies: vec![ModuleEventDependency::world_system(
            "FootIK",
            EventDependencyOrdering::Before,
            "GroundProbe",
        )],
        ..Default::default()
    })?;
    let register = |graph: &mut WorldSystemGraph| {
        graph.add_uaf_module_event(
            "ApplyFootIK",
            &module,
            "FootIK",
            &["Ground"],
            &["Pose"],
            |_, _, _| {},
        )
    };
    let err = register(&mut graph).unwrap_err();
    assert!(err.to_string().contains("GroundProbe"));
    assert!(Arc::ptr_eq(&initial, graph.batches()?));
    graph.add(
        SystemSpec::new("GroundProbe")
            .after(&["CharacterQueries"])
            .before(&["PhysicsSimulation"])
            .writes(&["Ground"]),
        |_, _, _| {},
    );
    register(&mut graph)?;
    let view = graph.describe(&Schedule::default())?;
    let level = |name: &str| view.nodes.iter().find(|n| n.name == name).unwrap().level;
    assert!(level("GroundProbe") < level("ApplyFootIK"));
    assert!(level("ApplyFootIK") < level("PhysicsSimulation"));
    Ok(())
}

#[test]
fn dispatch_is_based_on_savable_work_and_measured_overhead() {
    let mut cost = WaveCost::default();
    assert!(!cost.dispatch(1));
    for _ in 0..3 {
        assert!(cost.dispatch(4));
        cost.observe(4, true, 0.040, [0.002, 0.003].into_iter());
    }
    assert!(!cost.dispatch(4));
    // A long task with a tiny companion still saves almost nothing.
    cost.observe(4, false, 2.001, [2., 0.001].into_iter());
    assert!(!cost.dispatch(4));
    // Two substantial independent tasks justify a worker round trip.
    cost.observe(4, false, 4., [2., 2.].into_iter());
    assert!(cost.dispatch(4));
}

#[test]
fn independent_scene_jobs_share_the_read_view_and_commit_in_plan_order() -> Result<()> {
    let mut graph = WorldSystemGraph::default();
    let mut world = World::new(Default::default(), 2)?;
    let anchor = |name| {
        SystemSpec::new(name)
            .after(&["StreamingCommit"])
            .before(&["PreSimulation"])
    };
    let caller = std::thread::current().id();
    for (index, spec) in [
        anchor("A").writes(&["AResult"]),
        anchor("B").writes(&["BResult"]),
    ]
    .into_iter()
    .enumerate()
    {
        graph.add(spec, move |w, ctx, commands| {
            assert_eq!(
                std::thread::current().id() == caller,
                ctx.time.frame_id == 2
            );
            assert_eq!(w.query::<usize>().count(), 0);
            commands.spawn(Default::default(), move |w, id| {
                w.insert_component(id, index);
            });
        });
        if index == 0 {
            // A and B share a wave but their node indices are not contiguous.
            graph.add(anchor("consume A").reads(&["AResult"]), |_, _, _| {
                unreachable!("consumer may not run in the producers' wave")
            });
        }
    }
    let initial = graph.batches()?.clone();
    graph.add(anchor("consume B").reads(&["BResult"]), |_, _, _| {});
    let runs = graph.batches()?.clone();
    assert!(!Arc::ptr_eq(&initial, &runs));
    let pair = runs.iter().find(|r| r.len() > 1).unwrap();
    let name = |i: usize| graph.graph.specs()[i].name;
    assert_eq!(
        pair.iter().copied().map(name).collect::<Vec<_>>(),
        ["A", "B"]
    );
    let desc = graph.describe(&Schedule::default())?;
    let node = |n| desc.nodes.iter().find(|node| node.name == n).unwrap();
    assert_eq!(node("A").queue, "WorkerPool");
    assert_ne!(node("B").batch, node("consume A").batch);
    let mut clock = EngineClock::default();
    let ctx = SystemContext {
        time: clock.advance(FrameInput::WARMUP),
        step_id: None,
        simulation_origin: DVec3::ZERO,
    };
    graph.run_shared(pair, &mut world, ctx, &WorkerPool::new("scene-test", 2))?;
    let mut local = World::new(Default::default(), 2)?;
    graph.run_shared(
        pair,
        &mut local,
        SystemContext {
            time: clock.advance(FrameInput::WARMUP),
            ..ctx
        },
        &WorkerPool::new("inline", 1),
    )?;
    let desc = graph.describe(&Schedule::default())?;
    assert!(pair.iter().all(|&i| desc.nodes[i].queue == "GameThread"));
    assert_eq!(
        local.query::<usize>().collect::<Vec<_>>(),
        world.query::<usize>().collect::<Vec<_>>()
    );
    let mut result: Vec<_> = world
        .query::<usize>()
        .map(|(id, &n)| (id.index, n))
        .collect();
    result.sort_unstable();
    assert_eq!(
        result.into_iter().map(|(_, n)| n).collect::<Vec<_>>(),
        [0, 1]
    );
    Ok(())
}
