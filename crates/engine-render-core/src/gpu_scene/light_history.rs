//! Scene-linear history has a finite lifetime. Sun motion across an absolute
//! quantization boundary must not flush every receiver at the same instant.
use crate::snapshot::GpuLight;
use glam::Vec3;

#[derive(Clone, Copy)]
struct KeyLight {
    identity: u32,
    direction: Vec3,
    flux: Vec3,
    radius: f32,
}

impl From<&GpuLight> for KeyLight {
    fn from(light: &GpuLight) -> Self {
        Self {
            identity: light.shape_params[3] as u32,
            direction: Vec3::from_slice(&light.dir_and_type),
            flux: Vec3::from_slice(&light.color_and_power) * light.color_and_power[3],
            radius: light.shape_params[0],
        }
    }
}

impl KeyLight {
    fn discontinuous(self, last: Self) -> bool {
        // Compare consecutive rendered frames, including the source identity.
        // Small changes are tracked by the temporal filters on every frame.
        let peak = self.flux.max(last.flux).max_element();
        self.identity != last.identity
            || self.direction.dot(last.direction) < 0.5_f32.to_radians().cos()
            || (self.flux - last.flux).abs().max_element() > (peak * 0.04).max(0.002)
            || (self.radius - last.radius).abs() > 0.01
    }
}

#[derive(Default)]
pub(super) struct KeyHistory {
    previous: Option<KeyLight>,
    epoch: u32,
}

impl KeyHistory {
    pub fn update(&mut self, primary: Option<&GpuLight>, weather: u32) -> u32 {
        let next = primary.map(KeyLight::from);
        let changed = match (next, self.previous) {
            (Some(a), Some(b)) => a.discontinuous(b),
            (None, None) => false,
            _ => true,
        };
        self.previous = next;
        if changed {
            self.epoch = self.epoch.wrapping_add(1);
        }
        weather ^ self.epoch.wrapping_mul(0x9e37_79b9)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_daylight_tracks_continuously_and_light_cuts_invalidate_once() {
        let mut state = KeyHistory::default();
        let mut sun = GpuLight {
            dir_and_type: [1., 0., 0., 0.],
            color_and_power: [1., 0.9, 0.8, 0.5],
            shape_params: [0.32, 0., 0., 34.],
            pos_and_range: [0.; 4],
        };
        let first = state.update(Some(&sun), 0);
        for i in 1..=160 {
            let (y, x) = (i as f32 * 0.001).sin_cos();
            sun.dir_and_type = [x, y, 0., 0.];
            sun.color_and_power[3] += 0.001;
            assert_eq!(first, state.update(Some(&sun), 0));
        }
        sun.dir_and_type = [-1., 0., 0., 0.];
        let cut = state.update(Some(&sun), 0);
        assert_ne!(first, cut);
        assert_eq!(cut, state.update(Some(&sun), 0));
        sun.color_and_power[3] *= 1.25;
        let power = state.update(Some(&sun), 0);
        assert_ne!(cut, power);
        sun.shape_params[3] += 4.;
        let replaced = state.update(Some(&sun), 0);
        assert_ne!(power, replaced);
        assert_ne!(replaced, state.update(Some(&sun), 1));
        let dark = state.update(None, 0);
        assert_ne!(replaced, dark);
        assert_eq!(dark, state.update(None, 0));
        assert_ne!(dark, state.update(Some(&sun), 0));
    }
}
