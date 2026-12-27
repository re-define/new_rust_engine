//! UE 5.10 PCG `HiGen` / `RuntimeGen` multi-resolution runtime procedural generation scheduler.
//!
//! Organizes procedural scatter into hierarchical grid tiers (e.g. Tier 0: 128m canopy trees,
//! Tier 1: 64m boulders & shrubs, Tier 2: 32m ground cover & grass clumps), prioritizes cells
//! ahead of the camera via distance + view-direction weighting, enforces per-frame cell & ms
//! budgets, cleans up cells outside each tier's hysteresis `cleanup_radius_m`, and emits
//! deterministic `HiGenBatch` outputs (with stable `page_tag`s) ready to mount directly as
//! zero-entity `FastGeoPage` overlays without spawning ECS entities.

use crate::biome::{
    BiomeEvaluationOptions, BiomeLayerRule, PcgChunk, PcgPlacement, PointPattern, Scatter,
    TerrainSurface, evaluate_pcg_chunk_ex,
};
use glam::{DVec3, Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Identifies one generated procedural cell in a `HiGen` tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HiGenCellKey {
    pub tier: u8,
    pub coord: [i32; 2],
}

impl HiGenCellKey {
    /// Deterministic non-zero `FastGeoPage::page_tag` in the `0x2000_0000..0x3fff_ffff` band
    /// so `HiGen` runtime overlays never collide with `.wcell` primary pages (`0`) or DataLayers (`0x4000_0000+`).
    /// Uses collision-free bit-packing across 16 tiers × `[-2048..2047]` × `[-4096..4095]` cells.
    pub fn fast_geo_page_tag(self) -> u32 {
        let tier_bits = (u32::from(self.tier) & 0x0f) << 25;
        let x_bits = ((self.coord[0] as u32) & 0x0fff) << 13;
        let z_bits = (self.coord[1] as u32) & 0x1fff;
        0x2000_0000u32 | tier_bits | x_bits | z_bits
    }
}

/// Single hierarchical PCG generation tier (grid size, generation & cleanup radii, rules).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HiGenTier {
    pub grid_size_m: f32,
    pub generation_radius_m: f32,
    /// Must be `>= generation_radius_m` to provide cleanup hysteresis.
    pub cleanup_radius_m: f32,
    pub max_cells_per_frame: usize,
    pub rules: Vec<BiomeLayerRule>,
    #[serde(default)]
    pub options: BiomeEvaluationOptions,
}

/// Complete multi-tier `HiGen` configuration.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HiGenConfig {
    pub world_seed: u64,
    pub tiers: Vec<HiGenTier>,
    /// Weight `[0.0, 0.9]` favoring cells ahead of camera forward direction (UE 5.10 `DirectionWeight`).
    pub direction_weight: f32,
    /// Per-frame CPU time budget in milliseconds across all tiers.
    pub max_budget_ms: f32,
}

impl Default for HiGenConfig {
    fn default() -> Self {
        Self {
            world_seed: 0x00C0_FFEE_5EED,
            tiers: Vec::new(),
            direction_weight: 0.60,
            max_budget_ms: 1.5,
        }
    }
}

/// Generated procedural batch for a single `HiGenCellKey`, ready for direct `FastGeoPage` mounting.
#[derive(Clone, Debug)]
pub struct HiGenBatch {
    pub key: HiGenCellKey,
    pub world_origin_xz: [f32; 2],
    pub grid_size_m: f32,
    pub page_tag: u32,
    pub placements: Vec<PcgPlacement>,
}

/// Delta emitted by `HiGenScheduler::tick`.
#[derive(Clone, Debug)]
pub enum HiGenDelta {
    Generated(HiGenBatch),
    Cleaned { key: HiGenCellKey, page_tag: u32 },
}

/// Per-frame summary of `HiGen` runtime generation work.
#[derive(Clone, Copy, Debug, Default)]
pub struct HiGenStats {
    pub resident_cells: u32,
    pub generated_this_frame: u32,
    pub cleaned_this_frame: u32,
    pub placements_generated: u32,
}

