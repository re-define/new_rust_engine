use super::*;

#[test]
fn uneven_waypoints_share_speed_and_avoid_overshooting_tight_corners() {
    let keys = [
        (0., -30., 176., 5.),
        (0.18, 0., 178., 78.),
        (0.3, 1., -177., 4.),
        (1., 1., -102., 10.),
    ]
    .map(|(t, x, yaw, focal): (f32, f32, f32, f32)| {
        let eye = Vec3::X * x;
        let (s, c) = yaw.to_radians().sin_cos();
        Key {
            t,
            eye,
            target: eye + Vec3::new(s, 0., c) * focal,
        }
    });
    let path = CameraPath {
        tour_seconds: 10.,
        fly_speed: 8.,
        fov_y_degrees: 61.,
        near: 0.1,
        keys: keys.into(),
    };
    path.validate().unwrap();
    for i in 0..=1000 {
        let t = i as f32 / 1000.;
        let (eye, target) = path.sample(t);
        if (0.18..=0.3).contains(&t) {
            assert!((0.0..=1.0).contains(&eye.x));
            assert!((target - eye).normalize().z < -0.99);
        }
        if t >= 0.3 {
            assert_eq!(eye.x, 1.);
        }
    }
    let x = |t| path.sample(t).0.x;
    let left = x(0.18) - x(0.17999);
    let right = x(0.18001) - x(0.18);
    assert!((left / right - 1.).abs() < 0.02);
}

fn path(t: f32) -> (DVec3, DVec3) {
    let eye = DVec3::X * t as f64 * 100.0;
    (eye, eye + DVec3::NEG_Z * 200.0)
}

fn press(code: u32) -> InputEvent {
    InputEvent::KeyState {
        code,
        pressed: true,
    }
}

#[test]
fn scene_and_free_camera_never_consume_the_same_movement() {
    let mut camera = CameraController::new(path(0.), 7.);
    let mut scene = crate::SceneControls::new(engine_core::EntityId::new(1, 1), path(0.), [""; 3]);
    let drag = InputEvent::MouseDelta { dx: 14., dy: 3. };
    camera.route_input(press(KEY_W), Some(&mut scene));
    camera.route_input(drag, Some(&mut scene));
    assert!(camera.touring() && scene.input.actions.held(KEY_W));
    assert!(camera.following_scene());
    assert_eq!(scene.input.drag.x, 14.);
    assert_eq!(camera.held, 0);
    camera.route_input(InputEvent::ToggleTour, Some(&mut scene));
    camera.route_input(press(KEY_W), Some(&mut scene));
    camera.route_input(drag, Some(&mut scene));
    assert!(!camera.touring() && !scene.input.actions.held(KEY_W));
    assert!(!camera.following_scene());
    assert_eq!(scene.input.drag.x, 0.);
    assert_ne!(camera.held, 0);
    camera.route_input(InputEvent::ToggleTour, Some(&mut scene));
    assert!(camera.touring() && !scene.input.actions.pressed(KEY_W));
    assert!(!camera.following_scene());
    camera.step(0.7, 30., path);
    assert!(camera.following_scene());
    assert_eq!(camera.held, 0);
    camera.route_input(drag, None);
    assert!(!camera.touring());
}

#[test]
fn translation_and_braking_are_frame_rate_independent() {
    let travel = |fps: u32, diagonal: bool| {
        let mut c = CameraController::new(path(0.0), 24.0);
        c.input(press(KEY_W));
        if diagonal {
            c.input(press(KEY_D));
        }
        for _ in 0..fps {
            c.step(1.0 / fps as f32, 34.0, path);
        }
        c.input(InputEvent::KeyState {
            code: KEY_W,
            pressed: false,
        });
        c.input(InputEvent::KeyState {
            code: KEY_D,
            pressed: false,
        });
        for _ in 0..fps {
            c.step(1.0 / fps as f32, 34.0, path);
        }
        c.pose.eye
    };
    let a = travel(30, false);
    let b = travel(144, false);
    assert!(a.z < -22.0 && a.distance(b) < 1e-5);
    let diag = travel(60, true);
    assert!(diag.x > 0.0 && (diag.length() - a.length()).abs() < 1e-5);
}

#[test]
fn handoff_keeps_focus_and_can_interrupt_blend() {
    let mut c = CameraController::new(path(0.0), 24.0);
    let view = c.step(0.01, 30.0, path);
    c.input(InputEvent::ToggleTour);
    let free = c.step(0.02, 30.0, path);
    assert!(view.0.distance(free.0) < 1e-8 && view.1.distance(free.1) < 1e-8);
    c.input(InputEvent::Pan { dx: 100.0, dy: 0.0 });
    let away = c.pose.eye;
    assert!(away.distance(view.0) > 3.0);
    c.input(InputEvent::ToggleTour);
    let resuming = c.step(0.01, 30.0, path).0;
    assert!(resuming.distance(away) < 0.01);
    c.input(InputEvent::MouseDelta {
        dx: 10.0,
        dy: -10.0,
    });
    assert!(!c.touring());
    assert!(c.pose.forward().x > 0.0 && c.pose.forward().y > 0.0);
    c.input(InputEvent::ToggleTour);
    for _ in 0..45 {
        c.step(1.0 / 60.0, 30.0, path);
    }
    assert!(c.transition.is_none() && c.touring());
}

#[test]
fn analog_speed_is_proportional_and_reset_stops_both_devices() {
    let mut c = CameraController::new(path(0.0), 24.0);
    let mut full = CameraController::new(path(0.0), 24.0);
    c.input(InputEvent::Axes {
        movement: [0., 0.25],
        lift: 0.,
    });
    full.input(press(KEY_W));
    let distance = c.step(0.05, 1.0, path).0.z;
    assert!(distance < 0.);
    assert!((distance * 4. - full.step(0.05, 1.0, path).0.z).abs() < 1e-8);
    c.input(press(KEY_CTRL));
    c.input(press(KEY_SHIFT));
    assert!(c.step(0.05, 1.0, path).0.y < 0.0);
    c.input(InputEvent::Reset);
    let eye = c.pose.eye;
    assert_eq!(c.step(0.05, 1.0, path).0, eye);
    assert_eq!(c.held, 0);
    assert!(c.pose.forward().is_finite());
    c.input(InputEvent::Scroll { delta: 1000.0 });
    assert_eq!(c.speed(), MAX_SPEED);
    c.input(InputEvent::Scroll { delta: -1000.0 });
    assert_eq!(c.speed(), MIN_SPEED);
}

#[test]
fn open_path_reverses_without_jump() {
    let mut c = CameraController::new(path(0.0), 24.0);
    let mut last = c.pose.eye;
    for _ in 0..110 {
        let next = c.step(0.01, 1.0, path).0;
        assert!(next.distance(last) < 1.001);
        last = next;
    }
    assert!((last.x - 90.0).abs() < 0.001);
}
