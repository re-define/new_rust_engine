use super::*;
use engine_assets::{
    AssemblyPartPlacement, FOLIAGE_WIND_VARIANTS, MaterialAsset, NaniteAssemblyAsset,
    NaniteAssemblyPart, primitives, skin_foliage_mesh,
};
use engine_world::{EntitySpawnDesc, StreamingConfig, World};
use glam::Quat;

#[test]
fn material_culling_envelope_keeps_world_and_local_units_separate() {
    let mut mat = MaterialAsset {
        shading: ShadingModel::WATER,
        max_world_offset: -0.09,
        max_local_displacement: -0.35,
        ..Default::default()
    };
    mat.water_wave_params[1] = 0.18;
    let pack = |m| encode_material_gpu(m, 0, 0, 0, 0, 0, 0, 0, 0).displacement;
    assert_eq!(pack(&mat), [0.18, 0.35, 0., 0.]);
    assert_eq!(pack(&MaterialAsset::default()), [0.; 4]);
}

fn test_time(frame_id: u64) -> engine_core::time::FrameTime {
    engine_core::time::FrameTime {
        frame_id,
        history_epoch: 1,
        ..Default::default()
    }
}

#[test]
fn projection_sampling_respects_fixed_views_and_phase_boundaries() {
    use crate::reconstruction::{Reconstruction, jitter};
    let mut cam = test_camera();
    let size = [cam.width, cam.height];
    cam.jitter_ndc = [0.00003, -0.0001];
    let original = cam.jitter_ndc;
    let native = Reconstruction::native(size);
    native.prepare_camera(&mut cam, 21);
    assert_eq!(cam.jitter_ndc, original);
    assert_eq!(native.jitter_phases(), 8);
    assert_eq!(jitter(21, size, 0), [0.; 2]);
    for phases in [8, 17, 32] {
        assert_ne!(jitter(1, size, phases), jitter(2, size, phases));
        assert_eq!(
            jitter(1, size, phases),
            jitter(1 + u64::from(phases), size, phases)
        );
    }
}

#[test]
fn provider_jitter_matches_projected_vertex_in_input_pixels() {
    let mut camera = test_camera();
    [camera.width, camera.height] = [643, 362];
    for i in 0..32 {
        camera.jitter_ndc = crate::reconstruction::jitter(i, [camera.width, camera.height], 32);
        let projected = glam::Vec2::from_array(camera.projected_jitter_pixels());
        let p = glam::Vec3::new(0.8, -2., -5.);
        let before = camera.proj_matrix_unjittered().project_point3(p);
        let after = camera.proj_matrix_reverse_z().project_point3(p);
        let actual = (after - before).truncate() * glam::Vec2::new(643., 362.) * 0.5;
        assert!(
            projected.abs_diff_eq(actual, 0.0001),
            "{projected} vs {actual}"
        );
        assert!(projected.abs().max_element() <= 0.5);
    }
}

