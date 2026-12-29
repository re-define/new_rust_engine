//! Declarative Rule-Based PCG Biome Scatter Evaluator (`procgen-biome`), inspired by UE5 PCG Graph.
//! Evaluates elevation, slope (`normal.y`), continuous steepness density falloff, shoreline/river
//! clearance, and O(1) spatial hash-grid within-layer & cross-layer Poisson disk exclusion to place
//! multi-tier forests (canopy -> understory -> cliff-base talus).

use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Deterministic terrain surface contract shared by biome evaluation and runtime `HiGen` scheduling.
pub trait TerrainSurface: Send + Sync + 'static {
    fn height(&self, x: f32, z: f32) -> f32;
    fn normal(&self, x: f32, z: f32) -> Vec3;
    fn shore_distance(&self, x: f32, z: f32) -> f32;
    fn is_excluded(&self, x: f32, z: f32) -> bool;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BiomeLayerRule {
    pub layer_id: u32,
    pub min_altitude: f32,
    pub max_altitude: f32,
    pub min_normal_y: f32,
    pub max_normal_y: f32,
    /// Minimum signed distance from water shoreline (`> 0` keeps objects dry on land).
    pub min_shore_dist: f32,
    /// Minimum spacing between objects in this layer (ecological competition / Poisson disk exclusion).
    pub competition_radius: f32,
    pub scale_range: [f32; 2],
    /// Target candidate evaluations per `128m × 128m` spatial chunk.
    pub candidates_per_chunk: usize,
}

/// Optional continuous density & cross-layer competition controls for `evaluate_pcg_chunk_ex`.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct BiomeEvaluationOptions {
    /// When `true`, earlier layers (e.g. canopy trees) exclude later layers (e.g. shrubs/rocks)
    /// using an O(1) shared spatial hash grid across the entire stack.
    pub cross_layer_exclusion: bool,
    /// Continuous steepness falloff width (`normal.y` margin above `min_normal_y` where placement
    /// probability ramps smoothly from `0.0 -> 1.0`, inspired by UE 5.10 PCG Steepness / Density).
    /// `0.0` keeps sharp threshold acceptance.
    pub steepness_falloff: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct PcgPlacement {
    pub layer_id: u32,
    pub position: Vec3,
    pub yaw: f32,
    pub scale: f32,
    pub variant: usize,
}

