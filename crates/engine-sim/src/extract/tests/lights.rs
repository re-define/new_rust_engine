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
                test_input_at(
                    engine_core::time::FrameTime {
                        history_epoch: epoch,
                        ..test_time(tick)
                    },
                    test_camera(),
                ),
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
    use crate::extractor::{PreparedFrame, default_world_extractors};
    use engine_render_api::{DynamicLightPacket, DynamicPointLight, RvtFramePacket, RvtWorld};
    use engine_vfx::{VfxEmitterAsset, VfxFramePacket, VfxRenderer, VfxSystemAsset, VfxWorld};

    let mut world = World::new(Default::default(), 1)?;
    let mut rvt = RvtWorld::new();
    let volume = rvt.register_volume(Default::default());
    world.insert_resource(rvt);
    let mut effects = VfxWorld::new();
    let flash = effects.register_system(VfxSystemAsset::new("flash", 1.).with_emitter(
        VfxEmitterAsset {
            renderer: VfxRenderer::Light(Default::default()),
            ..Default::default()
        },
    ));
    let position = DVec3::NEG_Z * 4.;
    effects
        .spawn_system(flash, position, Quat::IDENTITY, 1., [1.; 3])
        .unwrap();
    let camera = test_camera();
    let mut moved = camera.clone();
    moved.world_pos.x = 268_435_456.;
    moved.target.x = moved.world_pos.x;
    let remote = effects.register_system(
        VfxSystemAsset::new("remote", 1.).with_emitter(VfxEmitterAsset::default()),
    );
    effects
        .spawn_system(
            remote,
            moved.world_pos + DVec3::X * 0.25,
            Quat::IDENTITY,
            1.,
            [1.; 3],
        )
        .unwrap();
    world.insert_resource(effects);
    let dt = 1.0 / 60.0;
    let prepared = PreparedFrame::prepare_for_views(&mut world, dt, &camera, &[moved.world_pos]);
    let mut extractors = default_world_extractors();
    let (_, mut first) = prepared.project(&camera, Default::default(), &mut extractors)?;
    let (_, again) = prepared.project(&camera, Default::default(), &mut extractors)?;
    let vfx = first.get::<VfxFramePacket>().unwrap();
    let rvt = first.get::<RvtFramePacket>().unwrap();
    assert_eq!(vfx.time_s, dt);
    let power = vfx.dynamic_lights[0].intensity;
    assert_eq!(rvt.full_invalidations, [volume]);
    assert!(std::ptr::eq(vfx, again.get::<VfxFramePacket>().unwrap()));
    assert!(std::ptr::eq(rvt, again.get::<RvtFramePacket>().unwrap()));
    let (_, remote) = prepared.project(&moved, Default::default(), &mut extractors)?;
    let projected = remote.get::<VfxFramePacket>().unwrap();
    assert_eq!(projected.time_s, dt);
    assert_eq!(projected.emitters[0].origin_scale[0], 0.25);
    assert_eq!(vfx.emitters[0].origin_scale[0], moved.world_pos.x as f32);
    assert_eq!(
        projected.dynamic_lights[0].position,
        vfx.dynamic_lights[0].position
    );
    assert!(std::ptr::eq(rvt, remote.get::<RvtFramePacket>().unwrap()));

    // Host lights append after VFX. Primary selection reorders by synthetic ID,
    // while the nearby light path preserves both producers' insertion order.
    first
        .merge::<DynamicLightPacket>()
        .0
        .push(DynamicPointLight {
            position: position.to_array(),
            color: [1.0, 0.4, 0.1],
            intensity: 42.0,
            range: 14.0,
            radius: 0.3,
        });
    let snap = ExtractionCache::default()
        .extract(
            &world,
            &AssetRegistry::new(),
            SnapshotInput {
                extensions: first,
                ..test_input_at(test_time(1), camera)
            },
        )
        .finish()?;
    assert_eq!(snap.scene.lights.len(), 2);
    assert!(
        snap.scene
            .lights
            .iter()
            .any(|l| l.color_and_power[3] == 42.)
    );
    assert_eq!(snap.scene.secondary_lights.len(), 2);
    assert_eq!(snap.scene.secondary_lights[0].color_and_power[3], power);
    assert_eq!(snap.scene.secondary_lights[1].color_and_power[3], 42.);
    let next = PreparedFrame::prepare(&mut world, dt, &moved);
    let (_, current) = next.project(&moved, Default::default(), &mut extractors)?;
    assert_eq!(current.get::<VfxFramePacket>().unwrap().time_s, 2. * dt);
    assert!(
        current
            .get::<RvtFramePacket>()
            .unwrap()
            .full_invalidations
            .is_empty()
    );
    Ok(())
}
