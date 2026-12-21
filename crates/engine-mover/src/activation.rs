//! Mover 2.0 character locomotion activation policy owned by `engine-mover`.
//!
//! World Partition only manages spatial cell residency (`Unloaded / Loaded / Activated`).
//! `engine-mover` independently activates Sweep & Slide character locomotion over `Activated`
//! actors within its enter/exit hysteresis band.

use anyhow::Result;
use engine_core::ActivationBand;
use glam::DVec3;

/// Independent distance-hysteresis policy governing Mover 2.0 locomotion ticks.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MoverActivationConfig {
    /// Distance band within which Activated Mover actors run full-rate locomotion (default `128 m / 144 m`).
    pub active: ActivationBand,
}

impl Default for MoverActivationConfig {
    fn default() -> Self {
        Self {
            active: ActivationBand::new(128.0, 144.0),
        }
    }
}

impl MoverActivationConfig {
    pub fn validate(&self) -> Result<()> {
        self.active.validate()
    }

    #[inline]
    pub fn should_activate(
        &self,
        pos: DVec3,
        primary: DVec3,
        extras: &[DVec3],
        was_active: bool,
    ) -> bool {
        self.active.contains_xz(pos, primary, extras, was_active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mover_activation_respects_enter_exit_hysteresis() {
        let cfg = MoverActivationConfig::default();
        assert!(cfg.validate().is_ok());
        assert!(cfg.should_activate(DVec3::X * 100.0, DVec3::ZERO, &[], false));
        assert!(!cfg.should_activate(DVec3::X * 136.0, DVec3::ZERO, &[], false));
        assert!(cfg.should_activate(DVec3::X * 136.0, DVec3::ZERO, &[], true));
        assert!(!cfg.should_activate(DVec3::X * 145.0, DVec3::ZERO, &[], true));
    }
}
