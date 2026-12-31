use super::*;
use engine_world::EntitySpawnDesc;

fn matrix(value: f32) -> Mat4 {
    Mat4::from_translation(Vec3::X * value)
}

fn spawn(world: &mut World, value: f32) -> Result<EntityId> {
    let id = world.spawn(EntitySpawnDesc::default())?;
    let mut pose = UafInstance::new(id, 1, 0., false);
    pose.palette.push(matrix(value));
    world.insert_component(id, pose);
    Ok(id)
}

fn actor(index: usize) -> ActorInput {
    ActorInput {
        index,
        position: DVec3::ZERO,
        rotation: Quat::IDENTITY,
        mesh_rotation: Quat::IDENTITY,
        clip: None,
        cold: false,
        mover_active: true,
        skeleton: AssetId::INVALID,
        prediction: TrajectoryPrediction::default(),
        physics: Default::default(),
        targets: 0..0,
        interval: 0.,
        reset: false,
    }
}

#[test]
fn only_the_new_sleeper_repairs_the_older_retired_buffer() -> Result<()> {
    let mut world = World::new(Default::default(), 2)?;
    let ids = [
        spawn(&mut world, 1.)?,
        spawn(&mut world, 2.)?,
        spawn(&mut world, 3.)?,
    ];
    let mut anim = AnimationScratch::default();
    let first = anim.prepare_palettes(&world, &ids, 1, 0, false, (None, vec![]))?;
    anim.publication.finish(&world);
    assert_eq!(anim.publication.stats.restored, 3);
    assert_eq!(first, [matrix(1.), matrix(2.), matrix(3.)]);

    anim.inputs.push(actor(1));
    let mut second = anim.prepare_palettes(&world, &ids, 2, 0, false, (None, vec![]))?;
    let source = &mut world.component_mut::<UafInstance>(ids[1]).unwrap().palette;
    source[0] = matrix(4.);
    anim.publication
        .copy_current(ids[1], 1, source, &mut second);
    // Active motion refers to a separate previous slice in frame two.
    anim.publication.previous.insert(ids[1], (3, 1));
    second.push(matrix(2.));
    let state = anim.physical.entry(ids[1]).or_default();
    state.previous.push(matrix(5.));
    second[1] = matrix(5.);
    anim.publication.finish(&world);
    assert_eq!(first[1], matrix(2.));
    assert_eq!(anim.publication.stats.written, 1);

    anim.inputs.clear();
    let third = anim.prepare_palettes(&world, &ids, 3, 0, false, (Some(1), first))?;
    anim.publication.finish(&world);
    assert_eq!(third, [matrix(1.), matrix(5.), matrix(3.)]);
    assert_eq!(anim.publication.previous.get(&ids[1]), Some(&(1, 1)));
    assert_eq!(
        anim.publication.stats,
        PosePublicationStats {
            written: 0,
            restored: 1,
            reused: 2,
            ..Default::default()
        }
    );
    let fourth = anim.prepare_palettes(&world, &ids, 4, 0, false, (Some(2), second))?;
    anim.publication.finish(&world);
    assert_eq!(fourth, third);
    assert_eq!(anim.publication.stats.reused, 3);

    // Synchronous readback returns N-1. Wake an actor without moving others.
    anim.inputs.push(actor(0));
    let mut fifth = anim.prepare_palettes(&world, &ids, 5, 0, false, (Some(4), fourth))?;
    anim.publication
        .copy_current(ids[0], 0, &[matrix(6.)], &mut fifth);
    anim.publication.finish(&world);
    assert_eq!(fifth, [matrix(6.), matrix(5.), matrix(3.)]);
    assert_eq!(anim.publication.stats.reused, 2);
    Ok(())
}

#[test]
fn stale_storage_generation_external_edits_and_layout_changes_force_refill() -> Result<()> {
    let mut world = World::new(Default::default(), 2)?;
    let first = spawn(&mut world, 1.)?;
    let mut anim = AnimationScratch::default();
    let frame = anim.prepare_palettes(&world, &[first], 1, 0, false, (None, vec![]))?;
    anim.publication.finish(&world);
    let stale =
        anim.prepare_palettes(&world, &[first], 2, 0, false, (Some(88), vec![matrix(99.)]))?;
    anim.publication.finish(&world);
    assert_eq!(stale, frame);
    assert_eq!(anim.publication.stats.restored, 1);

    world.despawn(first);
    let next = spawn(&mut world, 2.)?;
    assert_ne!(first, next);
    let replaced = anim.prepare_palettes(&world, &[next], 3, 0, false, (Some(1), frame))?;
    anim.publication.finish(&world);
    assert!(anim.publication.current.get(&first).is_none());
    assert!(anim.publication.previous.get(&first).is_none());
    assert_eq!(replaced, [matrix(2.)]);

    world.component_mut::<UafInstance>(next).unwrap().palette[0] = matrix(3.);
    let edited = anim.prepare_palettes(&world, &[next], 4, 0, false, (Some(3), replaced))?;
    anim.publication.finish(&world);
    assert_eq!(edited, [matrix(3.)]);
    // A return from the previous layout has the correct length but stale data.
    let current = anim.prepare_palettes(&world, &[next], 5, 0, false, (Some(2), stale))?;
    anim.publication.finish(&world);
    assert_eq!(current, edited);
    assert_eq!(anim.publication.stats.restored, 1);

    world
        .component_mut::<UafInstance>(next)
        .unwrap()
        .palette
        .push(matrix(4.));
    let larger = anim.prepare_palettes(&world, &[next], 6, 4, false, (Some(4), edited))?;
    anim.publication.finish(&world);
    assert_eq!(larger[4..], [matrix(3.), matrix(4.)]);
    assert_eq!(anim.publication.current.get(&next), Some(&(4, 2)));
    assert_eq!(anim.publication.previous.get(&next), Some(&(4, 2)));
    assert!(!anim.publication.size_changed(0, 2));
    assert!(anim.publication.size_changed(0, 3));
    Ok(())
}

