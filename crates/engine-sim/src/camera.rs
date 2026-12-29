//! Camera paths and interactive navigation independent of windowing and rendering.
use crate::{InputEvent, input_keys::*};
use anyhow::{Result, ensure};
use glam::{DVec3, Vec3};
use serde::Deserialize;
use std::f64::consts::{PI, TAU};

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Key {
    t: f32,
    eye: Vec3,
    target: Vec3,
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraPath {
    pub tour_seconds: f32,
    pub fly_speed: f32,
    pub fov_y_degrees: f32,
    pub near: f32,
    keys: Vec<Key>,
}

impl CameraPath {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.tour_seconds.is_finite() && self.tour_seconds > 0.0,
            "tour_seconds must be positive"
        );
        ensure!(
            (MIN_SPEED..=MAX_SPEED).contains(&self.fly_speed),
            "invalid camera fly_speed"
        );
        ensure!(
            (1.0..179.0).contains(&self.fov_y_degrees) && self.near > 0.0 && self.near.is_finite(),
            "invalid camera lens"
        );
        ensure!(
            self.keys.len() >= 2
                && self.keys[0].t == 0.0
                && self.keys.last().unwrap().t == 1.0
                && self.keys.windows(2).all(|w| w[0].t < w[1].t),
            "camera keys must increase strictly from 0 to 1"
        );
        for k in &self.keys {
            let look = k.target - k.eye;
            ensure!(
                k.eye.is_finite()
                    && look.is_finite()
                    && look.cross(Vec3::Y).length_squared() > 1e-10,
                "invalid camera direction at t={}",
                k.t
            );
        }
        Ok(())
    }

    pub fn sample(&self, progress: f32) -> (DVec3, DVec3) {
        let t = progress.clamp(0.0, 1.0);
        let last = self.keys.len() - 1;
        let seg = self
            .keys
            .windows(2)
            .position(|w| t <= w[1].t)
            .unwrap_or(last - 1);
        let a = &self.keys[seg.saturating_sub(1)];
        let b = &self.keys[seg];
        let c = &self.keys[seg + 1];
        if t == b.t || t == c.t {
            let key = if t == b.t { b } else { c };
            return (key.eye.as_dvec3(), key.target.as_dvec3());
        }
        let d = &self.keys[(seg + 2).min(last)];
        // Interpolate in seconds along each axis. Use one tangent per key,
        // including at unevenly spaced stops. Avoid overshoot through walls.
        let [t0, t1, t2, t3] = [a, b, c, d].map(|k| f64::from(k.t));
        let span = t2 - t1;
        let u = (f64::from(t) - t1) / span;
        let spline = |[a, b, c, d]: [f64; 4]| {
            let start = tangent(b - a, c - b, t1 - t0, span);
            let end = tangent(c - b, d - c, span, t3 - t2);
            let v = 1. - u;
            b + (c - b) * (u * u * (3. - 2. * u)) + span * u * v * (v * start - u * end)
        };
        let knots = [a, b, c, d].map(|k| Pose::from_look((k.eye.as_dvec3(), k.target.as_dvec3())));
        let [a, b, c, d] = knots.map(|k| k.yaw);
        let turn = wrap(c - b);
        let pose = Pose {
            eye: DVec3::from_array(std::array::from_fn(|i| spline(knots.map(|k| k.eye[i])))),
            // Interpolate the lens direction separately. A nearby focus point
            // should not pull the eye into a turn toward a distant target.
            yaw: b + spline([wrap(a - b), 0., turn, turn + wrap(d - c)]),
            pitch: spline(knots.map(|k| k.pitch)),
            distance: spline(knots.map(|k| k.distance)),
        };
        (pose.eye, pose.eye + pose.forward() * pose.distance)
    }
}

// Shape-preserving cubic Hermite interpolation. A change of sign is a
// turning point; repeated endpoints ease to rest before reversing a tour.
fn tangent(delta0: f64, delta1: f64, h0: f64, h1: f64) -> f64 {
    if h0 <= 0. || h1 <= 0. || delta0 * delta1 <= 0. {
        return 0.;
    }
    let w0 = 2. * h1 + h0;
    let w1 = h1 + 2. * h0;
    (w0 + w1) / (w0 * h0 / delta0 + w1 * h1 / delta1)
}

