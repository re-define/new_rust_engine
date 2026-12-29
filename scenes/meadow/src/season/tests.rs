use super::*;
use engine_sim::authoring::{EntitySpawnDesc, EntityTags};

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
