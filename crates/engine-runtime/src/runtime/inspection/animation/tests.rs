use super::*;
use engine_core::EntityTags;
use engine_uaf::{AnimationNotify, ModuleInitMethod, NotifyKind, UafModule, UafModuleInstance};
use engine_world::EntitySpawnDesc;

fn spawn(world: &mut World) -> anyhow::Result<EntityId> {
    world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT,
        ..Default::default()
    })
}

fn inspect(world: &World, selected: Option<EntityId>, request: InspectAnimation) -> String {
    describe(world, 17, selected, request, |_| None)
}

#[test]
fn animation_inspection_resolves_the_live_pose_owner_and_rejects_recycled_ids() -> anyhow::Result<()>
{
    let mut world = World::new(Default::default(), 2)?;
    assert!(inspect(&world, None, InspectAnimation::Player).contains("no controlled player"));
    assert!(inspect(&world, None, InspectAnimation::Selected).contains("select an entity"));
    let old = spawn(&mut world)?;
    world.insert_resource(SceneControls::new(old, Default::default(), ["", "", ""]));
    assert!(inspect(&world, None, InspectAnimation::Player).contains("No UafInstance"));
    world.despawn(old);
    let actor = spawn(&mut world)?;
    assert_eq!(actor.index, old.index);
    assert_ne!(actor.generation, old.generation);
    let mut pose = UafInstance::new(actor, 4, 0., false);
    pose.palette.resize(4, glam::Mat4::IDENTITY);
    assert!(world.insert_component(actor, pose));
    for target in [
        InspectAnimation::Player,
        InspectAnimation::Selected,
        InspectAnimation::Entity {
            index: old.index,
            generation: old.generation,
        },
    ] {
        let result = inspect(&world, Some(old), target);
        assert!(
            result.contains("stale") && !result.contains("graph="),
            "{result}"
        );
    }
    let part = spawn(&mut world)?;
    assert!(world.insert_component(part, SkinComponent { pose_source: actor }));
    let result = inspect(&world, Some(part), InspectAnimation::Selected);
    for expected in [
        "graph=unbound",
        "No motion bank",
        "module=none",
        "joints=4/4",
        "local FK=0",
    ] {
        assert!(result.contains(expected), "{result}");
    }
    assert!(result.contains(&format!("pose source={}", handle(actor))));
    let pose = world.component::<UafInstance>(actor).unwrap();
    assert_eq!(pose.last_update.revision, 0);
    assert_eq!(pose.last_evaluation.revision, 0);
    let instance = UafModuleInstance::new(
        actor,
        UafModule::default_character().into(),
        ModuleInitMethod::None,
    );
    let module = AnimationModule::new(instance, |_, _| {
        panic!("inspection may not tick the module")
    });
    assert!(world.insert_component(actor, module));
    let sleeping = inspect(&world, Some(part), InspectAnimation::Selected);
    assert!(
        sleeping.contains("enabled=false last=never") && sleeping.contains("events=not current"),
        "{sleeping}"
    );
    world.despawn(actor);
    // Despawn unlinks the component. Also inspect a retained handle that
    // hasn't been reconciled against the newly recycled owner yet.
    assert!(world.component::<SkinComponent>(part).is_none());
    assert!(inspect(&world, Some(part), InspectAnimation::Selected).contains("No UafInstance"));
    let replacement = spawn(&mut world)?;
    assert_eq!(replacement.index, actor.index);
    assert_ne!(replacement.generation, actor.generation);
    assert!(world.insert_component(
        part,
        SkinComponent {
            pose_source: replacement
        }
    ));
    world
        .component_mut::<SkinComponent>(part)
        .unwrap()
        .pose_source = actor;
    assert!(inspect(&world, Some(part), InspectAnimation::Selected).contains("stale pose source"));
    Ok(())
}

#[test]
fn published_notifies_are_bounded_and_scoped_to_frame_and_generation() {
    let id = EntityId::new(7, 2);
    let event = |serial, name: &str| AnimationNotify {
        serial,
        step_id: Some(99),
        layer: None,
        node: "walk".into(),
        name: name.into(),
        kind: NotifyKind::Instant,
        fraction: 0.5,
    };
    let mut entries = vec![(EntityId::new(7, 1), event(1, "retired"))];
    for n in 0..MAX_ITEMS + 2 {
        entries.push((id, event(n as u64 + 2, "step\nmarker")));
    }
    entries.push((EntityId::new(8, 1), event(9, "other")));
    let events = AnimationEvents {
        frame_id: 17,
        entries,
    };
    let mut lines = Vec::new();
    describe_notifies(&mut lines, Some(&events), id, 17);
    assert_eq!(lines.len(), MAX_ITEMS + 1);
    assert_eq!(
        lines[0],
        format!("notifies={} of {}", MAX_ITEMS, MAX_ITEMS + 2)
    );
    assert!(
        lines[1..]
            .iter()
            .all(|line| line.contains("walk.step marker") && line.contains("step=99"))
    );
    lines.clear();
    describe_notifies(&mut lines, Some(&events), id, 18);
    assert_eq!(lines, ["notifies=not published for this frame"]);
    let trace = names(std::iter::repeat_n("event", MAX_ITEMS).chain(["hidden"]));
    assert!(trace.ends_with('…') && !trace.contains("hidden"));
}