const MIN_SPEED: f32 = 0.25;
const MAX_SPEED: f32 = 260.0;
const PITCH_LIMIT: f64 = 89.0 * PI / 180.0;

#[derive(Clone, Copy)]
struct Pose {
    eye: DVec3,
    yaw: f64,
    pitch: f64,
    distance: f64,
}

fn wrap(angle: f64) -> f64 {
    (angle + PI).rem_euclid(TAU) - PI
}

impl Pose {
    fn from_look((eye, target): (DVec3, DVec3)) -> Self {
        let v = target - eye;
        Self {
            eye,
            yaw: v.x.atan2(v.z),
            // Apply pitch limits to mouse input only. Authored shots
            // can look almost straight down from high altitude.
            pitch: v.y.atan2(v.x.hypot(v.z)),
            distance: v.length(),
        }
    }

    fn forward(self) -> DVec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        DVec3::new(sy * cp, sp, cy * cp)
    }

    fn blend(self, other: Self, t: f64) -> Self {
        Self {
            eye: self.eye.lerp(other.eye, t),
            yaw: self.yaw + wrap(other.yaw - self.yaw) * t,
            pitch: self.pitch + (other.pitch - self.pitch) * t,
            distance: self.distance + (other.distance - self.distance) * t,
        }
    }
}

pub struct CameraController {
    pose: Pose,
    velocity: DVec3,
    speed: f32,
    held: u32,
    stick: DVec3,
    touring: bool,
    phase: f64,
    transition: Option<(Pose, f64)>,
}

impl CameraController {
    pub fn new(look: (DVec3, DVec3), speed: f32) -> Self {
        Self {
            pose: Pose::from_look(look),
            velocity: DVec3::ZERO,
            speed: speed.clamp(MIN_SPEED, MAX_SPEED),
            held: 0,
            stick: DVec3::ZERO,
            touring: true,
            phase: 0.0,
            transition: None,
        }
    }
    pub fn touring(&self) -> bool {
        self.touring
    }
    /// The controller owns the view until the return blend has finished.
    pub fn following_scene(&self) -> bool {
        self.touring && self.transition.is_none()
    }
    pub fn speed(&self) -> f32 {
        self.speed
    }

    fn reset_input(&mut self) {
        self.held = 0;
        self.stick = DVec3::ZERO;
        self.velocity = DVec3::ZERO;
    }

    fn take_control(&mut self) {
        self.touring = false;
        self.transition = None;
    }

    /// In follow mode the scene owns movement and look. Switching cameras or
    /// losing focus clears both consumers, including keys held during the switch.
    pub fn route_input(&mut self, event: InputEvent, scene: Option<&mut crate::SceneControls>) {
        if let Some(scene) = scene {
            if matches!(event, InputEvent::ToggleTour | InputEvent::Reset) {
                scene.event(event);
            } else if self.touring {
                scene.event(event);
                return;
            }
        }
        self.input(event);
    }

    pub fn input(&mut self, event: InputEvent) {
        match event {
            InputEvent::Reset => self.reset_input(),
            InputEvent::ToggleTour => {
                self.reset_input();
                self.touring = !self.touring;
                self.transition = self.touring.then_some((self.pose, 0.0));
            }
            InputEvent::Axes {
                movement: [right, forward],
                lift,
            } => {
                self.stick = DVec3::new(right as f64, lift as f64, forward as f64);
                if self.stick != DVec3::ZERO {
                    self.take_control();
                }
            }
            InputEvent::KeyState { code, pressed } if code < 32 => {
                if pressed {
                    if matches!(
                        code,
                        KEY_W | KEY_S | KEY_A | KEY_D | KEY_E | KEY_Q | KEY_CTRL | KEY_SPACE
                    ) {
                        self.take_control();
                    }
                    self.held |= 1 << code;
                } else {
                    self.held &= !(1 << code);
                }
            }
            InputEvent::MouseDelta { dx, dy }
                if dx.is_finite() && dy.is_finite() && (dx != 0.0 || dy != 0.0) =>
            {
                self.take_control();
                // Pointer displacement already integrates time. Apply once, with no frame scaling.
                self.pose.yaw = wrap(self.pose.yaw - dx as f64 * 0.003);
                self.pose.pitch =
                    (self.pose.pitch - dy as f64 * 0.003).clamp(-PITCH_LIMIT, PITCH_LIMIT);
            }
            InputEvent::Pan { dx, dy }
                if dx.is_finite() && dy.is_finite() && (dx != 0.0 || dy != 0.0) =>
            {
                self.take_control();
                let forward = self.pose.forward();
                let right = forward.cross(DVec3::Y).normalize();
                let up = right.cross(forward);
                self.pose.eye += (up * dy as f64 - right * dx as f64) * self.speed as f64 * 0.0015;
            }
            InputEvent::Scroll { delta } if delta.is_finite() => {
                self.speed = (self.speed * 1.15_f32.powf(delta)).clamp(MIN_SPEED, MAX_SPEED);
            }
            _ => {}
        }
    }

