use super::*;

#[test]
fn viewport_history_follows_identity_not_order_and_retires_absent_views() -> anyhow::Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("view actor", primitives::unit_cube());
    let mut world = World::new(Default::default(), 2)?;
    let actor = world.spawn(EntitySpawnDesc {
        mesh: mesh.id,
        tags: EntityTags::VISIBLE | EntityTags::MOVABLE,
        ..Default::default()
    })?;
    world.register_chunk_blueprint(engine_world::ChunkBlueprint {
        detail_entities: vec![EntitySpawnDesc {
            mesh: mesh.id,
            ..Default::default()
        }],
        ..Default::default()
    });
    world.update_streaming(DVec3::ZERO)?;
    let mut cache = ExtractionCache::default();
    let view = |id, frame, epoch| {
        (
            id,
            test_input_at(
                engine_core::time::FrameTime {
                    history_epoch: epoch,
                    ..test_time(frame)
                },
                test_camera(),
            ),
        )
    };
    let motion = |s: &RenderSnapshotBuilder| {
        s.scene
            .instances()
            .find(|item| item.entity() == actor)
            .unwrap()
            .motion_valid()
    };
    let first = cache.extract_views(&world, &assets, vec![view(0, 1, 1), view(7, 1, 1)])?;
    assert!(first.iter().all(|(_, s)| !motion(s)));
    let shared = |s: &RenderSnapshotBuilder| {
        s.scene
            .batch_refs()
            .find_map(|b| match b {
                engine_render_api::snapshot::RenderBatchRef::Shared(page) => {
                    Some(Arc::as_ptr(page))
                }
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(shared(&first[0].1), shared(&first[1].1));
    assert!(
        cache
            .extract_views(&world, &assets, vec![view(0, 2, 1), view(0, 2, 1)])
            .is_err()
    );
    assert!(
        cache
            .extract_views(&world, &assets, vec![view(0, 2, 1), view(7, 3, 1)])
            .is_err()
    );
    let second = cache.extract_views(&world, &assets, vec![view(7, 2, 2), view(0, 2, 1)])?;
    assert!(!motion(&second[0].1));
    assert!(motion(&second[1].1));
    assert!(motion(&cache.extract(&world, &assets, test_input(3))));
    let fourth = cache.extract_views(&world, &assets, vec![view(7, 4, 2), view(0, 4, 1)])?;
    assert!(!motion(&fourth[0].1));
    assert!(motion(&fourth[1].1));
    cache.invalidate_motion(actor);
    let fifth = cache.extract_views(&world, &assets, vec![view(0, 5, 1), view(7, 5, 2)])?;
    assert!(fifth.iter().all(|(_, s)| !motion(s)));
    Ok(())
}

#[test]
fn dynamic_history_requires_consecutive_visible_frames() -> anyhow::Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("actor", primitives::unit_cube());
    let mut w = World::new(Default::default(), 1)?;
    let desc = EntitySpawnDesc {
        mesh: mesh.id,
        tags: EntityTags::VISIBLE | EntityTags::MOVABLE,
        ..Default::default()
    };
    let id = w.spawn(desc.clone())?;
    let mut cache = ExtractionCache::default();
    let mut visible = |w: &World, n: u64| {
        let snap = cache.extract(
            w,
            &assets,
            test_input_at(
                engine_core::time::FrameTime {
                    frame_id: n,
                    history_epoch: if n >= 9 { 9 } else { 1 },
                    ..Default::default()
                },
                test_camera(),
            ),
        );
        snap.scene.instances().next().map(|i| i.motion_valid())
    };
    assert_eq!(visible(&w, 1), Some(false));
    assert_eq!(visible(&w, 2), Some(true));
    assert_eq!(visible(&w, 4), Some(false));
    w.insert_component(id, engine_world::VisibilityComponent(false));
    assert_eq!(visible(&w, 5), None);
    w.insert_component(id, engine_world::VisibilityComponent(true));
    assert_eq!(visible(&w, 6), Some(false));
    assert_eq!(visible(&w, 7), Some(true));
    w.despawn(id);
    assert_eq!(w.spawn(desc)?.index, id.index);
    assert_eq!(visible(&w, 8), Some(false));
    assert_eq!(visible(&w, 9), Some(false)); // explicit cut on consecutive frames
    assert_eq!(visible(&w, 10), Some(true));
    Ok(())
}

#[test]
fn mesh_draw_distance_fades_before_omission_and_resets_motion_on_return() -> anyhow::Result<()> {
    use engine_world::DrawDistance;
    assert!(DrawDistance::new(-1., 50.).is_none());
    assert!(DrawDistance::new(21., 21.).is_none());
    assert!(DrawDistance::new(0., f32::NAN).is_none());
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("shell", primitives::unit_cube());
    let mut world = World::new(Default::default(), 1)?;
    let origin = DVec3::new(8_000_000., 0., -1_000_000.);
    let id = world.spawn(EntitySpawnDesc {
        mesh: mesh.id,
        tags: EntityTags::VISIBLE | EntityTags::MOVABLE | EntityTags::PERSISTENT,
        world_position: origin,
        ..Default::default()
    })?;
    world.insert_component(id, DrawDistance::new(50., 100.).unwrap());
    let mut cache = ExtractionCache::default();
    let mut frame = 0;
    let mut sample = |world: &World, distance: f64| {
        frame += 1;
        let mut camera = test_camera();
        camera.world_pos = origin + DVec3::Z * distance;
        camera.target = origin;
        let snapshot = cache.extract(world, &assets, test_input_at(test_time(frame), camera));
        snapshot
            .scene
            .instances()
            .next()
            .map(|i| (i.geometry().coverage, i.motion_valid()))
    };
    assert_eq!(sample(&world, 50.), Some((0, false)));
    assert_eq!(sample(&world, 75.), Some((192, true)));
    assert_eq!(sample(&world, 99.95), Some((129, true)));
    assert_eq!(sample(&world, 100.), None);
    assert_eq!(sample(&world, 75.), Some((192, false)));
    assert_eq!(sample(&world, 10.), Some((0, true)));
    world.remove_component::<DrawDistance>(id);
    assert_eq!(sample(&world, 800.), Some((0, true)));
    Ok(())
}

#[test]
fn skin_motion_reprojects_into_previous_jittered_frame_after_rebase() {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("moving", primitives::unit_cube());
    let mut world = World::new(StreamingConfig::default(), 1).unwrap();
    let mut old = test_camera();
    old.world_pos = DVec3::new(100_000.0, 0.0, 0.0);
    old.target += old.world_pos;
    old.jitter_ndc = [-0.0004, 0.001];
    let pos = old.world_pos + DVec3::new(0.0, 0.0, -5.0);
    let id = world
        .spawn(EntitySpawnDesc {
            mesh: mesh.id,
            world_position: pos,
            tags: EntityTags::VISIBLE | EntityTags::PERSISTENT | EntityTags::CLUSTER_LOD,
            ..Default::default()
        })
        .unwrap();
    let mut history = ExtractionCache::default();
    let mut tick = 0;
    let slices = SkinSlices::from([(id, (0, 1))]);
    let mut extract = |world: &World, cam: CameraSnapshot, previous: &SkinSlices| {
        tick += 1;
        let vp = old.proj_matrix_unjittered()
            * old.view_matrix()
            * Mat4::from_translation((cam.world_pos - old.world_pos).as_vec3());
        history.extract(
            world,
            &assets,
            SnapshotInput {
                prev_view_proj: vp,
                entity_skin_slices: &slices,
                entity_prev_skin_slices: previous,
                skin_matrices: if previous.is_empty() {
                    vec![Mat4::IDENTITY]
                } else {
                    vec![Mat4::from_translation(Vec3::Y * 0.1), Mat4::IDENTITY]
                },
                ..test_input_at(test_time(tick), cam)
            },
        )
    };
    let first = extract(&world, old.clone(), &SkinSlices::default());
    assert!(!first.scene.instances().next().unwrap().motion_valid());
    world.set_world_transform(id, pos + DVec3::X * 0.25, Quat::IDENTITY, None);
    let mut cam = old.clone();
    cam.world_pos.x += 0.125;
    cam.jitter_ndc = [0.0002, -0.0005];
    let frame = extract(&world, cam.clone(), &SkinSlices::from([(id, (1, 1))]));
    let item = frame.scene.instances().next().unwrap();
    assert!(item.motion_valid());
    let vertex = Vec3::new(0.15, 0.3, 0.).extend(1.);
    let uv = |p: glam::Vec4| p.truncate().truncate() / p.w * 0.5 + 0.5;
    let jitter = |c: &CameraSnapshot| glam::Vec2::from_array(c.jitter_ndc) * 0.5;
    let current = uv(cam.proj_matrix_reverse_z()
        * cam.view_matrix()
        * item.model_at(cam.world_pos)
        * frame.scene.skin_matrices[item.skin().offset as usize]
        * vertex);
    let previous = uv(frame.prev_view_proj
        * item.previous_model_at(cam.world_pos)
        * frame.scene.skin_matrices[item.skin().previous as usize]
        * vertex);
    let velocity = current + jitter(&cam) - previous;
    let reprojected = current - velocity + jitter(&cam) - jitter(&old);
    let expected = uv(old.proj_matrix_reverse_z()
        * old.view_matrix()
        * first
            .scene
            .instances()
            .next()
            .unwrap()
            .model_at(old.world_pos)
        * first.scene.skin_matrices[0]
        * vertex);
    assert!(reprojected.abs_diff_eq(expected, 1e-6));
    assert!(velocity.x > 0. && velocity.y < 0.);
    let changed = extract(&world, cam, &SkinSlices::from([(id, (1, 2))]));
    assert!(!changed.scene.instances().next().unwrap().motion_valid());
}

#[test]
fn ecs_projection_replaces_cached_geometry_and_lights_without_aliasing() {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("source", primitives::unit_cube());
    let other = assets.insert_named("override", primitives::unit_cube());
    let mut w = World::new(Default::default(), 1).unwrap();
    w.register_chunk_blueprint(engine_world::ChunkBlueprint {
        detail_entities: vec![EntitySpawnDesc {
            mesh: mesh.id,
            ..Default::default()
        }],
        ..Default::default()
    });
    w.update_streaming(DVec3::ZERO).unwrap();
    let mut cache = ExtractionCache::default();
    let mut capture = |world: &World| cache.extract(world, &assets, test_input(1)).scene;
    let original = capture(&w);
    let id = original.instances().next().unwrap().entity();
    w.insert_bundle(
        id,
        (
            engine_world::MeshComponent(other.id),
            engine_world::ShadowComponent { cast: true },
        ),
    );
    w.insert_component(
        id,
        engine_world::LightComponent::point([1.; 3], 3., 20., 0.2),
    );
    let replaced = capture(&w);
    assert_eq!(
        replaced
            .instance_batches()
            .map(|b| b.entities.len())
            .sum::<usize>(),
        1
    );
    assert_eq!(
        replaced.instances().next().unwrap().geometry().mesh.id,
        other.id
    );
    assert!(replaced.instances().next().unwrap().geometry().cast_shadow);
    assert!(!replaced.instances().next().unwrap().motion_valid());
    assert_eq!(replaced.light_entities, [id]);
    w.component_mut::<engine_world::VisibilityComponent>(id)
        .unwrap()
        .0 = false;
    assert!(capture(&w).instance_count() == 0);
    w.remove_component::<engine_world::LightComponent>(id);
    w.insert_bundle(
        id,
        (
            engine_world::MeshComponent(mesh.id),
            engine_world::VisibilityComponent(true),
        ),
    );
    let restored = capture(&w);
    assert_eq!(
        restored.instances().next().unwrap().geometry().mesh.id,
        mesh.id
    );
    assert!(restored.lights.is_empty());
    assert_eq!(
        original.instances().next().unwrap().geometry().mesh.id,
        mesh.id
    );
    assert_eq!(replaced.lights[0].color_and_power[3], 3.);
    assert!(!restored.instances().next().unwrap().motion_valid());
    assert!(capture(&w).instances().next().unwrap().motion_valid());
}

#[test]
fn bound_revisions_cut_only_affected_meshes_and_assembly_parts() -> anyhow::Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("part", primitives::unit_cube());
    let neighbor = assets.insert_named("neighbor", primitives::unit_cube());
    let assembly = assets.insert_named(
        "arch",
        NaniteAssemblyAsset {
            name: "arch".into(),
            parts: vec![NaniteAssemblyPart {
                name: "part".into(),
                mesh,
                material: assets.insert_named("part-mat", MaterialAsset::default()),
            }],
            placements: vec![AssemblyPartPlacement {
                part_index: 0,
                local_transform: Mat4::IDENTITY,
                bone_index: u32::MAX,
                tint: [1.; 4],
            }],
            bounds_radius: 1.,
        },
    );
    let mut world = World::new(Default::default(), 1)?;
    world.register_chunk_blueprint(engine_world::ChunkBlueprint {
        detail_entities: vec![EntitySpawnDesc {
            assembly: assembly.id,
            ..Default::default()
        }],
        ..Default::default()
    });
    world.update_streaming(DVec3::ZERO)?;
    let tree = world
        .query::<engine_world::AssemblyComponent>()
        .next()
        .unwrap()
        .0;
    let mut moving = |mesh| {
        world.spawn(EntitySpawnDesc {
            mesh,
            tags: EntityTags::VISIBLE | EntityTags::MOVABLE | EntityTags::PERSISTENT,
            ..Default::default()
        })
    };
    let a = moving(mesh.id)?;
    let b = moving(mesh.id)?;
    let c = moving(neighbor.id)?;
    let mut cache = ExtractionCache::default();
    let mut i = 0;
    let mut frame = |w: &World| {
        i += 1;
        cache.extract(w, &assets, test_input(i)).scene
    };
    let inspect = |scene: &RenderScene, id| {
        let item = scene.instances().find(|p| p.entity() == id).unwrap();
        (item.motion_valid(), item.bounds().radius)
    };
    let _ = frame(&world);
    let warm = frame(&world);
    for id in [tree, a, b, c] {
        assert!(inspect(&warm, id).0);
    }
    let mut updated = primitives::unit_cube();
    updated.bounds_radius = 33.;
    assets.insert_with_id(mesh.id, updated);
    let changed = frame(&world);
    for id in [tree, a, b] {
        assert!(!inspect(&changed, id).0);
        assert!(inspect(&changed, id).1 >= 33.);
        assert!(inspect(&warm, id).1 < 33.);
    }
    assert_eq!(inspect(&warm, c), inspect(&changed, c));
    let steady = frame(&world);
    for id in [tree, a, b, c] {
        assert!(inspect(&steady, id).0);
    }
    world.despawn(a);
    assert!(inspect(&frame(&world), b).0);
    let never_loaded = AssetId(7821);
    world.insert_component(b, engine_world::MeshComponent(never_loaded));
    assert_eq!(frame(&world).instance_count(), 2);
    assets.insert_with_id(never_loaded, primitives::unit_cube());
    assert!(!inspect(&frame(&world), b).0);
    assert!(inspect(&frame(&world), b).0);
    // Skipping an entire journal cannot leave stale valid motion.
    for _ in 0..4097 {
        world.remove_component::<engine_world::ShadowComponent>(b);
        world.insert_component(b, engine_world::ShadowComponent { cast: true });
    }
    assert!(!inspect(&frame(&world), b).0);
    assert!(inspect(&frame(&world), b).0);
    Ok(())
}