fn test_camera() -> CameraSnapshot {
    CameraSnapshot {
        world_pos: DVec3::ZERO,
        target: DVec3::new(0.0, 0.0, -10.0),
        fov_y_rad: 1.0,
        near: 0.1,
        aspect: 16.0 / 9.0,
        width: 1280,
        height: 720,
        hour_of_day: 12.0,
        sun_toward_sky: Vec3::Y,
        moon_toward_sky: Vec3::NEG_Y,
        wind_strength: 0.5,
        exposure_ev: 0.0,
        jitter_ndc: [0.0, 0.0],
    }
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
            SnapshotInput {
                time: engine_core::time::FrameTime {
                    frame_id: n,
                    history_epoch: if n >= 9 { 9 } else { 1 },
                    ..Default::default()
                },
                camera: test_camera(),
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::default(),
                entity_prev_skin_slices: &SkinSlices::default(),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![],
                selected_entity: None,
                extensions: Default::default(),
            },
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
        let snapshot = cache.extract(
            world,
            &assets,
            SnapshotInput {
                time: test_time(frame),
                camera,
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::default(),
                entity_prev_skin_slices: &SkinSlices::default(),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![],
                selected_entity: None,
                extensions: Default::default(),
            },
        );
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
                time: test_time(tick),
                camera: cam,
                prev_view_proj: vp,
                entity_skin_slices: &slices,
                entity_prev_skin_slices: previous,
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: if previous.is_empty() {
                    vec![Mat4::IDENTITY]
                } else {
                    vec![Mat4::from_translation(Vec3::Y * 0.1), Mat4::IDENTITY]
                },
                selected_entity: None,
                extensions: Default::default(),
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
    let mut capture = |world: &World| {
        cache
            .extract(
                world,
                &assets,
                SnapshotInput {
                    time: test_time(1),
                    camera: test_camera(),
                    prev_view_proj: Mat4::IDENTITY,
                    entity_skin_slices: &SkinSlices::default(),
                    entity_prev_skin_slices: &SkinSlices::default(),
                    foliage_skin_base: None,
                    prev_foliage_skin_base: None,
                    skin_matrices: vec![],
                    selected_entity: None,
                extensions: Default::default(),
                },
            )
            .scene
    };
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
                is_foliage: false,
                triangle_count: 12,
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
        cache
            .extract(
                w,
                &assets,
                SnapshotInput {
                    time: test_time(i),
                    camera: test_camera(),
                    prev_view_proj: Mat4::IDENTITY,
                    entity_skin_slices: &SkinSlices::default(),
                    entity_prev_skin_slices: &SkinSlices::default(),
                    foliage_skin_base: None,
                    prev_foliage_skin_base: None,
                    skin_matrices: vec![],
                    selected_entity: None,
                extensions: Default::default(),
                },
            )
            .scene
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

#[test]
fn static_pages_outlive_unload_and_track_overrides_per_world() -> anyhow::Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("page", primitives::unit_cube());
    let scene = |x: f64| -> anyhow::Result<World> {
        let mut w = World::new(Default::default(), 1)?;
        w.register_chunk_blueprint(engine_world::ChunkBlueprint {
            detail_entities: vec![EntitySpawnDesc {
                mesh: mesh.id,
                world_position: DVec3::X * x,
                ..Default::default()
            }],
            ..Default::default()
        });
        w.update_streaming(DVec3::ZERO)?;
        Ok(w)
    };
    let mut w = scene(1.)?;
    let mut cache = ExtractionCache::default();
    let frame = |w: &World, c: &mut ExtractionCache| {
        c.extract(
            w,
            &assets,
            SnapshotInput {
                time: test_time(1),
                camera: test_camera(),
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::default(),
                entity_prev_skin_slices: &SkinSlices::default(),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![],
                selected_entity: None,
                extensions: Default::default(),
            },
        )
        .scene
    };
    let first = frame(&w, &mut cache);
    let id = first.instances().next().unwrap().entity();
    let ptr = |s: &RenderScene| s.instance_batches().next().unwrap().entities.as_ptr();
    let next = frame(&w, &mut cache);
    assert_eq!(ptr(&first), ptr(&next));
    assert_eq!(cache.render_world.stats().shared, 1);
    let tint = [0.1, 0.2, 0.3, 1.];
    w.insert_component(id, engine_world::TintComponent(tint));
    let changed = frame(&w, &mut cache);
    assert_ne!(ptr(&changed), ptr(&first));
    assert!(changed.instances().next().unwrap().motion_valid());
    let stable = frame(&w, &mut cache);
    assert_eq!(ptr(&stable), ptr(&frame(&w, &mut cache)));
    assert_eq!(stable.instances().next().unwrap().surface().tint, tint);
    w.component_mut::<engine_world::TintComponent>(id)
        .unwrap()
        .0 = [0.; 4];
    let updated = frame(&w, &mut cache);
    assert!(updated.instances().next().unwrap().motion_valid());
    assert_eq!(cache.render_world.stats().updated, 1);
    w.remove_component::<engine_world::TintComponent>(id);
    assert_eq!(
        frame(&w, &mut cache)
            .instances()
            .next()
            .unwrap()
            .surface()
            .tint,
        first.instances().next().unwrap().surface().tint
    );
    let retained = frame(&w, &mut cache);
    let mut w2 = scene(2.)?;
    let replaced = frame(&w2, &mut cache);
    assert_eq!(
        replaced.instances().next().unwrap().transform().position.x,
        2.
    );
    assert_eq!(
        retained.instances().next().unwrap().transform().position.x,
        1.
    );
    // The first frame of another world cannot inherit history even if
    // its entity generation matches. Only the subsequent stable page is shared.
    assert!(!replaced.instances().next().unwrap().motion_valid());
    let steady = frame(&w2, &mut cache);
    assert!(steady.instances().next().unwrap().motion_valid());
    assert_eq!(ptr(&steady), ptr(&frame(&w2, &mut cache)));
    assert_eq!(cache.render_world.page_count(), 1);
    w2.update_streaming(DVec3::splat(5000.))?;
    assert_eq!(frame(&w2, &mut cache).instance_count(), 0);
    assert_eq!(cache.render_world.page_count(), 0);
    assert_eq!(cache.render_world.stats().retired, 1);
    assert_eq!(
        replaced.instances().next().unwrap().transform().position.x,
        2.
    );
    Ok(())
}

