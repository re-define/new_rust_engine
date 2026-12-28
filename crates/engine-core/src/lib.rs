//! Core foundational primitives: generational `EntityId`, 128-bit `EntityTags`,
//! typed `AssetHandle<T>`, and pre-allocated 64 KiB `WorldMemoryArena` block pool.

pub mod arena;
pub mod gameplay_tags;
pub mod handles;
pub mod motion;
pub mod system_graph;
pub mod tags;
pub mod time;

pub use arena::{BlockHeader, BlockId, CHUNK_BLOCK_ALIGN, CHUNK_BLOCK_BYTES, WorldMemoryArena};
pub use gameplay_tags::{GameplayTag, GameplayTagContainer, GameplayTagRegistry};
pub use handles::{
    AssetHandle, AssetId, EntityId, FNV1A_64_OFFSET, Transform, fnv1a_64, fnv1a_64_extend,
};
pub use tags::{EntityTags, TagRegistry, tag_registry};
pub mod trace;

/// Deterministic SplitMix64 64-bit hash mixer.
#[inline]
pub const fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Hermite smoothstep on `[0, 1]`.
#[inline]
pub fn smoothstep(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// Hermite smoothstep mapping `x` from `[edge0, edge1]` into `[0, 1]`.
#[inline]
pub fn smoothstep_range(edge0: f32, edge1: f32, x: f32) -> f32 {
    smoothstep((x - edge0) / (edge1 - edge0).max(1e-6))
}

/// Hysteresis activation distance band (`enter_m <= exit_m`) shared independently by
/// simulation subsystems (`engine-physics`, `engine-uaf`, `engine-mover`, AI) so each
/// module owns its own activation radius decoupled from World Partition residency.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationBand {
    pub enter_m: f32,
    pub exit_m: f32,
}

impl ActivationBand {
    #[inline]
    pub const fn new(enter_m: f32, exit_m: f32) -> Self {
        Self { enter_m, exit_m }
    }

    #[inline]
    pub fn contains_xz(
        self,
        pos: glam::DVec3,
        primary: glam::DVec3,
        extra: &[glam::DVec3],
        was_active: bool,
    ) -> bool {
        self.contains_xz_with_radius(pos, 0.0, primary, extra, was_active)
    }

    /// Evaluate XZ hysteresis membership for an entity whose horizontal footprint extends by
    /// `extent_radius_m` around `pos` (so large static ground/plaza colliders stay active
    /// whenever any part of their footprint lies inside the activation band).
    #[inline]
    pub fn contains_xz_with_radius(
        self,
        pos: glam::DVec3,
        extent_radius_m: f32,
        primary: glam::DVec3,
        extra: &[glam::DVec3],
        was_active: bool,
    ) -> bool {
        let dist_sq = |o: glam::DVec3| {
            let d = pos - o;
            d.x * d.x + d.z * d.z
        };
        let nearest = extra
            .iter()
            .copied()
            .map(dist_sq)
            .fold(dist_sq(primary), f64::min);
        let base = if was_active {
            self.exit_m
        } else {
            self.enter_m
        };
        let limit = f64::from(base + extent_radius_m.max(0.0));
        nearest <= limit * limit
    }

    pub fn validate(self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.enter_m.is_finite()
                && self.exit_m.is_finite()
                && self.enter_m >= 0.0
                && self.exit_m >= self.enter_m,
            "activation band requires finite 0 <= enter_m <= exit_m"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DVec3;

    #[test]
    fn activation_band_enforces_hysteresis_radius_extras_and_validation() {
        let band = ActivationBand::new(128.0, 144.0);
        assert!(band.validate().is_ok());
        assert!(ActivationBand::new(144.0, 128.0).validate().is_err());
        assert!(ActivationBand::new(-1.0, 10.0).validate().is_err());

        // Enter/exit hysteresis around primary origin.
        assert!(band.contains_xz(DVec3::X * 120.0, DVec3::ZERO, &[], false));
        assert!(!band.contains_xz(DVec3::X * 136.0, DVec3::ZERO, &[], false));
        assert!(band.contains_xz(DVec3::X * 136.0, DVec3::ZERO, &[], true));
        assert!(!band.contains_xz(DVec3::X * 145.0, DVec3::ZERO, &[], true));

        // Footprint radius extends activation band, and extra origins activate distant entities.
        assert!(band.contains_xz_with_radius(DVec3::X * 136.0, 12.0, DVec3::ZERO, &[], false));
        let extra = [DVec3::new(500.0, 0.0, 0.0)];
        assert!(band.contains_xz(DVec3::new(550.0, 0.0, 0.0), DVec3::ZERO, &extra, false));
    }
}
