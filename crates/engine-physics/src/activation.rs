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