#[test]
fn cached_blocks_rebase_and_invalidate_on_transform_asset_and_slot_reuse() {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("cached", primitives::unit_cube());
    let mut w = World::new(StreamingConfig::default(), 1).unwrap();
    w.register_chunk_blueprint(engine_world::ChunkBlueprint {
        coord: glam::IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc {
            mesh: mesh.id,
            world_position: DVec3::X * 12.,
            ..Default::default()
        }],
        ..Default::default()
    });
    w.update_streaming(DVec3::ZERO).unwrap();
    let cam = test_camera();
    let extract = |w: &World, cache: &mut ExtractionCache, x: f64| {
        let mut eye = cam.clone();
        eye.world_pos.x = x;
        let frame = cache.extract(
            w,
            &assets,
            SnapshotInput {
                time: test_time(1),
                camera: eye,
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::default(),
                entity_prev_skin_slices: &SkinSlices::default(),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![Mat4::IDENTITY],
                selected_entity: None,
                extensions: Default::default(),
            },
        );
        assert_eq!(frame.scene.instance_count(), 1);
        let first = frame.scene.instances().next().unwrap();
        assert_eq!(
            first.model_at(DVec3::X * x),
            first.previous_model_at(DVec3::X * x)
        );
        let result = (first.entity(), *first.transform(), *first.bounds());
        let ptr = frame.scene.skin_matrices.as_ptr();
        let (source, skin) = cache.resume_frame(frame.into_buffers());
        assert_eq!(source, Some(1));
        assert_eq!(skin, [Mat4::IDENTITY]);
        assert_eq!(ptr, skin.as_ptr());
        result
    };
    let mut cache = ExtractionCache::default();
    let first = extract(&w, &mut cache, 0.);
    assert_eq!(cache.reused_items, 0);
    let next = extract(&w, &mut cache, 1000.);
    assert_eq!(cache.reused_items, 1);
    assert_eq!(next.1.model_at(DVec3::X * 1000.).w_axis.x, -988.);
    assert_eq!(
        next.2.center_at(DVec3::X * 1000.).x,
        first.2.center_at(DVec3::ZERO).x - 1000.
    );
    w.set_world_transform(first.0, DVec3::X * 15., Quat::IDENTITY, None);
    assert_eq!(
        extract(&w, &mut cache, 10.)
            .1
            .model_at(DVec3::X * 10.)
            .w_axis
            .x,
        5.
    );
    assert_eq!(cache.reused_items, 0);
    assets.insert_named("unrelated", primitives::unit_cube());
    let _ = extract(&w, &mut cache, 0.);
    assert_eq!(cache.reused_items, 1);
    let mut changed = primitives::unit_cube();
    changed.bounds_radius = 35.;
    assets.insert_with_id(mesh.id, changed);
    assert_eq!(extract(&w, &mut cache, 0.).2.radius, 35.);
    w.update_streaming(DVec3::splat(5000.)).unwrap();
    w.update_streaming(DVec3::ZERO).unwrap();
    let fresh = extract(&w, &mut cache, 0.);
    assert_ne!(first.0, fresh.0);
    assert_eq!(fresh.1.position.x, 12.);
}

