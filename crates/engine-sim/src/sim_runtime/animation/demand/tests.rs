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
        cursor: engine_world::DeltaCursor::default().poll(&world).commit(),
        ..Default::default()
    };
    let required = |cache: &mut RigConsumers, world: &World, id| {
        let parts = mesh_parts(world, id, &exact_sources(world))?;
        cache
            .required(&mut HashMap::new(), &assets, &parts, 12)
            .map(|mut indices| {
                indices.sort_unstable();
                indices
            })
    };
    assert_eq!(required(&mut cache, &world, owner), Some(vec![5, 7]));
    assert_eq!(required(&mut cache, &world, sibling), Some(vec![5]));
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
    assert_eq!(exact_sources(&world), HashSet::from([owner]));
    assert_eq!(required(&mut cache, &world, owner), None);
    assert_eq!(required(&mut cache, &world, sibling), Some(vec![5]));
    cache.cursor = cache.cursor.poll(&world).commit();
    assets.insert_with_id(coat.id, mesh(8));
    cache.invalidate_mesh(coat.id);
    assert!(cache.needs_refresh(&world));
    world.remove_component::<BoneSocketAttachment>(socket);
    assert_eq!(required(&mut cache, &world, owner), Some(vec![5, 8]));
    cache.dirty = false;
    cache.cursor = cache.cursor.poll(&world).commit();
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
    assert_eq!(required(&mut cache, &world, sibling), None);
    assert_eq!(required(&mut cache, &world, owner), Some(vec![5, 8]));
    cache.cursor = cache.cursor.poll(&world).commit();
    world.remove_component::<crate::BoneCollider>(socket);
    world.despawn(part);
    assert!(cache.needs_refresh(&world));
    assert!(exact_sources(&world).is_empty());
    assert_eq!(required(&mut cache, &world, owner), Some(vec![5]));
    world.insert_component(owner, MeshComponent(AssetId(987654)));
    assert_eq!(required(&mut cache, &world, owner), None);
    assert_eq!(required(&mut cache, &world, sibling), Some(vec![5]));
    Ok(())
}

#[test]
fn owner_mesh_demand_survives_crossings_but_retires_stale_variants_and_meshes() -> Result<()> {
    let (sim, _) = crate::sim_runtime::tests::mixed_actor_scene()?;
    let (&rig, (bank, _)) = sim.locomotion_sets.iter().next().unwrap();
    let assets = AssetRegistry::new();
    let skeleton = SkeletonAsset {
        name: "arm".into(),
        joint_names: ["hips", "spine", "shoulder", "elbow", "hand"]
            .map(str::to_owned)
            .to_vec(),
        parents: vec![None, Some(0), Some(1), Some(2), Some(3)],
        bind_local_transforms: vec![Mat4::IDENTITY; 5],
        inverse_bind_matrices: vec![Mat4::IDENTITY; 5],
    };
    assets.insert_with_id(rig, skeleton.clone());
    let mut world = World::new(Default::default(), 2)?;
    let id = world.spawn(EntitySpawnDesc {
        world_position: DVec3::ONE,
        tags: EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED,
        mesh: assets.insert_named("body", mesh(1)).id,
        skeleton: rig,
        ..Default::default()
    })?;
    let mut cache = RigCache::default();
    let refresh = |cache: &mut RigCache, world: &mut World| -> Result<()> {
        cache.invalidate_changed(&assets);
        cache.ensure(&assets, rig, Some(bank));
        cache.refresh_consumers(
            world,
            &assets,
            &[id],
            &sim.locomotion_sets,
            &mut HashMap::new(),
        )
    };
    refresh(&mut cache, &mut world)?;
    let first = Arc::downgrade(cache.consumers.variants.values().next().unwrap());
    for x in [160., 1., 160., 1.] {
        world.set_world_transform(id, DVec3::X * x, Quat::IDENTITY, None);
        assert_eq!(world.migrate_dirty()?, 1);
        assert!(!cache.consumers.needs_refresh(&world));
        refresh(&mut cache, &mut world)?;
        assert!(first.upgrade().is_some());
    }
    // Different mesh IDs with the same effective weights reuse the plan,
    // but a new rig generation under the same asset ID cannot reuse it.
    for slot in 0..24 {
        let part = AssetId(10000 + slot);
        assets.insert_with_id(part, mesh(1));
        world.insert_component(id, MeshComponent(part));
        refresh(&mut cache, &mut world)?;
        assert_eq!(cache.consumers.meshes.len(), 1);
        assert!(cache.consumers.meshes.contains_key(&part));
        assert_eq!(cache.consumers.variants.len(), 1);
        assert!(first.upgrade().is_some());
    }
    assets.insert_with_id(rig, skeleton);
    refresh(&mut cache, &mut world)?;
    assert!(first.upgrade().is_none());
    let last = Arc::downgrade(cache.consumers.variants.values().next().unwrap());
    world.despawn(id);
    cache.refresh_consumers(
        &mut world,
        &assets,
        &[],
        &sim.locomotion_sets,
        &mut HashMap::new(),
    )?;
    assert!(last.upgrade().is_none());
    assert!(cache.consumers.meshes.is_empty() && cache.consumers.owners.is_empty());
    assert!(cache.entries.is_empty());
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
