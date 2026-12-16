//! Display gain only. World lighting, TAA, bloom, GI and reflections all
//! operate before this transform. Positive fixed gain means brighter.
use anyhow::{Result, ensure};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum CameraExposure {
    #[default]
    Auto,
    Fixed {
        gain_ev: f32,
    },
    Physical {
        aperture: f32,
        shutter_s: f32,
        iso: f32,
    },
}

impl CameraExposure {
    pub fn automatic(self) -> bool {
        matches!(self, Self::Auto)
    }

    /// EV100 with exposure duration in seconds. This controls sensor gain,
    /// not motion blur or depth of field.
    pub fn ev100(aperture: f32, shutter_s: f32, iso: f32) -> Result<f32> {
        ensure!(
            [aperture, shutter_s, iso]
                .iter()
                .all(|&v| v.is_finite() && v > 0.),
            "aperture, shutter duration in seconds and ISO must be finite and positive"
        );
        Ok(2. * aperture.log2() - shutter_s.log2() + 100_f32.log2() - iso.log2())
    }

    pub fn gain_ev(self, scene_ev: f32) -> Result<f32> {
        let gain = match self {
            Self::Auto => scene_ev,
            Self::Fixed { gain_ev } => gain_ev,
            Self::Physical {
                aperture,
                shutter_s,
                iso,
            } => -Self::ev100(aperture, shutter_s, iso)? - 1.2_f32.log2(),
        };
        ensure!(
            (-32.0..=32.0).contains(&gain),
            "camera gain must be within 32 stops"
        );
        Ok(gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn camera_conventions_are_unambiguous() -> Result<()> {
        assert_eq!(CameraExposure::ev100(4., 1. / 64., 100.)?, 10.);
        let gain = |n, t, s| {
            CameraExposure::Physical {
                aperture: n,
                shutter_s: t,
                iso: s,
            }
            .gain_ev(0.)
            .unwrap()
            .exp2()
        };
        let base = gain(4., 1. / 64., 100.);
        assert!((base * 1.2 * 1024. - 1.).abs() < 1e-5);
        assert!((gain(4., 1. / 32., 100.) / base - 2.).abs() < 1e-5);
        assert!((gain(4., 1. / 64., 200.) / base - 2.).abs() < 1e-5);
        assert!((gain(4. * 2_f32.sqrt(), 1. / 64., 100.) / base - 0.5).abs() < 1e-5);
        let fixed = CameraExposure::Fixed { gain_ev: 1. };
        assert_eq!(fixed.gain_ev(-10.)?, fixed.gain_ev(9.)?);
        assert_eq!(fixed.gain_ev(0.)?.exp2(), 2.);
        assert!(CameraExposure::ev100(2., 0., 100.).is_err());
        assert!(CameraExposure::ev100(2., 1., f32::INFINITY).is_err());
        Ok(())
    }
}
