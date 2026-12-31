use super::*;
use engine_world::EntitySpawnDesc;

fn mesh(joint: u16) -> MeshAsset {
    let mut mesh = engine_assets::primitives::unit_cube();
    mesh.joints = vec![[joint, 0, 0, 0]; mesh.positions.len()];
    mesh.weights = vec![[1., 0., 0., 0.]; mesh.positions.len()];
    mesh
}

#[test]
fn multi_part_weights_sockets_and_physical_consumers_use_the_pose_source() -> Result<()> {
    let mut world = World::new(Default::default(), 2)?;
    let assets = AssetRegistry::new();
    let body = assets.insert_named("body", mesh(5));
    let coat = assets.insert_named("coat", mesh(7));
    let rig = AssetId(88);
    let owner = world.spawn(EntitySpawnDesc {
        mesh: body.id,
        skeleton: rig,
        ..Default::default()
    })?;
    let part = world.spawn(EntitySpawnDesc {
        mesh: coat.id,
        ..Default::default()
    })?;
    let sibling = world.spawn(EntitySpawnDesc {
        mesh: body.id,
        skeleton: rig,
        ..Default::default()
    })?;
    world.insert_component(part, SkinComponent { pose_source: owner });
    let socket = world.spawn(EntitySpawnDesc::default())?;
    let mut cache = RigConsumers {
        source: world.world_id(),
        tick: world.change_tick(),
        ..Default::default()
    };
    let required = |cache: &mut RigConsumers, world: &World| {
        let map = collect(world, &[owner, sibling], |s| s == rig);
        cache.required(&map[&rig], &assets, 12).map(|mut indices| {
            indices.sort_unstable();
            indices
        })
    };
    assert_eq!(required(&mut cache, &world), Some(vec![5, 7]));
    assert!(!cache.needs_refresh(&world));
    world.insert_component(
        socket,
        BoneSocketAttachment {
            parent: part,
            bone_index: 10,
            local_transform: Mat4::IDENTITY,
        },
    );
    assert!(cache.needs_refresh(&world));
    let demands = collect(&world, &[owner, sibling], |s| s == rig);
    assert_eq!(demands[&rig].full_actors, HashSet::from([owner]));
    assert_eq!(required(&mut cache, &world), Some(vec![5, 7]));
    cache.tick = world.change_tick();
    assets.insert_with_id(coat.id, mesh(8));
    cache.invalidate_mesh(coat.id);
    assert!(cache.needs_refresh(&world));
    assert_eq!(required(&mut cache, &world), Some(vec![5, 8]));
    cache.dirty = false;
    cache.tick = world.change_tick();
    world.insert_component(
        socket,
        crate::BoneCollider {
            owner: sibling,
            joint: 8,
            weight: 1.,
            stiffness: 1.,
            damping: 0.,
        },
    );
    assert!(cache.needs_refresh(&world));
    assert_eq!(required(&mut cache, &world), None);
    cache.tick = world.change_tick();
    world.remove_component::<crate::BoneCollider>(socket);
    world.remove_component::<BoneSocketAttachment>(socket);
    world.despawn(part);
    assert!(cache.needs_refresh(&world));
    let demands = collect(&world, &[owner, sibling], |s| s == rig);
    assert!(demands[&rig].full_actors.is_empty());
    assert_eq!(required(&mut cache, &world), Some(vec![5]));
    world.insert_component(owner, MeshComponent(AssetId(987654)));
    assert_eq!(required(&mut cache, &world), None);
    Ok(())
}

#[test]
fn only_finite_nonzero_influences_can_narrow_a_rig() {
    let mut part = mesh(0);
    part.joints[0] = [3, 1, 9, 4];
    part.weights[0] = [0., 0.1, 0., 0.9];
    assert_eq!(influences(&part).unwrap().as_ref(), &[0, 1, 4]);
    for invalid in [[f32::NAN, 0., 0., 0.], [-1., 1., 1., 0.], [0.; 4]] {
        part.weights[0] = invalid;
        assert!(influences(&part).is_none());
    }
    part.weights.clear();
    assert!(influences(&part).is_none());
}