fn biome_candidate_rng(seed: u64, cx: i32, cz: i32, rule_idx: usize, k: usize) -> crate::rng::Rng {
    let mixed = seed
        ^ (cx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (cz as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9)
        ^ (rule_idx as u64).wrapping_mul(0x94d0_49bb_1331_11eb)
        ^ (k as u64).wrapping_mul(0xd6e8_feb8_6659_fd93);
    crate::rng::Rng::with_salt(mixed, 0x517c_c1b7_2722_0a95)
}

#[derive(Clone, Copy, Debug)]
pub struct PcgChunk {
    pub origin: [f32; 2],
    pub size: f32,
    pub seed: u64,
}

/// A scene can override candidate placement without reimplementing terrain
/// tests, spacing, scaling, or deterministic seeding. Offsets are cell-local.
pub trait PointPattern {
    fn offset(&self, cell: [usize; 2], jitter: [f32; 2]) -> [f32; 2];
}
pub struct Scatter;
impl PointPattern for Scatter {
    fn offset(&self, _: [usize; 2], jitter: [f32; 2]) -> [f32; 2] {
        jitter
    }
}
pub struct Grid;
impl PointPattern for Grid {
    fn offset(&self, _: [usize; 2], _: [f32; 2]) -> [f32; 2] {
        [0.5; 2]
    }
}

/// Flat 2D spatial grid backed by an intrusive singly-linked list (2 contiguous `Vec`s total:
/// zero `HashMap` SipHash overhead and zero per-cell heap allocations!).
#[derive(Default)]
struct PoissonGrid {
    origin_x: f32,
    origin_z: f32,
    inv_cell: f32,
    dim: usize,
    max_radius: f32,
    /// Head index into `points` per grid cell (`u32::MAX` = empty).
    heads: Vec<u32>,
    /// Packed `(x, z, radius, next_idx)`.
    points: Vec<(f32, f32, f32, u32)>,
}

impl PoissonGrid {
    fn reset(&mut self, min_x: f32, min_z: f32, span: f32, radius: f32) {
        let size = radius.max(1.0);
        self.origin_x = min_x - size;
        self.origin_z = min_z - size;
        self.inv_cell = 1.0 / size;
        self.dim = (span * self.inv_cell).ceil() as usize + 2;
        self.max_radius = 0.0;
        self.heads.clear();
        self.heads.resize(self.dim * self.dim, u32::MAX);
        self.points.clear();
    }

    #[inline]
    fn cell_coords(&self, x: f32, z: f32) -> (usize, usize) {
        let cx = ((x - self.origin_x) * self.inv_cell).floor() as isize;
        let cz = ((z - self.origin_z) * self.inv_cell).floor() as isize;
        (
            cx.clamp(0, (self.dim - 1) as isize) as usize,
            cz.clamp(0, (self.dim - 1) as isize) as usize,
        )
    }

    /// Returns `true` if `(x, z)` violates exclusion radius against any existing point.
    /// Uses `max(query_radius, existing_radius)` when cross-layer points have differing crowns.
    fn conflicts(&self, x: f32, z: f32, radius: f32) -> bool {
        if self.points.is_empty() || (radius <= 0.1 && self.max_radius <= 0.1) {
            return false;
        }
        let reach = radius.max(self.max_radius);
        let (min_cx, min_cz) = self.cell_coords(x - reach, z - reach);
        let (max_cx, max_cz) = self.cell_coords(x + reach, z + reach);
        for cz in min_cz..=max_cz {
            let row = cz * self.dim;
            for cx in min_cx..=max_cx {
                let mut idx = self.heads[row + cx];
                while idx != u32::MAX {
                    let (px, pz, pr, next) = self.points[idx as usize];
                    let min_d = radius.max(pr);
                    let dx = px - x;
                    let dz = pz - z;
                    if dx * dx + dz * dz < min_d * min_d {
                        return true;
                    }
                    idx = next;
                }
            }
        }
        false
    }

    fn insert(&mut self, x: f32, z: f32, radius: f32) {
        self.max_radius = self.max_radius.max(radius);
        let (cx, cz) = self.cell_coords(x, z);
        let cell = cz * self.dim + cx;
        let next = self.heads[cell];
        let idx = self.points.len() as u32;
        self.points.push((x, z, radius, next));
        self.heads[cell] = idx;
    }
}

/// Evaluate a stack of `BiomeLayerRule`s over one spatial chunk `[origin_x..origin_x+size] × [origin_z..origin_z+size]`.
/// Competition is evaluated in O(1) via spatial hashing independently per layer.
pub fn evaluate_pcg_chunk<H, N, S, E>(
    pattern: &dyn PointPattern,
    chunk: PcgChunk,
    rules: &[BiomeLayerRule],
    height_fn: H,
    normal_fn: N,
    shore_dist_fn: S,
    exclude_fn: E,
) -> Vec<PcgPlacement>
where
    H: Fn(f32, f32) -> f32,
    N: Fn(f32, f32) -> Vec3,
    S: Fn(f32, f32) -> f32,
    E: Fn(f32, f32) -> bool,
{
    evaluate_pcg_chunk_ex(
        pattern,
        chunk,
        rules,
        BiomeEvaluationOptions::default(),
        height_fn,
        normal_fn,
        shore_dist_fn,
        exclude_fn,
    )
}

impl PcgChunk {
    // Exact 3-tier boundary decomposition (`Tier 0 Interiors -> Tier 1 Decoupled Edges -> Tier 2 Corners`):
    // - Tier 0: `dist_x >= h && dist_z >= h` (separated from other chunks' interiors by >= 2h > r)
    // - Tier 1: `(dist_x < h && dist_z >= c)` or `(dist_z < h && dist_x >= c)` where `c = 1.75 * h`.
    //   Any X-edge and Z-edge are separated by >= sqrt(0.75^2 + 0.75^2) * h = 1.0607 * h > h, so every
    //   edge strip in the infinite 2D plane is 100% mutually independent and depends ONLY on Tier 0!
    // - Tier 2: corner patches (`dist_x < c && dist_z < c` outside Tier 0), separated by `L - 2c >= h`
    //   and depending ONLY on the 4 adjacent Tier 0 interiors + 4 adjacent Tier 1 edges inside the 3×3!
    fn boundary_tier(self, [nx, nz]: [f32; 2], [x, z]: [f32; 2], h: f32) -> Option<usize> {
        let distance = |d: f32| {
            let local = d.clamp(0.0, self.size);
            local.min(self.size - local)
        };
        let dx = distance(x - nx);
        let dz = distance(z - nz);
        if dx >= h && dz >= h {
            // All neighbor interiors participate in transitive greedy placement.
            return Some(0);
        }
        let [x0, z0] = self.origin;
        let near_x = (x - x0).abs().min((x - (x0 + self.size)).abs());
        let near_z = (z - z0).abs().min((z - (z0 + self.size)).abs());
        let c = 1.75 * h;
        // Outside interiors only the four touching corners and seams affect this chunk.
        if dx < c && dz < c {
            (near_x < c && near_z < c).then_some(2)
        } else {
            ((dx < h && near_x < h) || (dz < h && near_z < h)).then_some(1)
        }
    }
}

/// Extended PCG evaluator with O(1) cross-layer Poisson exclusion, continuous steepness density,
/// and 3×3 deterministic halo neighbor seeding eliminating chunk-border dead-zone corridors.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_pcg_chunk_ex<H, N, S, E>(
    pattern: &dyn PointPattern,
    chunk: PcgChunk,
    rules: &[BiomeLayerRule],
    options: BiomeEvaluationOptions,
    height_fn: H,
    normal_fn: N,
    shore_dist_fn: S,
    exclude_fn: E,
) -> Vec<PcgPlacement>
where
    H: Fn(f32, f32) -> f32,
    N: Fn(f32, f32) -> Vec3,
    S: Fn(f32, f32) -> f32,
    E: Fn(f32, f32) -> bool,
{
    let PcgChunk {
        origin: [origin_x, origin_z],
        size: chunk_size,
        seed,
    } = chunk;
    let cx = (origin_x / chunk_size.max(1e-4)).round() as i32;
    let cz = (origin_z / chunk_size.max(1e-4)).round() as i32;

    let max_rule_r = rules
        .iter()
        .map(|r| r.competition_radius)
        .fold(0.0_f32, f32::max);
    let use_halo = max_rule_r > 0.1 && chunk_size >= max_rule_r * 4.5;
    let padding = if use_halo { chunk_size } else { 0.0 };
    let halo_span = chunk_size + 2.0 * padding;
    let halo_min_x = origin_x - padding;
    let halo_min_z = origin_z - padding;
    let shared = options.cross_layer_exclusion && max_rule_r > 0.1;
    let mut grid = PoissonGrid::default();
    if shared {
        grid.reset(halo_min_x, halo_min_z, halo_span, max_rule_r);
    }
    let mut tiers: [Vec<(bool, PcgPlacement)>; 3] = Default::default();
    let mut out = Vec::new();
    for (rule_idx, rule) in rules.iter().enumerate() {
        let grid_side = ((rule.candidates_per_chunk as f32).sqrt().ceil() as usize).max(2);
        let cell_w = chunk_size / grid_side as f32;
        let has_radius = rule.competition_radius > 0.1;
        let neighbors: i32 = if use_halo && (has_radius || shared) {
            1
        } else {
            0
        };
        let rule_offsets =
            (-neighbors..=neighbors).flat_map(|z| (-neighbors..=neighbors).map(move |x| (x, z)));
        if !shared && has_radius {
            grid.reset(halo_min_x, halo_min_z, halo_span, rule.competition_radius);
        }

        for (ox, oz) in rule_offsets {
            let ncx = cx + ox;
            let ncz = cz + oz;
            let n_origin_x = origin_x + ox as f32 * chunk_size;
            let n_origin_z = origin_z + oz as f32 * chunk_size;

            for k in 0..rule.candidates_per_chunk {
                let mut rng = biome_candidate_rng(seed, ncx, ncz, rule_idx, k);
                let gx = k % grid_side;
                let gz = (k / grid_side) % grid_side;
                let jx = rng.range(0.08, 0.92);
                let jz = rng.range(0.08, 0.92);
                let [dx, dz] = pattern.offset([gx, gz], [jx, jz]);
                let x = n_origin_x + (gx as f32 + dx) * cell_w;
                let z = n_origin_z + (gz as f32 + dz) * cell_w;

                let tier = if use_halo {
                    let Some(tier) =
                        chunk.boundary_tier([n_origin_x, n_origin_z], [x, z], max_rule_r)
                    else {
                        continue;
                    };
                    tier
                } else {
                    0
                };

                if exclude_fn(x, z) || shore_dist_fn(x, z) < rule.min_shore_dist {
                    continue;
                }
                let y = height_fn(x, z);
                if y < rule.min_altitude || y > rule.max_altitude {
                    continue;
                }
                let n = normal_fn(x, z);
                if n.y < rule.min_normal_y || n.y > rule.max_normal_y {
                    continue;
                }
                if options.steepness_falloff > 1e-4 {
                    let smooth = engine_core::smoothstep(
                        (n.y - rule.min_normal_y) / options.steepness_falloff,
                    );
                    if rng.range(0.0, 1.0) > smooth {
                        continue;
                    }
                }
                let yaw = rng.range(0.0, std::f32::consts::TAU);
                let scale = rng.range(rule.scale_range[0], rule.scale_range[1]);
                let placement = PcgPlacement {
                    layer_id: rule.layer_id,
                    position: Vec3::new(x, y, z),
                    yaw,
                    scale,
                    variant: k,
                };
                tiers[tier].push((ox == 0 && oz == 0, placement));
            }
        }

        for tier in &mut tiers {
            for (local, placement) in tier.drain(..) {
                if shared || has_radius {
                    let Vec3 { x, z, .. } = placement.position;
                    if grid.conflicts(x, z, rule.competition_radius) {
                        continue;
                    }
                    // Later layers can require spacing even from an earlier zero-radius point.
                    grid.insert(x, z, rule.competition_radius);
                }
                if local {
                    out.push(placement);
                }
            }
        }
    }

    out
}

#[cfg(test)]
mod tests;
