//! Skeletal animation & UAF pose evaluation activation policy owned by `engine-uaf`.
//!
//! World Partition only manages spatial cell residency (`Unloaded / Loaded / Activated`).
//! `engine-uaf` independently determines which `Activated` skinned actors evaluate poses
//! (`EntityTags::UAF_ACTIVE`) and when distant poses throttle to reduced cadence.

use anyhow::{Result, ensure};
use engine_core::ActivationBand;
use glam::DVec3;

/// Independent distance-hysteresis policy governing UAF pose evaluation activation.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UafActivationConfig {
    /// Distance band within which Activated skeletal actors evaluate UAF graphs (default `128 m / 144 m`).
    pub active: ActivationBand,
    /// Outer radius beyond which active poses may drop to reduced-rate cadence (default `64 m`).
    pub reduced_rate_m: f32,
}

impl Default for UafActivationConfig {
    fn default() -> Self {
        Self {
            active: ActivationBand::new(128.0, 144.0),
            reduced_rate_m: 64.0,
        }
    }
}

impl UafActivationConfig {
    pub fn validate(&self) -> Result<()> {
        self.active.validate()?;
        ensure!(
            self.reduced_rate_m.is_finite() && self.reduced_rate_m >= 0.0,
            "animation.reduced_rate_m must be finite and nonnegative"
        );
        Ok(())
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
    fn uaf_activation_respects_enter_exit_hysteresis() {
        let cfg = UafActivationConfig::default();
        assert!(cfg.validate().is_ok());
        assert!(cfg.should_activate(DVec3::Z * 120.0, DVec3::ZERO, &[], false));
        assert!(!cfg.should_activate(DVec3::Z * 136.0, DVec3::ZERO, &[], false));
        assert!(cfg.should_activate(DVec3::Z * 136.0, DVec3::ZERO, &[], true));
        assert!(!cfg.should_activate(DVec3::Z * 150.0, DVec3::ZERO, &[], true));
    }
}
