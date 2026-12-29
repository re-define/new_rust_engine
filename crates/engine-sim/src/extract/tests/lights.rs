use super::*;

#[test]
fn local_lights_compete_by_influence_and_keep_stable_membership() -> anyhow::Result<()> {
    use engine_render_api::layout::MAX_LIGHTS;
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
    let far = engine_render_api::layout::LIGHT_GRID_FAR_METRES as f64;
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
