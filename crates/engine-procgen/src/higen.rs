//! UE 5.10 PCG `HiGen` / `RuntimeGen` multi-resolution runtime procedural generation scheduler.
//!
//! Organizes procedural scatter into hierarchical grid tiers (e.g. Tier 0: 128m canopy trees,
//! Tier 1: 64m boulders & shrubs, Tier 2: 32m ground cover & grass clumps), prioritizes cells
//! ahead of the camera via distance + view-direction weighting, enforces per-frame cell & ms
//! budgets, cleans up cells outside each tier's hysteresis `cleanup_radius_m`, and emits
//! deterministic `HiGenBatch` outputs (with stable `page_tag`s) ready to mount directly as
//! zero-entity `FastGeoPage` overlays without spawning ECS entities.

use crate::biome::{
    BiomeEvalScratch, BiomeEvaluationOptions, BiomeLayerRule, PcgChunk, PcgPlacement, PointPattern,
    Scatter, SurfaceSamplers, TerrainSurface,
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
    fn center(self, size: f32) -> Vec2 {
        Vec2::new(self.coord[0] as f32 + 0.5, self.coord[1] as f32 + 0.5) * size
    }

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

impl HiGenTier {
    #[inline]
    fn effective_grid_size(&self) -> f32 {
        self.grid_size_m.max(1.0)
    }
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

#[derive(Clone, Copy)]
struct ViewPriority {
    cam_xz: Vec2,
    fwd_xz: Vec2,
    dir_weight: f32,
}

#[inline]
fn tier_seed(world_seed: u64, tier_idx: usize) -> u64 {
    world_seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ ((tier_idx as u64) << 56)
}

/// Unmounts cells beyond each tier's hysteresis cleanup radius in deterministic key order.
fn cleanup_out_of_range(
    resident: &mut HashSet<HiGenCellKey>,
    tiers: &[HiGenTier],
    cam_xz: Vec2,
) -> Vec<HiGenDelta> {
    let mut removed = Vec::new();
    resident.retain(|&key| {
        let tier = &tiers[key.tier as usize];
        let size = tier.effective_grid_size();
        let radius = tier.cleanup_radius_m.max(tier.generation_radius_m) + size * 0.75;
        let keep = key.center(size).distance(cam_xz) <= radius;
        if !keep {
            removed.push(key);
        }
        keep
    });
    removed.sort_unstable();
    removed
        .into_iter()
        .map(|key| HiGenDelta::Cleaned {
            key,
            page_tag: key.fast_geo_page_tag(),
        })
        .collect()
}

/// Gathers ungenerated cells within one tier's generation radius and selects the top
/// `max_cells_per_frame` prioritized by distance and camera forward alignment.
fn collect_tier_candidates(
    tier_idx: usize,
    tier: &HiGenTier,
    resident: &HashSet<HiGenCellKey>,
    view: ViewPriority,
    candidates: &mut Vec<(f32, HiGenCellKey)>,
) {
    let s = tier.effective_grid_size();
    let r_cells = (tier.generation_radius_m / s).ceil() as i32;
    let cx0 = (view.cam_xz.x / s).floor() as i32;
    let cz0 = (view.cam_xz.y / s).floor() as i32;
    let max_dist = tier.generation_radius_m + s * 0.5;
    let has_fwd = view.fwd_xz != Vec2::ZERO;

    candidates.clear();
    for cz in (cz0 - r_cells)..=(cz0 + r_cells) {
        for cx in (cx0 - r_cells)..=(cx0 + r_cells) {
            let key = HiGenCellKey {
                tier: tier_idx as u8,
                coord: [cx, cz],
            };
            if resident.contains(&key) {
                continue;
            }
            let delta = key.center(s) - view.cam_xz;
            let dist = delta.length();
            if dist > max_dist {
                continue;
            }
            let align = if dist > 1e-3 && has_fwd {
                (delta / dist).dot(view.fwd_xz).max(0.0)
            } else {
                1.0
            };
            let score = dist * (1.0 - view.dir_weight * align);
            candidates.push((score, key));
        }
    }
    // A total order makes the capped prefix identical to a full sort, including ties.
    let compare = |a: &(f32, HiGenCellKey), b: &(f32, HiGenCellKey)| {
        a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1))
    };
    if candidates.len() > tier.max_cells_per_frame {
        candidates.select_nth_unstable_by(tier.max_cells_per_frame, compare);
        candidates.truncate(tier.max_cells_per_frame);
    }
    candidates.sort_unstable_by(compare);
}

/// Runtime multi-resolution PCG scheduler with distance+direction priority & cleanup hysteresis.
pub struct HiGenScheduler {
    config: HiGenConfig,
    resident: HashSet<HiGenCellKey>,
    candidates: Vec<(f32, HiGenCellKey)>,
    scratch: BiomeEvalScratch,
    last_stats: HiGenStats,
}

impl HiGenScheduler {
    /// The page tag reserves four bits for the tier index.
    pub fn new(config: HiGenConfig) -> Self {
        assert!(
            config.tiers.len() <= 16,
            "HiGen page tags support at most 16 tiers"
        );
        Self {
            config,
            resident: HashSet::new(),
            candidates: Vec::new(),
            scratch: BiomeEvalScratch::default(),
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
        let view = ViewPriority {
            cam_xz: Vec2::new(camera_pos.x as f32, camera_pos.z as f32),
            fwd_xz: Vec2::new(camera_forward.x, camera_forward.z).normalize_or_zero(),
            dir_weight: self.config.direction_weight.clamp(0.0, 0.9),
        };
        let samplers = SurfaceSamplers {
            height: height_fn,
            normal: normal_fn,
            shore_dist: shore_dist_fn,
            exclude: exclude_fn,
        };

        let mut deltas = cleanup_out_of_range(&mut self.resident, &self.config.tiers, view.cam_xz);
        let cleaned_count = deltas.len() as u32;

        // Gather ungenerated candidate cells per tier, prioritize by distance + view alignment,
        // and generate within per-tier cell caps and global ms frame budget.
        let mut generated_count = 0u32;
        let mut placements_count = 0u32;

        'tiers: for (tier_idx, tier) in self.config.tiers.iter().enumerate() {
            if tier.max_cells_per_frame == 0 {
                continue;
            }
            let s = tier.effective_grid_size();
            collect_tier_candidates(tier_idx, tier, &self.resident, view, &mut self.candidates);

            // Adjacent chunks must replay the same halo candidates from a shared tier seed.
            let seed = tier_seed(self.config.world_seed, tier_idx);
            for &(_, key) in &self.candidates {
                if generated_count > 0
                    && start.elapsed().as_secs_f32() * 1000.0 >= self.config.max_budget_ms
                {
                    break 'tiers;
                }
                let origin = [key.coord[0] as f32 * s, key.coord[1] as f32 * s];
                let placements = self.scratch.evaluate(
                    pattern,
                    PcgChunk {
                        origin,
                        size: s,
                        seed,
                    },
                    &tier.rules,
                    tier.options,
                    &samplers,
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
mod tests;
