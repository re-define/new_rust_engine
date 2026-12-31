//! Optional host and project controls. One sampled action state is delivered only to
//! the possessed actor. Bindings, behaviour and camera placement live in the scene.
use crate::InputEvent;
use engine_core::EntityId;
use glam::{DVec3, Vec2, Vec3};

#[derive(Clone, Copy, Debug, Default)]
pub struct PlayerInput {
    pub actions: engine_mover::ActionButtons,
    /// Right/forward stick position and signed elevation, retained until neutral or reset.
    pub movement: Vec2,
    pub lift: f32,
    pub drag: Vec2,
    pub wheel: f32,
    /// Optional scene-defined movement basis. Zero follows the camera.
    pub forward: Vec3,
}

pub struct SceneControls {
    pub actor: EntityId,
    pub view: (DVec3, DVec3),
    pub hints: [&'static str; 3],
    pub status: &'static str,
    pub input: PlayerInput,
}

impl SceneControls {
    pub fn new(actor: EntityId, view: (DVec3, DVec3), hints: [&'static str; 3]) -> Self {
        Self {
            actor,
            view,
            hints,
            status: "Follow",
            input: PlayerInput::default(),
        }
    }
    pub fn event(&mut self, event: InputEvent) {
        let input = &mut self.input;
        match event {
            InputEvent::KeyState { code, pressed } if code < 32 => {
                let edge = input.actions.pressed(code) || (pressed && !input.actions.held(code));
                input.actions.set(code, pressed, edge);
            }
            InputEvent::Axes { movement, lift } => {
                input.movement = Vec2::from_array(movement);
                input.lift = lift;
            }
            InputEvent::MouseDelta { dx, dy } if dx.is_finite() && dy.is_finite() => {
                input.drag += Vec2::new(dx, dy)
            }
            InputEvent::Scroll { delta } if delta.is_finite() => input.wheel += delta,
            InputEvent::Reset | InputEvent::ToggleTour => *input = PlayerInput::default(),
            _ => {}
        }
    }
    pub fn sample(&self) -> PlayerInput {
        let forward = self
            .input
            .forward
            .with_y(0.)
            .try_normalize()
            .or_else(|| {
                (self.view.1 - self.view.0)
                    .as_vec3()
                    .with_y(0.)
                    .try_normalize()
            })
            .unwrap_or(Vec3::Z);
        PlayerInput {
            forward,
            ..self.input
        }
    }
    pub fn finish_frame(&mut self, playing: bool) {
        if playing {
            self.input.actions.clear_edges();
        }
        self.input.drag = Vec2::ZERO;
        self.input.wheel = 0.;
    }
}

#[test]
fn short_presses_survive_pause_and_focus_loss_releases_buttons() {
    use crate::input_keys::KEY_SPACE;
    let mut controls = SceneControls::new(EntityId::new(0, 1), (DVec3::ZERO, DVec3::X), [""; 3]);
    for pressed in [true, false] {
        controls.event(InputEvent::KeyState {
            code: KEY_SPACE,
            pressed,
        });
    }
    controls.input.actions.set(0, false, true);
    controls.finish_frame(false);
    assert!(controls.sample().actions.pressed(0) && !controls.sample().actions.held(0));
    assert!(controls.sample().actions.pressed(KEY_SPACE));
    assert!(!controls.sample().actions.held(KEY_SPACE));
    assert_eq!(controls.sample().forward, Vec3::X);
    controls.finish_frame(true);
    assert!(!controls.sample().actions.pressed(KEY_SPACE) && !controls.sample().actions.pressed(0));
    controls.event(InputEvent::KeyState {
        code: KEY_SPACE,
        pressed: true,
    });
    controls.event(InputEvent::Reset);
    assert!(
        !controls.sample().actions.held(KEY_SPACE) && !controls.sample().actions.pressed(KEY_SPACE)
    );
}
