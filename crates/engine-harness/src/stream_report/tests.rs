use super::View;
use super::catalog::{Catalog, compare};
use engine_core::{AssetId, EntityId};
use engine_render_api::CameraSnapshot;
use glam::{DVec3, DVec4, Mat3, Vec3};

fn point(position: DVec3) -> (DVec3, DVec4) {
    (position, position.extend(0.))
}

#[test]
fn distinguish_repeated_meshes_with_a_shared_pivot() {
    let mut c = Catalog::default();
    for i in 0..=4 {
        c.insert(
            point(DVec3::ZERO),
            Mat3::from_rotation_y(i as f32 * std::f32::consts::FRAC_PI_2),
            AssetId(1),
            AssetId(2),
            None,
            None,
        );
    }
    assert_eq!(c.entries.len(), 4);
    assert_eq!(c.coincident, 1);
}

#[test]
fn distinguish_representation_and_generation_changes_from_holes() {
    let view = View {
        eye: DVec3::ZERO,
        forward: DVec3::Z,
        right: -DVec3::X,
        up: DVec3::Y,
        tan_x: 1.,
        tan_y: 1.,
        near: 0.1,
        focal: 540.,
    };
    let (mut a, mut b) = (Catalog::default(), Catalog::default());
    for (c, i) in [(&mut a, 1), (&mut b, 2)] {
        c.insert(
            point(DVec3::Z * 10.),
            Mat3::IDENTITY,
            AssetId(4),
            AssetId(1),
            None,
            (i == 2).then_some(5),
        );
        c.insert(
            point(DVec3::Z * 20.),
            Mat3::IDENTITY,
            AssetId(5),
            AssetId(1),
            Some(EntityId {
                index: 3,
                generation: i,
            }),
            None,
        );
    }
    for p in [DVec3::Z * 60., -DVec3::Z, DVec3::X * 2. + DVec3::Z] {
        a.insert(point(p), Mat3::IDENTITY, AssetId(4), AssetId(1), None, None);
    }
    b.insert(
        point(DVec3::Z * 300.),
        Mat3::IDENTITY,
        AssetId(7),
        AssetId(1),
        None,
        None,
    );
    for (c, id) in [(&mut a, 6), (&mut b, 7)] {
        c.insert(
            point(DVec3::Z * 280.),
            Mat3::IDENTITY,
            AssetId(3),
            AssetId(1),
            None,
            Some(id),
        );
    }
    b.simplified
        .insert(7, (DVec3::Z * 270., DVec3::Z * 290., 0.75));
    let ch = compare(&a, &b, &view);
    assert_eq!(ch.events, [1, 1]);
    assert_eq!(ch.within, [1, 2]);
    assert_eq!(ch.nearest, [Some(300.), Some(60.)]);
    assert_eq!((ch.representations, ch.replacements), (2, 1));
    assert_eq!(ch.nearest_representation, Some(10.));
    assert_eq!(ch.simplified_changes, 1);
    assert_eq!(ch.nearest_simplified, Some(280.));
    assert_eq!(ch.max_visible_error_px, 1.5);
    assert_eq!(ch.surfaces_within, [1, 2]);
    let back = compare(&b, &a, &view);
    assert_eq!(back.simplified_changes, 1);
    assert_eq!(back.max_visible_error_px, 0.);

    // Pivot outside the frustum, while the elevated part reaches into view.
    let pivot = DVec3::new(300., 0., 160.);
    let sphere = DVec3::new(108., 0., 100.).extend(20.);
    b.insert(
        (pivot, sphere),
        Mat3::IDENTITY,
        AssetId(9),
        AssetId(1),
        None,
        None,
    );
    let extended = compare(&a, &b, &view);
    assert_eq!(extended.events, ch.events);
    assert_eq!(extended.surfaces_within, [2, 3]);
}

#[test]
fn vertical_overhead_view_stays_finite_and_detects_visible_targets() {
    let camera = CameraSnapshot {
        world_pos: DVec3::new(0.0, 50.0, 0.0),
        target: DVec3::ZERO,
        fov_y_rad: std::f32::consts::FRAC_PI_3,
        aspect: 16.0 / 9.0,
        near: 0.1,
        width: 1920,
        height: 1080,
        hour_of_day: 12.0,
        sun_toward_sky: Vec3::Y,
        moon_toward_sky: Vec3::NEG_Y,
        wind_strength: 0.0,
        exposure_ev: 0.0,
        jitter_ndc: [0.0; 2],
    };
    for target in [
        DVec3::new(0.0, 0.0, 0.0),
        DVec3::new(0.0, 100.0, 0.0),
        DVec3::new(0.0, 50.0, 0.0),
    ] {
        let eye = DVec3::new(0.0, 50.0, 0.0);
        let v = View::rendered(&camera, (eye, target));
        assert!(v.forward.is_finite());
        assert!(v.right.is_finite());
        assert!(v.up.is_finite());
        assert!((v.forward.length() - 1.0).abs() < 1e-6);
        assert!((v.right.length() - 1.0).abs() < 1e-6);
        assert!((v.up.length() - 1.0).abs() < 1e-6);
    }
    let down = View::rendered(&camera, (DVec3::new(0.0, 50.0, 0.0), DVec3::ZERO));
    assert!(down.distance(DVec3::ZERO).is_some());
    assert!(down.near_surface(DVec4::new(0.0, 0.0, 0.0, 2.0)).is_some());
}
