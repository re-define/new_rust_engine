//! Physics rigid-body and collision-query activation policy owned by `engine-physics`.
//!
//! World Partition only controls spatial cell residency (`Unloaded / Loaded / Activated`).
//! `engine-physics` independently decides which `Activated` entities enter `RapierBackend`
//! and `QueryWorld` using enter/exit hysteresis bands.

use anyhow::Result;
use engine_core::ActivationBand;
use glam::DVec3;

/// Independent distance-hysteresis bands controlling physics simulation & query residency.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PhysicsActivationConfig {
    /// Dynamic & kinematic rigid-body solver band in metres (default `128 m / 144 m`).
    pub body: ActivationBand,
    /// Static collider & scene-query residency band in metres (default `192 m / 224 m`).
    pub query: ActivationBand,
}

impl Default for PhysicsActivationConfig {
    fn default() -> Self {
        Self {
            body: ActivationBand::new(128.0, 144.0),
            query: ActivationBand::new(192.0, 224.0),
        }
    }
}

impl PhysicsActivationConfig {
    pub fn validate(&self) -> Result<()> {
        self.body.validate()?;
        self.query.validate()?;
        Ok(())
    }

    #[inline]
    pub fn max_enter_m(&self) -> f32 {
        self.body.enter_m.max(self.query.enter_m)
    }

    #[inline]
    pub fn body_active(
        &self,
        pos: DVec3,
        primary: DVec3,
        extras: &[DVec3],
        was_active: bool,
    ) -> bool {
        self.body.contains_xz(pos, primary, extras, was_active)
    }

    #[inline]
    pub fn query_active(
        &self,
        pos: DVec3,
        primary: DVec3,
        extras: &[DVec3],
        was_active: bool,
    ) -> bool {
        self.query_active_with_radius(pos, 0.0, primary, extras, was_active)
    }

    #[inline]
    pub fn query_active_with_radius(
        &self,
        pos: DVec3,
        extent_radius_m: f32,
        primary: DVec3,
        extras: &[DVec3],
        was_active: bool,
    ) -> bool {
        self.query
            .contains_xz_with_radius(pos, extent_radius_m, primary, extras, was_active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physics_activation_hysteresis_separates_body_and_query_bands() {
        let cfg = PhysicsActivationConfig::default();
        assert!(cfg.validate().is_ok());
        assert!(cfg.body_active(DVec3::X * 120.0, DVec3::ZERO, &[], false));
        assert!(!cfg.body_active(DVec3::X * 135.0, DVec3::ZERO, &[], false));
        assert!(cfg.body_active(DVec3::X * 135.0, DVec3::ZERO, &[], true));
        assert!(!cfg.body_active(DVec3::X * 145.0, DVec3::ZERO, &[], true));
        // Static query band remains active beyond dynamic body exit!
        assert!(cfg.query_active(DVec3::X * 180.0, DVec3::ZERO, &[], false));
        assert!(!cfg.query_active(DVec3::X * 230.0, DVec3::ZERO, &[], true));
        // Large static ground slab (640 m half-extent -> ~905 m XZ radius) stays active across city blocks.
        assert!(cfg.query_active_with_radius(
            DVec3::ZERO,
            905.0,
            DVec3::X * 360.0,
            &[],
            false,
        ));
    }
}