#[test]
fn typed_skin_and_surface_columns_are_independent_of_parent_and_history() -> anyhow::Result<()> {
    use engine_world::{
        ClusterGeometryComponent, GeometryMode, MaterialComponent, MaterialInstanceComponent,
        MeshComponent, SkinComponent, TextureOverrideComponent,
    };
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("box", primitives::unit_cube());
    let base = assets.insert_named("stone", MaterialAsset::default());
    let mut w = World::new(Default::default(), 1)?;
    let root = w.spawn(Default::default())?;
    let part = w.spawn(Default::default())?;
    let other = w.spawn(EntitySpawnDesc {
        mesh: mesh.id,
        ..Default::default()
    })?;
    w.attach(other, root);
    w.insert_bundle(
        part,
        (
            MeshComponent(mesh.id),
            MaterialComponent(base.id),
            MaterialInstanceComponent(AssetId(2)),
            TextureOverrideComponent(AssetId(3)),
            SkinComponent { pose_source: root },
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                allow_voxel_fallback: false,
            },
        ),
    );
    let capture = |world: &World| {
        ExtractionCache::default().extract(
            world,
            &assets,
            SnapshotInput {
                time: test_time(1),
                camera: test_camera(),
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::from([(root, (2, 2))]),
                entity_prev_skin_slices: &SkinSlices::from([(root, (0, 2))]),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![Mat4::IDENTITY; 4],
                selected_entity: None,
                extensions: Default::default(),
            },
        )
    };
    let a = capture(&w);
    let b = a.scene.instance_batches().next().unwrap();
    assert_eq!(b.entities, [part, other]);
    assert_eq!(b.geometry[0].policy.mode, GeometryMode::Traditional);
    assert_eq!(
        b.surfaces[0].material,
        engine_assets::MaterialKey {
            base: base.id,
            parameters: AssetId(2),
            textures: AssetId(3)
        }
    );
    assert_eq!(
        (b.skins[0].offset, b.skins[0].previous, b.skins[0].count),
        (2, 0, 2)
    );
    assert_eq!(b.skins[1].count, 0);
    w.despawn(root);
    let recycled = w.spawn(Default::default())?;
    assert_eq!(root.index, recycled.index);
    let stale = capture(&w);
    assert_eq!(
        stale
            .scene
            .instances()
            .find(|v| v.entity() == part)
            .unwrap()
            .skin()
            .count,
        0
    );
    assert_eq!(b.skins[0].count, 2);
    Ok(())
}