    /// Interactive time only. Offline captures sample the authored path directly.
    pub fn step(
        &mut self,
        dt: f32,
        seconds: f32,
        sample: impl FnOnce(f32) -> (DVec3, DVec3),
    ) -> (DVec3, DVec3) {
        let dt = f64::from(dt.max(0.));
        if self.touring {
            // Unconnected endpoints reverse direction instead of teleporting across the world.
            self.phase = (self.phase + dt / seconds.max(0.001) as f64).rem_euclid(2.0);
            let progress = 1.0 - (self.phase - 1.0).abs();
            let goal = Pose::from_look(sample(progress as f32));
            self.pose = if let Some((source, elapsed)) = self.transition {
                let elapsed = elapsed + dt;
                let u = (elapsed / 0.65).min(1.0);
                self.transition = (u < 1.0).then_some((source, elapsed));
                source.blend(goal, u * u * (3.0 - 2.0 * u))
            } else {
                goal
            };
        } else {
            let down = |code: u32| self.held & (1u32 << code) != 0;
            let axis = |pos: bool, neg: bool| (i32::from(pos) - i32::from(neg)) as f64;
            let fwd = self.pose.forward();
            let right = fwd.cross(DVec3::Y).normalize();
            let motion = fwd * (axis(down(KEY_W), down(KEY_S)) + self.stick.z)
                + right * (axis(down(KEY_D), down(KEY_A)) + self.stick.x)
                + DVec3::Y * self.stick.y
                + DVec3::Y
                    * axis(
                        down(KEY_E) || down(KEY_SPACE),
                        down(KEY_Q) || down(KEY_CTRL),
                    );
            let speed = self.speed as f64 * if down(KEY_SHIFT) { 3.0 } else { 1.0 };
            let desired = motion.clamp_length_max(1.0) * speed;
            // Integrate dv/dt = (desired - v)/tau analytically, including the position integral.
            let tau = if desired == DVec3::ZERO { 0.038 } else { 0.075 };
            let decay = (-dt / tau).exp();
            let delta = self.velocity - desired;
            self.pose.eye += desired * dt + delta * (tau * (1.0 - decay));
            self.velocity = desired + delta * decay;
        }
        (
            self.pose.eye,
            self.pose.eye + self.pose.forward() * self.pose.distance,
        )
    }
}

#[cfg(test)]
mod tests {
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
        let mut scene =
            crate::SceneControls::new(engine_core::EntityId::new(1, 1), path(0.), [""; 3]);
        let drag = InputEvent::MouseDelta { dx: 14., dy: 3. };
        camera.route_input(press(KEY_W), Some(&mut scene));
        camera.route_input(drag, Some(&mut scene));
        assert!(camera.touring() && scene.input.held(KEY_W));
        assert!(camera.following_scene());
        assert_eq!(scene.input.drag.x, 14.);
        assert_eq!(camera.held, 0);
        camera.route_input(InputEvent::ToggleTour, Some(&mut scene));
        camera.route_input(press(KEY_W), Some(&mut scene));
        camera.route_input(drag, Some(&mut scene));
        assert!(!camera.touring() && !scene.input.held(KEY_W));
        assert!(!camera.following_scene());
        assert_eq!(scene.input.drag.x, 0.);
        assert_ne!(camera.held, 0);
        camera.route_input(InputEvent::ToggleTour, Some(&mut scene));
        assert!(camera.touring() && !scene.input.pressed(KEY_W));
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
}