/// Runtime multi-resolution PCG scheduler with distance+direction priority & cleanup hysteresis.
pub struct HiGenScheduler {
    config: HiGenConfig,
    resident: HashSet<HiGenCellKey>,
    last_stats: HiGenStats,
}

impl HiGenScheduler {
    pub fn new(config: HiGenConfig) -> Self {
        Self {
            config,
            resident: HashSet::new(),
            last_stats: HiGenStats::default(),
        }
    }

    pub fn last_stats(&self) -> HiGenStats {
        self.last_stats
    }

    /// Advance runtime generation & cleanup around `(camera_pos, camera_forward)` against a [`TerrainSurface`].
    pub fn tick_surface(
        &mut self,
        camera_pos: DVec3,
        camera_forward: Vec3,
        surface: &dyn TerrainSurface,
    ) -> Vec<HiGenDelta> {
        self.tick(
            camera_pos,
            camera_forward,
            |x, z| surface.height(x, z),
            |x, z| surface.normal(x, z),
            |x, z| surface.shore_distance(x, z),
            |x, z| surface.is_excluded(x, z),
        )
    }

    /// Advance runtime generation & cleanup around `(camera_pos, camera_forward)`.
    /// Returns ordered `HiGenDelta`s (`Cleaned` first, then newly `Generated` `HiGenBatch`es).
    pub fn tick<H, N, S, E>(
        &mut self,
        camera_pos: DVec3,
        camera_forward: Vec3,
        height_fn: H,
        normal_fn: N,
        shore_dist_fn: S,
        exclude_fn: E,
    ) -> Vec<HiGenDelta>
    where
        H: Fn(f32, f32) -> f32,
        N: Fn(f32, f32) -> Vec3,
        S: Fn(f32, f32) -> f32,
        E: Fn(f32, f32) -> bool,
    {
        self.tick_with_pattern(
            &Scatter,
            camera_pos,
            camera_forward,
            height_fn,
            normal_fn,
            shore_dist_fn,
            exclude_fn,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tick_with_pattern<H, N, S, E>(
        &mut self,
        pattern: &dyn PointPattern,
        camera_pos: DVec3,
        camera_forward: Vec3,
        height_fn: H,
        normal_fn: N,
        shore_dist_fn: S,
        exclude_fn: E,
    ) -> Vec<HiGenDelta>
    where
        H: Fn(f32, f32) -> f32,
        N: Fn(f32, f32) -> Vec3,
        S: Fn(f32, f32) -> f32,
        E: Fn(f32, f32) -> bool,
    {
        let start = std::time::Instant::now();
        let cam_xz = Vec2::new(camera_pos.x as f32, camera_pos.z as f32);
        let fwd_xz = Vec2::new(camera_forward.x, camera_forward.z).normalize_or_zero();
        let dir_weight = self.config.direction_weight.clamp(0.0, 0.9);
        let mut deltas = Vec::new();

        // 1. Cleanup cells outside their tier's hysteresis `cleanup_radius_m`.
        let mut to_clean = Vec::new();
        for &key in &self.resident {
            let Some(tier) = self.config.tiers.get(key.tier as usize) else {
                to_clean.push(key);
                continue;
            };
            let s = tier.grid_size_m.max(1.0);
            let center = Vec2::new(
                (key.coord[0] as f32 + 0.5) * s,
                (key.coord[1] as f32 + 0.5) * s,
            );
            let cleanup_r = tier.cleanup_radius_m.max(tier.generation_radius_m);
            if center.distance(cam_xz) > cleanup_r + s * 0.75 {
                to_clean.push(key);
            }
        }
        for key in to_clean {
            self.resident.remove(&key);
            deltas.push(HiGenDelta::Cleaned {
                key,
                page_tag: key.fast_geo_page_tag(),
            });
        }
        let cleaned_count = deltas.len() as u32;

        // 2. Gather ungenerated candidate cells per tier, prioritize by distance + view alignment,
        //    and generate within per-tier cell caps and global ms frame budget.
        let mut generated_count = 0u32;
        let mut placements_count = 0u32;

        for (tier_idx, tier) in self.config.tiers.iter().enumerate() {
            let s = tier.grid_size_m.max(1.0);
            let r_cells = (tier.generation_radius_m / s).ceil() as i32;
            let cx0 = (cam_xz.x / s).floor() as i32;
            let cz0 = (cam_xz.y / s).floor() as i32;

            let mut candidates: Vec<(f32, HiGenCellKey)> = Vec::new();
            for cz in (cz0 - r_cells)..=(cz0 + r_cells) {
                for cx in (cx0 - r_cells)..=(cx0 + r_cells) {
                    let key = HiGenCellKey {
                        tier: tier_idx as u8,
                        coord: [cx, cz],
                    };
                    if self.resident.contains(&key) {
                        continue;
                    }
                    let center = Vec2::new((cx as f32 + 0.5) * s, (cz as f32 + 0.5) * s);
                    let delta = center - cam_xz;
                    let dist = delta.length();
                    if dist > tier.generation_radius_m + s * 0.5 {
                        continue;
                    }
                    let align = if dist > 1e-3 && fwd_xz != Vec2::ZERO {
                        (delta / dist).dot(fwd_xz).max(0.0)
                    } else {
                        1.0
                    };
                    let score = dist * (1.0 - dir_weight * align);
                    candidates.push((score, key));
                }
            }
            candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            for (tier_generated, (_, key)) in candidates.into_iter().enumerate() {
                if tier_generated >= tier.max_cells_per_frame {
                    break;
                }
                if generated_count > 0
                    && start.elapsed().as_secs_f32() * 1000.0 >= self.config.max_budget_ms
                {
                    break;
                }
                let origin = [key.coord[0] as f32 * s, key.coord[1] as f32 * s];
                // Keep a tier-shared world seed (WITHOUT mixing `key.coord`) so `evaluate_pcg_chunk_ex`'s
                // 3x3 halo neighborhood derives identical neighbor candidates via `(ncx, ncz)` across seams!
                let tier_seed = self
                    .config
                    .world_seed
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                    ^ ((key.tier as u64) << 56);
                let placements = evaluate_pcg_chunk_ex(
                    pattern,
                    PcgChunk {
                        origin,
                        size: s,
                        seed: tier_seed,
                    },
                    &tier.rules,
                    tier.options,
                    &height_fn,
                    &normal_fn,
                    &shore_dist_fn,
                    &exclude_fn,
                );
                placements_count += placements.len() as u32;
                self.resident.insert(key);
                deltas.push(HiGenDelta::Generated(HiGenBatch {
                    key,
                    world_origin_xz: origin,
                    grid_size_m: s,
                    page_tag: key.fast_geo_page_tag(),
                    placements,
                }));
                generated_count += 1;
            }
        }

        self.last_stats = HiGenStats {
            resident_cells: self.resident.len() as u32,
            generated_this_frame: generated_count,
            cleaned_this_frame: cleaned_count,
            placements_generated: placements_count,
        };
        deltas
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn higen_prioritizes_forward_cells_respects_budget_and_cleans_up_with_hysteresis() {
        let rule = BiomeLayerRule {
            layer_id: 1,
            min_altitude: -10.0,
            max_altitude: 100.0,
            min_normal_y: 0.5,
            max_normal_y: 1.0,
            min_shore_dist: 0.0,
            competition_radius: 4.0,
            scale_range: [0.9, 1.1],
            candidates_per_chunk: 36,
        };
        let mut sched = HiGenScheduler::new(HiGenConfig {
            world_seed: 42,
            tiers: vec![HiGenTier {
                grid_size_m: 64.0,
                generation_radius_m: 128.0,
                cleanup_radius_m: 192.0,
                max_cells_per_frame: 2,
                rules: vec![rule],
                options: BiomeEvaluationOptions::default(),
            }],
            direction_weight: 0.7,
            max_budget_ms: 10.0,
        });

        // Tick 1 facing +X: generates at most max_cells_per_frame (2) cells, prioritizing +X forward cells.
        let d1 = sched.tick(
            DVec3::new(32.0, 0.0, 32.0),
            Vec3::X,
            |_, _| 5.0,
            |_, _| Vec3::Y,
            |_, _| 20.0,
            |_, _| false,
        );
        assert_eq!(d1.len(), 2);
        let generated_coords: Vec<[i32; 2]> = d1
            .iter()
            .filter_map(|d| match d {
                HiGenDelta::Generated(b) => Some(b.key.coord),
                _ => None,
            })
            .collect();
        assert!(generated_coords.contains(&[0, 0]));
        assert!(
            generated_coords.contains(&[1, 0]),
            "forward +X cell [1,0] must outrank backward cell [-1,0]: got {generated_coords:?}"
        );

        // Move slightly outside generation_radius (150m) but inside cleanup_radius (192m): hysteresis retains cells!
        let d_hyst = sched.tick(
            DVec3::new(150.0, 0.0, 32.0),
            Vec3::X,
            |_, _| 5.0,
            |_, _| Vec3::Y,
            |_, _| 20.0,
            |_, _| false,
        );
        assert!(
            d_hyst
                .iter()
                .all(|d| !matches!(d, HiGenDelta::Cleaned { .. })),
            "cells within cleanup hysteresis radius must not be cleaned"
        );

        // Teleport 2 km away: old cells are cleanly removed.
        let d_far = sched.tick(
            DVec3::new(2000.0, 0.0, 2000.0),
            Vec3::X,
            |_, _| 5.0,
            |_, _| Vec3::Y,
            |_, _| 20.0,
            |_, _| false,
        );
        assert!(
            d_far
                .iter()
                .filter(|d| matches!(d, HiGenDelta::Cleaned { .. }))
                .count()
                >= 2
        );
    }

    #[test]
    fn adjacent_higen_cells_preserve_cross_seam_poisson_spacing() {
        let radius = 4.5f32;
        let rule = BiomeLayerRule {
            layer_id: 1,
            min_altitude: 0.0,
            max_altitude: 100.0,
            min_normal_y: 0.5,
            max_normal_y: 1.0,
            min_shore_dist: 0.0,
            scale_range: [1.0, 1.0],
            competition_radius: radius,
            candidates_per_chunk: 48,
        };
        let mut sched = HiGenScheduler::new(HiGenConfig {
            world_seed: 0x1234_5678,
            tiers: vec![HiGenTier {
                grid_size_m: 32.0,
                generation_radius_m: 64.0,
                cleanup_radius_m: 96.0,
                max_cells_per_frame: 16,
                rules: vec![rule],
                options: BiomeEvaluationOptions::default(),
            }],
            direction_weight: 0.0,
            max_budget_ms: 100.0,
        });
        let deltas = sched.tick(
            DVec3::new(16.0, 0.0, 16.0),
            Vec3::X,
            |_, _| 5.0,
            |_, _| Vec3::Y,
            |_, _| 20.0,
            |_, _| false,
        );
        let pts: Vec<Vec3> = deltas
            .into_iter()
            .filter_map(|d| match d {
                HiGenDelta::Generated(b) => Some(b.placements),
                HiGenDelta::Cleaned { .. } => None,
            })
            .flatten()
            .map(|p| p.position)
            .collect();
        assert!(pts.len() >= 20);
        let min_d2 = (radius - 1e-3).powi(2);
        for i in 0..pts.len() {
            for j in (i + 1)..pts.len() {
                let d2 = (pts[i].x - pts[j].x).powi(2) + (pts[i].z - pts[j].z).powi(2);
                assert!(
                    d2 >= min_d2,
                    "cross-seam Poisson violation: dist={} < {}",
                    d2.sqrt(),
                    radius
                );
            }
        }
    }
}
