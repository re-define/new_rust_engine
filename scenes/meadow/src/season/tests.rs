use super::*;
use engine_render_api::{CameraSnapshot, RenderConfig, SnapshotExtensions};
use engine_sim::authoring::{EntitySpawnDesc, EntityTags, GpuWorldSurfaceParams};
use engine_sim::{EnvironmentConfigExtractor, ExtractContext, WorldExtractor};

#[test]
fn stable_season_extracts_without_publishing_duplicate_surface_changes() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 1)?;
    let summer = palette::summer_surface();
    world.insert_resource(summer);
    let camera = CameraSnapshot {
        world_pos: DVec3::ZERO,
        target: DVec3::NEG_Z,
        fov_y_rad: 1.0,
        near: 0.1,
        aspect: 1.0,
        width: 128,
        height: 128,
        hour_of_day: 13.5,
        sun_toward_sky: Vec3::Y,
        moon_toward_sky: Vec3::NEG_Y,
        wind_strength: 0.5,
        exposure_ev: 0.0,
        jitter_ndc: [0.0; 2],
    };
    for (autumn, winter, changed, retint) in [
        (0.0, 0.0, false, false),
        (0.5, 0.0, true, true),
        (1.0, 0.0, true, true),
        (1.0, 0.5, true, false),
        (1.0, 1.0, true, false),
        (1.0, 1.0, false, false),
        (0.0, 0.0, true, true),
    ] {
        let tick = world.change_tick();
        let cursor = world.structural_event_seq();
        assert_eq!(palette::update_surface(&mut world, autumn, winter), retint);
        let mut config = RenderConfig::default();
        EnvironmentConfigExtractor.extract(
            &mut world,
            &mut ExtractContext {
                dt: 1.0 / 60.0,
                camera: &camera,
                render_config: &mut config,
                extensions: &mut SnapshotExtensions::new(),
            },
        )?;
        let surface = config.world_surface;
        assert_eq!(surface.palette_r, summer.palette_r);
        assert_eq!(surface.palette_weight, autumn);
        assert_eq!(surface.coat_altitude, [-12.0, -8.0, winter * winter, 1.0]);
        assert_eq!(
            world.is_resource_changed::<GpuWorldSurfaceParams>(tick),
            changed
        );
        assert_eq!(
            world.structural_events_since(cursor).count(),
            usize::from(changed)
        );
    }
    Ok(())
}

#[test]
fn autumn_grade_maps_both_ground_colors_without_recoloring_the_path() {
    let surface = palette::summer_surface();
    let grade =
        glam::Mat3::from_cols_array_2d(&[surface.palette_r, surface.palette_g, surface.palette_b])
            .transpose();
    let [r, g, b, _] = palette::GROUND;
    let ground = Vec3::new(r, g, b);
    let patch = Vec3::from_array(palette::PATCH);
    let path = Vec3::from_array(palette::FOOTPATH);
    for (input, expected) in [
        (ground, Vec3::new(0.42, 0.25, 0.06)),
        (patch, Vec3::new(0.58, 0.34, 0.08)),
        (path, path),
    ] {
        assert!((grade * input).abs_diff_eq(expected, 1e-6));
    }
}

#[test]
fn winter_prop_recovers_full_scale_and_stable_weights_skip_entity_work() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 1)?;
    let entity = world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT,
        ..Default::default()
    })?;
    let prop = SeasonalProp {
        entity,
        base_scale: Vec3::new(1., 2., 3.),
        base_pos: DVec3::ZERO,
        base_rot: Quat::IDENTITY,
    };
    let mut weight = 0.0;
    for next in [0.6, 0.9995, 1.0] {
        update_group(&mut world, &mut weight, next, std::iter::once(&prop));
    }
    assert!(world.is_visible(entity));
    assert_eq!(
        world.get_row(entity).unwrap().transform.scl(),
        prop.base_scale
    );
    update_group(
        &mut world,
        &mut weight,
        1.0,
        std::iter::once(&prop).inspect(|_| panic!("steady weight scanned a prop")),
    );
    update_group(&mut world, &mut weight, 0.01, std::iter::once(&prop));
    assert!(!world.is_visible(entity));
    Ok(())
}