#[test]
fn gpu_native_zero_flattening_assembly_extracts_single_item_with_skin_and_tight_bounds() {
    let assets = AssetRegistry::new();
    let mut trunk = primitives::unit_cube();
    skin_foliage_mesh(&mut trunk);
    let mut bough = primitives::unit_cube();
    skin_foliage_mesh(&mut bough);
    let trunk_h = assets.insert_named("test_trunk", trunk);
    let bough_h = assets.insert_named("test_bough", bough);
    let mat_h = assets.insert_named("test_mat", MaterialAsset::default());

    let asm_h = assets.insert_named(
        "test_conifer_assembly",
        NaniteAssemblyAsset {
            name: "test_conifer_assembly".into(),
            parts: vec![
                NaniteAssemblyPart {
                    name: "trunk".into(),
                    mesh: trunk_h,
                    material: mat_h,
                    is_foliage: false,
                    triangle_count: 12,
                },
                NaniteAssemblyPart {
                    name: "bough".into(),
                    mesh: bough_h,
                    material: mat_h,
                    is_foliage: true,
                    triangle_count: 12,
                },
            ],
            placements: vec![
                AssemblyPartPlacement {
                    part_index: 0,
                    local_transform: Mat4::IDENTITY,
                    bone_index: 0,
                    tint: [1.0; 4],
                },
                AssemblyPartPlacement {
                    part_index: 1,
                    local_transform: Mat4::from_translation(Vec3::new(1.5, 3.0, 0.0)),
                    bone_index: 2,
                    tint: [0.9, 1.0, 0.9, 1.0],
                },
                AssemblyPartPlacement {
                    part_index: 1,
                    local_transform: Mat4::from_translation(Vec3::new(-1.5, 3.5, 0.0)),
                    bone_index: 3,
                    tint: [0.95, 1.0, 0.95, 1.0],
                },
            ],
            bounds_radius: 4.5,
        },
    );

    let mut world = World::new(StreamingConfig::default(), 4).expect("create world");
    let e0 = world
        .spawn(EntitySpawnDesc {
            name: "ZeroFlattenTree0".into(),
            world_position: DVec3::new(10.0, 0.0, 20.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::splat(1.2),
            bounds_radius: 4.5,
            tags: EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::WIND_ANIMATED
                | EntityTags::CLUSTER_LOD
                | EntityTags::PERSISTENT,
            assembly: asm_h.id,
            ..Default::default()
        })
        .expect("spawn assembly 0");
    let e1 = world
        .spawn(EntitySpawnDesc {
            name: "ZeroFlattenTree1".into(),
            world_position: DVec3::new(25.0, 0.0, 40.0),
            rotation: Quat::from_rotation_y(1.0),
            scale: Vec3::ONE,
            bounds_radius: 4.5,
            tags: EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::WIND_ANIMATED
                | EntityTags::CLUSTER_LOD
                | EntityTags::PERSISTENT,
            assembly: asm_h.id,
            ..Default::default()
        })
        .expect("spawn assembly 1");

    // Zero flattened child entities, zero CPU bone_attachments!
    assert!(
        world
            .query::<engine_world::BoneSocketAttachment>()
            .next()
            .is_none()
    );
    assert_eq!(world.query::<engine_world::AssemblyComponent>().count(), 2);

    let cam = test_camera();
    let mut history = ExtractionCache::default();
    let snap = history.extract(
        &world,
        &assets,
        SnapshotInput {
            time: test_time(1),
            camera: cam,
            prev_view_proj: Mat4::IDENTITY,
            entity_skin_slices: &SkinSlices::default(),
            entity_prev_skin_slices: &SkinSlices::default(),
            foliage_skin_base: Some(0),
            prev_foliage_skin_base: Some((FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT) as u32),
            skin_matrices: vec![Mat4::IDENTITY; FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT * 2],
            selected_entity: None,
                extensions: Default::default(),
        },
    );
    assert_eq!(
        snap.scene.instance_count(),
        2,
        "2 assembly entities must emit 2 items (zero flattening!)"
    );
    for item in snap.scene.instances() {
        assert_eq!(item.geometry().assembly, asm_h.id);
        assert_ne!(item.skin().offset, u32::MAX);
        assert_eq!(item.skin().count as usize, FOLIAGE_BONE_COUNT);
        assert_eq!(
            (item.skin().previous - item.skin().offset) as usize,
            FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT
        );
        assert!(item.motion_valid());
        assert!(item.bounds().radius >= 4.5);
    }

    // Rigid placements inherit their parent palette even without vertex weights.
    assets.insert_with_id(trunk_h.id, primitives::unit_cube());
    assets.insert_with_id(bough_h.id, primitives::unit_cube());
    let count = FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT;
    let rigid = history.extract(
        &world,
        &assets,
        SnapshotInput {
            time: test_time(2),
            camera: test_camera(),
            prev_view_proj: Mat4::IDENTITY,
            entity_skin_slices: &SkinSlices::default(),
            entity_prev_skin_slices: &SkinSlices::default(),
            foliage_skin_base: Some(0),
            prev_foliage_skin_base: Some(count as u32),
            skin_matrices: vec![Mat4::IDENTITY; count * 2],
            selected_entity: None,
                extensions: Default::default(),
        },
    );
    assert_eq!(rigid.scene.instance_count(), 2);
    for item in rigid.scene.instances() {
        assert_eq!(item.skin().count as usize, FOLIAGE_BONE_COUNT);
        assert_eq!(item.skin().previous, item.skin().offset + count as u32);
    }

    world.despawn(e0);
    world.despawn(e1);
    assert!(
        world
            .query::<engine_world::AssemblyComponent>()
            .next()
            .is_none()
    );
}

#[test]
fn static_mesh_and_cluster_handles_share_their_page_through_physics_activation()
-> anyhow::Result<()> {
    use engine_world::{ChunkBlueprint, ClusterGeometryComponent, GeometryMode};
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("static", primitives::unit_cube());
    let mut w = World::new(Default::default(), 1)?;
    let desc = EntitySpawnDesc {
        tags: EntityTags::VISIBLE
            | EntityTags::CAST_SHADOW
            | EntityTags::STATIC_COLLIDER
            | EntityTags::PHYSICS_CAPABLE,
        physics_proxy: AssetId(84),
        mesh: mesh.id,
        ..Default::default()
    };
    w.register_chunk_blueprint(ChunkBlueprint {
        shared_entities: vec![
            desc.clone(),
            EntitySpawnDesc {
                tags: desc.tags | EntityTags::CLUSTER_LOD,
                world_position: DVec3::X,
                ..desc
            },
        ],
        ..Default::default()
    });
    let mut cache = ExtractionCache::default();
    w.update_streaming(DVec3::ZERO)?;
    let first = w
        .query::<engine_world::MeshComponent>()
        .map(|(id, _)| id)
        .find(|id| w.world_position(*id) == Some(DVec3::ZERO))
        .unwrap();
    w.insert_component(
        first,
        ClusterGeometryComponent {
            mode: GeometryMode::Traditional,
            ..Default::default()
        },
    );
    let mut old = None;
    for (f, phys_on) in [false, true, false, true, false].into_iter().enumerate() {
        w.set_entity_domain_active(first, engine_world::SimulationDomain::Physics, phys_on);
        w.update_streaming(DVec3::ZERO)?;
        let frame = cache.extract(
            &w,
            &assets,
            SnapshotInput {
                time: test_time(f as u64 + 1),
                camera: test_camera(),
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::default(),
                entity_prev_skin_slices: &SkinSlices::default(),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![],
                selected_entity: None,
                extensions: Default::default(),
            },
        );
        let scene = frame.scene;
        assert_eq!(scene.instance_count(), 2);
        for item in scene.instances() {
            assert!(item.geometry().cast_shadow && !item.dynamic());
            assert_eq!(item.geometry().mesh.id, mesh.id);
            assert_eq!(
                item.geometry().policy.mode,
                if item.entity() == first {
                    GeometryMode::Traditional
                } else {
                    GeometryMode::ClusterLod
                }
            );
        }
        if f >= 2 {
            assert_eq!(cache.render_world.stats().shared, 1);
            let page = |s: &RenderScene| s.instance_batches().next().unwrap().geometry.as_ptr();
            assert_eq!(page(old.as_ref().unwrap()), page(&scene));
        }
        old = Some(scene);
    }
    Ok(())
}

#[test]
fn local_lights_compete_by_influence_and_keep_stable_membership() -> anyhow::Result<()> {
    use crate::layout::MAX_LIGHTS;
    use engine_world::LightComponent;
    let mut world = World::new(Default::default(), 8)?;
    let mut add = |z, light| {
        world.spawn(EntitySpawnDesc {
            tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
            world_position: DVec3::new(0., 0., z),
            light: Some(light),
            ..Default::default()
        })
    };
    let point = |power| LightComponent::point([1.; 3], power, 12., 0.1);
    let mut distant = Vec::new();
    for _ in 0..MAX_LIGHTS + 32 {
        distant.push(add(-120., point(1.))?);
    }
    let near = add(-2., point(90.))?;
    let rear = add(25., point(1e5))?;
    let far = crate::layout::LIGHT_GRID_FAR_METRES as f64;
    let beyond = add(-far - 13., point(1e12))?;
    let straddling = add(-far - 11., point(1e12))?;
    let tube = add(
        13.,
        LightComponent {
            kind: LightKind::TubeArea {
                length: 8.,
                radius: 0.1,
                range: 11.,
            },
            ..point(100.)
        },
    )?;
    let sun = add(
        0.,
        LightComponent::directional([1.; 3], 1., 0.5, 0.).with_casts_shadows(true),
    )?;
    let mut cache = ExtractionCache::default();
    let mut extract = |w: &World, tick, epoch| {
        cache
            .extract(
                w,
                &AssetRegistry::new(),
                SnapshotInput {
                    time: engine_core::time::FrameTime {
                        history_epoch: epoch,
                        ..test_time(tick)
                    },
                    camera: test_camera(),
                    prev_view_proj: Mat4::IDENTITY,
                    entity_skin_slices: &SkinSlices::default(),
                    entity_prev_skin_slices: &SkinSlices::default(),
                    foliage_skin_base: None,
                    prev_foliage_skin_base: None,
                    skin_matrices: vec![],
                    selected_entity: None,
                extensions: Default::default(),
                },
            )
            .scene
    };
    let first = extract(&world, 1, 1);
    assert_eq!(first.lights.len(), MAX_LIGHTS as usize);
    assert_eq!(first.light_load, [MAX_LIGHTS + 38, 36]);
    assert!(!first.light_entities.contains(&beyond));
    assert!(first.light_entities.contains(&straddling));
    assert_eq!(
        first.light_entities[first.primary_shadow_light_idx as usize],
        sun
    );
    assert!(first.light_entities.contains(&near));
    assert!(first.light_entities.contains(&tube));
    assert!(!first.light_entities.contains(&rear));
    let new = distant.pop().unwrap();
    assert!(!first.light_entities.contains(&new));
    world.insert_component(new, point(1.1));
    assert!(
        first
            .light_history
            .iter()
            .all(|r| r.previous_index == u32::MAX && r.power_ratio == 0.)
    );
    world.insert_component(near, point(180.));
    let next = extract(&world, 2, 1);
    assert_eq!(next.light_entities, first.light_entities);
    let ratio = |scene: &RenderScene, id| {
        scene.light_history[scene.light_entities.iter().position(|&i| i == id).unwrap()].power_ratio
    };
    assert_eq!(ratio(&next, near), 0.5);
    assert_eq!(ratio(&next, tube), 1.);
    world.despawn(next.light_entities[1]);
    let shifted = extract(&world, 3, 1);
    assert_eq!(ratio(&shifted, near), 1.);
    assert_eq!(ratio(&shifted, new), 0.);
    let mut moved = false;
    for (index, (&id, record)) in shifted
        .light_entities
        .iter()
        .zip(&shifted.light_history)
        .enumerate()
    {
        if id == new {
            assert_eq!(record.previous_index, u32::MAX);
        } else if record.previous_index != u32::MAX {
            let old = record.previous_index as usize;
            assert_eq!(next.light_entities[old], id);
            moved |= old != index;
        }
    }
    assert!(moved, "the test must exercise index relocation");
    let cut = extract(&world, 4, 4);
    assert!(cut.light_entities.contains(&new));
    assert!(
        cut.light_history
            .iter()
            .all(|r| r.previous_index == u32::MAX && r.power_ratio == 0.)
    );
    Ok(())
}

#[test]
fn directional_shadow_uses_the_selected_light_independent_of_sky_elevation() {
    let mut cam = test_camera();
    let toward = Vec3::new(-0.3, 0.4, 0.6).normalize();
    let key = GpuLight {
        dir_and_type: (-toward).extend(0.).to_array(),
        shape_params: [0.5, 0., 0., 2.],
        ..GpuLight::zeroed()
    };
    let mut prior = None;
    for elevation in [-0.05, 0.0, 0.02, 0.06, 0.1] {
        cam.sun_toward_sky = Vec3::new(1., elevation, 0.).normalize();
        cam.moon_toward_sky = -cam.sun_toward_sky;
        let shadow = ShadowView::new(&cam, Some(&key));
        let vsm = shadow.clipmaps();
        let matrix = Mat4::from_cols_array_2d(&vsm.world_to_sun);
        assert!(matrix.transform_vector3(toward).abs_diff_eq(Vec3::Z, 1e-6));
        assert!(shadow.direction_radius.truncate().abs_diff_eq(toward, 1e-6));
        assert!((shadow.direction_radius.w - 0.5_f32.to_radians().tan()).abs() < 1e-6);
        let projection = shadow.far_projection();
        let offset = projection.transform_vector3(toward);
        assert!(offset.x.abs() < 1e-6 && offset.y.abs() < 1e-6 && offset.z > 0.);
        let current = (vsm.levels, projection);
        if let Some(before) = prior {
            assert_eq!(
                before, current,
                "sky motion moved a fixed directional light"
            );
        }
        prior = Some(current);
        let natural = ShadowView::new(&cam, None);
        assert!(natural.direction_radius.y >= 0.);
        assert_ne!(natural.clipmaps().levels[0][3], vsm.levels[0][3]);
    }
}

#[test]
fn far_shadow_stays_texel_snapped_after_large_world_translation() {
    let mut cam = test_camera();
    let texel = 1440. / f64::from(crate::layout::FAR_SHADOW_RES);
    let mut reference = None;
    for origin in [DVec3::ZERO, DVec3::new(1e8, -3e7, -1e8)] {
        cam.world_pos = origin * texel;
        cam.target = cam.world_pos + DVec3::new(0.17, 0., -10.);
        let view = ShadowView::new(&cam, None);
        let far = view.far_projection();
        let centre = far.transform_point3((cam.target - cam.world_pos).as_vec3());
        assert!(centre.x.abs() <= 1. / 2048. && centre.y.abs() <= 1. / 2048.);
        assert!((0.0..1.0).contains(&centre.z));
        if let Some(m) = reference {
            assert!(far.abs_diff_eq(m, 1e-6));
        }
        reference = Some(far);
    }
}

#[test]
fn fast_geo_zero_entity_extraction_reuses_shared_batch_and_unmounts_cleanly() -> anyhow::Result<()>
{
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("fg_rock", engine_assets::primitives::unit_cube());
    let mut world = World::new(Default::default(), 1)?;

    let mut page = engine_world::FastGeoPage::new(glam::IVec3::ZERO, 0);
    for i in 0..32u32 {
        page.instances.push(engine_world::FastGeoInstance {
            world_position: DVec3::new(i as f64 * 2.0, 0.0, 0.0),
            mesh: mesh.id,
            ..Default::default()
        });
    }
    world.mount_fast_geo_page(std::sync::Arc::new(page));
    assert_eq!(world.arena().used_blocks_count(), 0);

    let mut cache = ExtractionCache::default();
    let empty_skins = SkinSlices::default();
    let make_input = |frame: u64| SnapshotInput {
        time: test_time(frame),
        camera: test_camera(),
        prev_view_proj: Mat4::IDENTITY,
        entity_skin_slices: &empty_skins,
        entity_prev_skin_slices: &empty_skins,
        foliage_skin_base: None,
        prev_foliage_skin_base: None,
        skin_matrices: vec![],
        selected_entity: None,
                extensions: Default::default(),
    };

    let s1 = cache.extract(&world, &assets, make_input(1));
    assert_eq!(s1.scene.instance_count(), 32);
    let ptr1 = s1
        .scene
        .instance_batches()
        .next()
        .unwrap()
        .geometry
        .as_ptr();

    // Steady frame 2 reuses the exact same Arc<RenderColumns> batch in O(1)!
    let s2 = cache.extract(&world, &assets, make_input(2));
    assert_eq!(s2.scene.instance_count(), 32);
    assert_eq!(cache.reused_items, 32);
    let ptr2 = s2
        .scene
        .instance_batches()
        .next()
        .unwrap()
        .geometry
        .as_ptr();
    assert_eq!(ptr1, ptr2);

    // Unmounting clears the FastGeo batch cleanly.
    assert!(world.unmount_fast_geo_page(glam::IVec3::ZERO, 0));
    let s3 = cache.extract(&world, &assets, make_input(3));
    assert_eq!(s3.scene.instance_count(), 0);

    // Compacted `FastGeoStaticCluster` pages route directly into `StaticFrame::fast_geo_pages`
    // (persistent GPU `Blocks` + multi-threaded `RayScene` static emitter) and reuse `Arc<StaticPage>` in O(1).
    let mut cpage = engine_world::FastGeoPage::new(glam::IVec3::ZERO, 0);
    for i in 0..24u32 {
        cpage.instances.push(engine_world::FastGeoInstance {
            world_position: DVec3::new(i as f64 * 3.0, 0.0, 2.0),
            mesh: mesh.id,
            ..Default::default()
        });
    }
    cpage.compact_clusters(128.0, engine_world::FastGeoTransformMode::Auto);
    assert!(cpage.instances.is_empty() && cpage.clusters.len() == 1);
    world.mount_fast_geo_page(std::sync::Arc::new(cpage));

    let c1 = cache.extract(&world, &assets, make_input(4));
    assert_eq!(c1.scene.entity_instance_count(), 0);
    assert_eq!(c1.scene.static_frame.fast_geo_pages.len(), 1);
    assert!(c1.scene.static_frame.fast_geo_pages[0].is_fast_geo());
    assert_eq!(c1.scene.instance_count(), 24);
    let sp1 = std::sync::Arc::as_ptr(&c1.scene.static_frame.fast_geo_pages[0]);

    let c2 = cache.extract(&world, &assets, make_input(5));
    assert_eq!(cache.reused_items, 24);
    let sp2 = std::sync::Arc::as_ptr(&c2.scene.static_frame.fast_geo_pages[0]);
    assert_eq!(sp1, sp2);

    assert!(world.unmount_fast_geo_page(glam::IVec3::ZERO, 0));
    let c3 = cache.extract(&world, &assets, make_input(6));
    assert!(c3.scene.static_frame.fast_geo_pages.is_empty());
    assert_eq!(c3.scene.instance_count(), 0);
    Ok(())
}

#[test]
fn snapshot_extensions_dynamic_lights_project_into_scene_lights() -> anyhow::Result<()> {
    let assets = AssetRegistry::new();
    let world = World::new(Default::default(), 1)?;
    let mut cache = ExtractionCache::default();
    let empty_slices = SkinSlices::default();
    let cam = test_camera();
    let mut extensions = engine_render_api::SnapshotExtensions::new();
    extensions.insert(engine_render_api::DynamicLightPacket(vec![
        engine_render_api::DynamicPointLight {
            position: (cam.world_pos + (cam.target - cam.world_pos).normalize() * 4.0).to_array(),
            color: [1.0, 0.4, 0.1],
            intensity: 42.0,
            range: 14.0,
            radius: 0.3,
        },
    ]));
    let snap = cache.extract(
        &world,
        &assets,
        SnapshotInput {
            time: test_time(1),
            camera: cam,
            prev_view_proj: Mat4::IDENTITY,
            entity_skin_slices: &empty_slices,
            entity_prev_skin_slices: &empty_slices,
            foliage_skin_base: None,
            prev_foliage_skin_base: None,
            skin_matrices: Vec::new(),
            selected_entity: None,
            extensions,
        },
    );
    assert_eq!(snap.scene.lights.len(), 1);
    assert_eq!(snap.scene.lights[0].color_and_power[3], 42.0);
    assert_eq!(snap.scene.secondary_lights.len(), 1);
    Ok(())
}
