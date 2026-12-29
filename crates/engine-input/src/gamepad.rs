//! Frame samples are independent of XInput so disconnects and dead zones are testable
//! without a controller. The neutral sample also represents device removal.
use crate::InputEvent;

#[derive(Clone, Copy, Default)]
pub(crate) struct Pad {
    pub keys: u32,
    pub movement: [f32; 2],
    pub lift: f32,
    pub look: [f32; 2],
}

/// Normalize the full stick vector, preserving direction even on diagonals and at i16::MIN.
pub(crate) fn stick(raw: [i16; 2], dead_zone: u16) -> [f32; 2] {
    let [x, y] = raw.map(f32::from);
    let radius = x.hypot(y);
    let dead = f32::from(dead_zone);
    if radius <= dead {
        return [0.0; 2];
    }
    let strength = ((radius - dead) / (f32::from(i16::MAX) - dead)).min(1.0);
    let scale = strength / radius;
    [x * scale, y * scale]
}

pub(crate) fn lift(left: u8, right: u8, threshold: u16) -> f32 {
    let dead = f32::from(threshold);
    let trigger = |value: u8| (f32::from(value) - dead).max(0.0) / (255.0 - dead);
    trigger(right) - trigger(left)
}

impl Pad {
    pub fn emit_motion(&self, previous: &Self, dt: f32, emit: &mut impl FnMut(InputEvent)) {
        if self.movement != previous.movement || self.lift != previous.lift {
            emit(InputEvent::Axes {
                movement: self.movement,
                lift: self.lift,
            });
        }
        // Match mouse coordinates (+Y points down). Look is a rate, unlike a mouse delta.
        if self.look != [0.0; 2] && dt > 0.0 {
            let pixels = 800.0 * dt;
            emit(InputEvent::MouseDelta {
                dx: self.look[0] * pixels,
                dy: -self.look[1] * pixels,
            });
        }
    }
}