#[test]
fn uaf_mass_distant_crowd_aliases_shared_skin_slices_and_restores_on_approach_or_sleep()
-> Result<()> {
    let mut world = World::new(Default::default(), 2)?;
    let ids = [
        spawn(&mut world, 1.)?,
        spawn(&mut world, 2.)?,
        spawn(&mut world, 3.)?,
    ];
    let mut anim = AnimationScratch::default();
    let frame1 = anim.prepare_palettes(&world, &ids, 1, 0, false, (None, vec![]))?;
    anim.publication.finish(&world);
    assert_eq!(anim.publication.stats.restored, 3);

    // Frame 2: actor 0 is the distant bucket leader; actors 1 & 2 alias actor 0's SkinMatrices slice.
    anim.inputs.extend([actor(0), actor(1), actor(2)]);
    let mut frame2 = anim.prepare_palettes(&world, &ids, 2, 0, false, (None, vec![]))?;
    anim.publication
        .copy_current(ids[0], 0, &[matrix(10.)], &mut frame2);
    anim.publication.alias_current(ids[1], 0);
    anim.publication.alias_current(ids[2], 0);
    anim.publication.finish(&world);
    assert_eq!(anim.publication.current.get(&ids[0]), Some(&(0, 1)));
    assert_eq!(anim.publication.current.get(&ids[1]), Some(&(0, 1)));
    assert_eq!(anim.publication.current.get(&ids[2]), Some(&(0, 1)));
    assert_eq!(anim.publication.stats.written, 1);
    assert_eq!(anim.publication.stats.crowd_aliased, 2);
    assert_eq!(anim.publication.stats.reused, 0);

    // Frame 3: actor 1 walks closer (gets own palette copy), while actor 2 goes dormant (restores own slot).
    anim.inputs.clear();
    anim.inputs.extend([actor(0), actor(1)]);
    let mut frame3 = anim.prepare_palettes(&world, &ids, 3, 0, false, (Some(1), frame1))?;
    anim.publication
        .copy_current(ids[0], 0, &[matrix(11.)], &mut frame3);
    anim.publication
        .copy_current(ids[1], 1, &[matrix(22.)], &mut frame3);
    anim.publication.finish(&world);
    assert_eq!(anim.publication.current.get(&ids[0]), Some(&(0, 1)));
    assert_eq!(anim.publication.current.get(&ids[1]), Some(&(1, 1)));
    assert_eq!(anim.publication.current.get(&ids[2]), Some(&(2, 1)));
    assert_eq!(frame3[0], matrix(11.));
    assert_eq!(frame3[1], matrix(22.));
    assert_eq!(frame3[2], matrix(3.));
    assert_eq!(anim.publication.stats.written, 2);
    assert_eq!(anim.publication.stats.crowd_aliased, 0);
    assert_eq!(anim.publication.stats.restored, 1);

    // The retired frame still holds the follower's unused private slot.
    // Remaining asleep must not swap the restored pose back to stale storage.
    let mut frame4 = anim.prepare_palettes(&world, &ids, 4, 0, false, (Some(2), frame2))?;
    anim.publication
        .copy_current(ids[0], 0, &[matrix(12.)], &mut frame4);
    anim.publication
        .copy_current(ids[1], 1, &[matrix(23.)], &mut frame4);
    anim.publication.finish(&world);
    assert_eq!(frame4, [matrix(12.), matrix(23.), matrix(3.)]);
    assert_eq!(anim.publication.current.get(&ids[2]), Some(&(2, 1)));
    assert_eq!(anim.publication.stats.restored, 1);
    let frame5 = anim.prepare_palettes(&world, &ids, 5, 0, false, (Some(3), frame3))?;
    assert_eq!(frame5[2], matrix(3.));
    assert_eq!(anim.publication.stats.restored, 0);
    Ok(())
}
