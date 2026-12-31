use super::super::tests::mixed_actor_scene;
use super::*;
use engine_uaf::{
    ModuleActionEvent, ModuleEventDependency, ModuleInitMethod, SystemDependency, TaskRunLocation,
    UafModule, UafModuleSpec, UserEventSpec, VariableScope, VariableSpec, VariableValue,
};
use std::{sync::Mutex, thread};

fn step(sim: &mut SimRuntime, camera: &CameraSnapshot, input: FrameInput) -> Result<u64> {
    let out = sim.step_cpu(camera.clone(), input)?;
    sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
    Ok(out.time.frame_id)
}

#[test]
fn module_ticks_cross_real_pose_and_physics_barriers_and_sleep_with_the_owner() -> Result<()> {
    let (mut sim, camera) = mixed_actor_scene()?;
    let mut spec = UafModuleSpec::default_character();
    for (name, tick_group) in [
        ("Start", TickGroup::StartPhysics),
        ("During", TickGroup::DuringPhysics),
        ("End", TickGroup::EndPhysics),
    ] {
        spec.events.push(UserEventSpec {
            name: name.into(),
            tick_group,
            end_tick_group: None,
            sort_order: 0,
            is_game_thread_task: false,
        });
    }
    for (name, scope) in [
        ("rate", VariableScope::Input),
        ("height", VariableScope::Output),
    ] {
        spec.variables.insert(
            name.into(),
            VariableSpec {
                scope,
                default: VariableValue::Float(0.),
            },
        );
    }
    let module = Arc::new(UafModule::compile(spec)?);
    let rate = module.variables().handle("rate").unwrap();
    let height = module.variables().handle("height").unwrap();
    let [leader, sleeping, follower] = [2, 1, 0].map(|i| sim.agent_ids()[i]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let host = thread::current().id();
    for id in [leader, sleeping, follower] {
        let seen = calls.clone();
        let mut instance =
            UafModuleInstance::new(id, module.clone(), ModuleInitMethod::InitializeAndRun);
        if id == follower {
            instance.add_system_dependency(
                "PrePhysics",
                leader,
                "PrePhysics",
                SystemDependency::Prerequisite,
            )?;
        }
        let component = AnimationModule::new(instance, move |ctx, mut frame| {
            assert_ne!(ctx.entity, sleeping);
            match ctx.event_name {
                ModuleEventKind::EXECUTE_BINDINGS_GT => {
                    assert_eq!(thread::current().id(), host);
                    assert!(frame.presentation_inputs().is_none());
                    ctx.set_var(rate, VariableValue::Float(1.25))?;
                }
                ModuleEventKind::INITIALIZE => {
                    assert_eq!(ctx.get_var(rate), Some(&VariableValue::Float(1.25)));
                }
                ModuleEventKind::PRE_PHYSICS => {
                    seen.lock().unwrap().push(id);
                    let Some(VariableValue::Float(rate)) = ctx.get_var(rate) else {
                        panic!("rate")
                    };
                    assert!(frame.palette.is_none());
                    frame.presentation_inputs().unwrap().wanted_play_rate = Some((*rate, *rate));
                }
                "Start" | "During" | "End" | ModuleEventKind::POST_PHYSICS => {
                    assert!(frame.presentation_inputs().is_none());
                    assert!(frame.actor().last_evaluation.revision > 0);
                    let pose = frame.palette.unwrap();
                    assert_eq!(pose, frame.actor().palette);
                    if ctx.event_name == ModuleEventKind::POST_PHYSICS {
                        ctx.set_var(height, VariableValue::Float(pose[0].w_axis.y))?;
                    }
                }
                _ => {}
            }
            Ok(())
        });
        assert!(sim.world.insert_component(id, component));
    }
    step(&mut sim, &camera, FrameInput::WARMUP)?;
    let frame_id = step(&mut sim, &camera, FrameInput::BENCHMARK)?;
    let follower_module = sim.world.component::<AnimationModule>(follower).unwrap();
    assert_eq!(follower_module.last_frame(), Some(frame_id));
    assert_eq!(*calls.lock().unwrap(), [leader, follower]);
    let instance = follower_module.instance();
    assert_eq!(
        instance
            .frame_trace()
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<_>>(),
        [
            "ExecuteBindings_GT",
            "ExecuteBindings_WT",
            "Initialize",
            "PrePhysics",
            "Start",
            "During",
            "End",
            "PostPhysics"
        ]
    );
    let actor = sim.agent(follower).unwrap().uaf;
    assert_eq!(actor.wanted_play_rate, Some((1.25, 1.25)));
    assert_eq!(
        instance.variables().get_published(height),
        Some(&VariableValue::Float(actor.palette[0].w_axis.y))
    );
    step(&mut sim, &camera, FrameInput::interactive(0.1, 0.))?;
    assert_eq!(
        sim.world
            .component::<AnimationModule>(follower)
            .unwrap()
            .last_frame(),
        Some(frame_id)
    );
    assert!(
        sim.world
            .remove_component::<AnimationModule>(leader)
            .is_some()
    );
    step(&mut sim, &camera, FrameInput::SINGLE_STEP)?;
    let instance = sim
        .world
        .component::<AnimationModule>(follower)
        .unwrap()
        .instance();
    assert_eq!(instance.variables().output_revision(), 2);
    assert!(
        !instance
            .frame_trace()
            .iter()
            .any(|s| s.as_ref() == "Initialize")
    );
    assert_eq!(*calls.lock().unwrap(), [leader, follower, follower]);
    assert_eq!(
        sim.world
            .component::<AnimationModule>(sleeping)
            .unwrap()
            .last_frame(),
        None
    );
    Ok(())
}

#[test]
fn bad_world_edges_and_post_physics_cycles_fail_before_queued_work() -> Result<()> {
    use engine_uaf::EventDependencyOrdering;
    let (mut sim, camera) = mixed_actor_scene()?;
    step(&mut sim, &camera, FrameInput::WARMUP)?;
    let [a, b] = [0, 2].map(|i| sim.agent_ids()[i]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    for (id, other) in [(a, b), (b, a)] {
        let mut instance = UafModuleInstance::new(
            id,
            Arc::new(UafModule::default_character()),
            ModuleInitMethod::InitializeAndRun,
        );
        instance.add_system_dependency(
            "PostPhysics",
            other,
            "PostPhysics",
            SystemDependency::Prerequisite,
        )?;
        let log = calls.clone();
        instance.queue_task(
            "PrePhysics",
            TaskRunLocation::Before,
            Box::new(move |_| log.lock().unwrap().push(id)),
        )?;
        assert!(
            sim.world
                .insert_component(id, AnimationModule::new(instance, |_, _| Ok(())))
        );
    }
    let error = step(&mut sim, &camera, FrameInput::BENCHMARK).unwrap_err();
    assert!(format!("{error:#}").contains("cycle"), "{error:#}");
    assert!(calls.lock().unwrap().is_empty());
    sim.world
        .component_mut::<AnimationModule>(b)
        .unwrap()
        .instance_mut()
        .remove_system_dependencies(a);
    step(&mut sim, &camera, FrameInput::BENCHMARK)?;
    assert_eq!(*calls.lock().unwrap(), [a, b]);
    for name in ["UnknownStage", "BoneSockets"] {
        let mut spec = UafModuleSpec::default_character();
        spec.dependencies.push(ModuleEventDependency::world_system(
            "PrePhysics",
            EventDependencyOrdering::Before,
            name,
        ));
        let instance = UafModuleInstance::new(
            a,
            Arc::new(UafModule::compile(spec)?),
            ModuleInitMethod::InitializeAndRun,
        );
        sim.world
            .insert_component(a, AnimationModule::new(instance, |_, _| Ok(())));
        let error = step(&mut sim, &camera, FrameInput::BENCHMARK).unwrap_err();
        assert!(format!("{error:#}").contains(name), "{error:#}");
    }
    Ok(())
}

#[test]
fn workers_execute_independent_events_and_return_actions_to_the_host_in_order() -> Result<()> {
    let (mut sim, camera) = mixed_actor_scene()?;
    let host = thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let skeleton = *sim.locomotion_sets.keys().next().unwrap();
    let module = Arc::new(UafModule::default_character());
    let mut expected = Vec::new();
    struct Idle;
    impl AgentBehavior for Idle {
        fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
            AgentMotion::default()
        }
    }
    for i in 0..32 {
        let p = DVec3::Z * f64::from(i) * 0.5;
        let id = sim.world.spawn(engine_world::EntitySpawnDesc {
            world_position: p,
            tags: EntityTags::PERSISTENT | EntityTags::MOVABLE,
            ..Default::default()
        })?;
        assert!(
            sim.world
                .insert_component(id, engine_world::SkeletonComponent(skeleton))
        );
        assert!(sim.add_agent(NpcAgent {
            entity: id,
            mover: MoverComponent::new(id, p, Quat::IDENTITY),
            uaf: UafInstance::new(id, 1, 0., false),
            mesh_root_rot: Quat::IDENTITY,
            behavior: Box::new(Idle),
            warp_targets: Vec::new(),
        }));
        let instance =
            UafModuleInstance::new(id, module.clone(), ModuleInitMethod::InitializeAndPause);
        let calls = seen.clone();
        let tick = AnimationModule::new(instance, move |ctx, _| {
            if ctx.event_name == ModuleEventKind::EXECUTE_BINDINGS_GT {
                assert_eq!(thread::current().id(), host);
            }
            if ctx.event_name == ModuleEventKind::POST_PHYSICS {
                let worker = thread::current().id();
                let calls = calls.clone();
                ctx.queue_action(ModuleActionEvent::game_thread("publish", move || {
                    assert_eq!(thread::current().id(), host);
                    calls.lock().unwrap().push((id, worker));
                }));
            }
            Ok(())
        });
        assert!(sim.world.insert_component(id, tick));
        expected.push(id);
    }
    step(&mut sim, &camera, FrameInput::WARMUP)?;
    step(&mut sim, &camera, FrameInput::BENCHMARK)?;
    step(&mut sim, &camera, FrameInput::BENCHMARK)?;
    let calls = seen.lock().unwrap();
    assert_eq!(
        calls.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        expected
    );
    assert!(calls.iter().any(|(_, thread)| *thread != host));
    Ok(())
}

#[test]
fn read_only_ticks_preserve_sleeping_skin_slots_and_external_restores_invalidate_them() -> Result<()>
{
    let (mut sim, camera) = mixed_actor_scene()?;
    let id = sim.agent_ids()[0];
    let sleeper = sim.agent_ids()[1];
    let module = UafModuleInstance::new(
        id,
        Arc::new(UafModule::default_character()),
        ModuleInitMethod::InitializeAndRun,
    );
    assert!(
        sim.world
            .insert_component(id, AnimationModule::new(module, |_, _| Ok(())))
    );
    step(&mut sim, &camera, FrameInput::WARMUP)?;
    for _ in 0..4 {
        step(&mut sim, &camera, FrameInput::BENCHMARK)?;
    }
    let stats = sim.animation.publication.stats;
    assert_eq!((stats.reused, stats.restored), (2, 0), "{stats:?}");
    let change = Mat4::from_translation(Vec3::Y);
    sim.world
        .component_mut::<UafInstance>(sleeper)
        .unwrap()
        .palette[0] = change;
    let out = sim.step_cpu(camera, FrameInput::BENCHMARK)?;
    let stats = sim.animation.publication.stats;
    assert_eq!((stats.reused, stats.restored), (0, 2));
    let start = sim.animation.publication.current.get(&sleeper).unwrap().0 as usize;
    assert_eq!(out.snapshot.scene.skin_matrices[start], change);
    Ok(())
}

#[test]
fn completed_actions_are_flushed_once_even_if_a_peer_fails_before_publication() -> Result<()> {
    let (mut sim, camera) = mixed_actor_scene()?;
    let [first, second] = [0, 2].map(|i| sim.agent_ids()[i]);
    let effects = Arc::new(Mutex::new(Vec::new()));
    let module = Arc::new(UafModule::default_character());
    for id in [first, second] {
        let seen = Arc::clone(&effects);
        let mut fail = id == second;
        let instance =
            UafModuleInstance::new(id, module.clone(), ModuleInitMethod::InitializeAndRun);
        let callback = AnimationModule::new(instance, move |ctx, _| {
            if ctx.event_name == ModuleEventKind::POST_PHYSICS {
                let log = seen.clone();
                ctx.queue_action(ModuleActionEvent::game_thread("action", move || {
                    log.lock().unwrap().push(id)
                }));
                if std::mem::take(&mut fail) {
                    anyhow::bail!("rejected publication");
                }
            }
            Ok(())
        });
        assert!(sim.world.insert_component(id, callback));
    }
    step(&mut sim, &camera, FrameInput::WARMUP)?;
    let error = step(&mut sim, &camera, FrameInput::BENCHMARK).unwrap_err();
    assert!(format!("{error:#}").contains("rejected publication"));
    assert_eq!(*effects.lock().unwrap(), [first]);
    for id in [first, second] {
        let actor = sim.world.component::<AnimationModule>(id).unwrap();
        assert_eq!(actor.instance().pending_main_thread_actions(), 0);
        assert_eq!(actor.last_frame().is_some(), id == first);
    }
    step(&mut sim, &camera, FrameInput::BENCHMARK)?;
    assert_eq!(*effects.lock().unwrap(), [first, first, second]);
    Ok(())
}
