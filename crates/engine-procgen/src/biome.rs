//! Declarative Rule-Based PCG Biome Scatter Evaluator (`engine-procgen::biome`), inspired by UE5
//! PCG Graph. Evaluates elevation, slope (`normal.y`), continuous steepness density falloff,
//! shoreline/river clearance, and O(1) spatial hash-grid within-layer & cross-layer Poisson disk
//! exclusion to place multi-tier forests (canopy -> understory -> cliff-base talus).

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

/// Minimum competition radius (in meters) that activates spatial Poisson exclusion & 3×3 haloing.
const MIN_EXCLUSION_RADIUS: f32 = 0.1;

#[derive(Clone, Copy)]
struct GridBounds {
    min_x: f32,
    min_z: f32,
    span: f32,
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
    fn reset(&mut self, bounds: GridBounds, radius: f32, candidates: usize) {
        // The grid is a broad phase. Wider cells cost more comparisons but never
        // drop candidates. Bound the head table by density and by 4 MiB of u32s.
        const MAX_SIDE: usize = 1024;
        let inner = (2 * candidates.isqrt()).clamp(1, MAX_SIDE - 2);
        let size = radius.max(1.0).max(bounds.span / inner as f32);
        let inv_cell = 1.0 / size;
        let dim = ((bounds.span * inv_cell).ceil() as usize).min(inner) + 2;
        self.origin_x = bounds.min_x - size;
        self.origin_z = bounds.min_z - size;
        self.inv_cell = inv_cell;
        self.dim = dim;
        self.max_radius = 0.0;
        self.heads.clear();
        self.heads.resize(dim * dim, u32::MAX);
        self.points.clear();
    }

    #[inline]
    fn cell_coords(&self, x: f32, z: f32) -> (usize, usize) {
        debug_assert!(self.dim > 0);
        let max_idx = (self.dim - 1) as isize;
        let cx = ((x - self.origin_x) * self.inv_cell).floor() as isize;
        let cz = ((z - self.origin_z) * self.inv_cell).floor() as isize;
        (cx.clamp(0, max_idx) as usize, cz.clamp(0, max_idx) as usize)
    }

    /// Returns `true` if `(x, z)` violates exclusion radius against any existing point.
    /// Uses `max(query_radius, existing_radius)` when cross-layer points have differing crowns.
    fn conflicts(&self, x: f32, z: f32, radius: f32) -> bool {
        if self.points.is_empty()
            || (radius <= MIN_EXCLUSION_RADIUS && self.max_radius <= MIN_EXCLUSION_RADIUS)
        {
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
        debug_assert!(self.points.len() < u32::MAX as usize);
        self.max_radius = self.max_radius.max(radius);
        let (cx, cz) = self.cell_coords(x, z);
        let cell = cz * self.dim + cx;
        let next = self.heads[cell];
        let idx = self.points.len() as u32;
        self.points.push((x, z, radius, next));
        self.heads[cell] = idx;
    }
}

/// Closure-based terrain surface queries shared by biome evaluation and `HiGen` scheduling.
#[derive(Clone, Copy)]
pub struct SurfaceSamplers<H, N, S, E> {
    pub height: H,
    pub normal: N,
    pub shore_dist: S,
    pub exclude: E,
}

struct ChunkEvalContext<'a> {
    pattern: &'a dyn PointPattern,
    chunk: PcgChunk,
    chunk_coord: [i32; 2],
    steepness_falloff: f32,
    halo_radius: Option<f32>,
}

/// Reusable scratch buffers for chunk biome evaluation (one spatial grid + 3 boundary tiers).
#[derive(Default)]
pub(crate) struct BiomeEvalScratch {
    grid: PoissonGrid,
    tiers: [Vec<(bool, PcgPlacement)>; 3],
}

impl BiomeEvalScratch {
    pub(crate) fn evaluate<H, N, S, E>(
        &mut self,
        pattern: &dyn PointPattern,
        chunk: PcgChunk,
        rules: &[BiomeLayerRule],
        options: BiomeEvaluationOptions,
        samplers: &SurfaceSamplers<H, N, S, E>,
    ) -> Vec<PcgPlacement>
    where
        H: Fn(f32, f32) -> f32,
        N: Fn(f32, f32) -> Vec3,
        S: Fn(f32, f32) -> f32,
        E: Fn(f32, f32) -> bool,
    {
        for tier in &mut self.tiers {
            tier.clear();
        }
        if rules.is_empty() {
            return Vec::new();
        }

        let PcgChunk {
            origin: [origin_x, origin_z],
            size: chunk_size,
            ..
        } = chunk;
        let chunk_denom = chunk_size.max(1e-4);
        let mut max_rule_r = 0.0_f32;
        let mut total_candidates = 0usize;
        for rule in rules {
            max_rule_r = max_rule_r.max(rule.competition_radius);
            total_candidates = total_candidates.saturating_add(rule.candidates_per_chunk);
        }
        let use_halo = max_rule_r > MIN_EXCLUSION_RADIUS && chunk_size >= max_rule_r * 4.5;
        let chunk_count = if use_halo { 9 } else { 1 };
        let padding = if use_halo { chunk_size } else { 0.0 };
        let bounds = GridBounds {
            min_x: origin_x - padding,
            min_z: origin_z - padding,
            span: chunk_size + 2.0 * padding,
        };
        let shared = options.cross_layer_exclusion && max_rule_r > MIN_EXCLUSION_RADIUS;
        if shared {
            self.grid.reset(
                bounds,
                max_rule_r,
                total_candidates.saturating_mul(chunk_count),
            );
        }

        let ctx = ChunkEvalContext {
            pattern,
            chunk,
            chunk_coord: [
                (origin_x / chunk_denom).round() as i32,
                (origin_z / chunk_denom).round() as i32,
            ],
            steepness_falloff: options.steepness_falloff,
            halo_radius: use_halo.then_some(max_rule_r),
        };
        let mut out = Vec::new();
        for (rule_idx, rule) in rules.iter().enumerate() {
            let has_radius = rule.competition_radius > MIN_EXCLUSION_RADIUS;
            let track_grid = shared || has_radius;
            if !shared && has_radius {
                self.grid.reset(
                    bounds,
                    rule.competition_radius,
                    rule.candidates_per_chunk.saturating_mul(chunk_count),
                );
            }
            let neighbors = i32::from(use_halo && track_grid);
            self.sample_rule_candidates(&ctx, rule_idx, rule, neighbors, samplers);
            self.resolve_rule_tiers(rule.competition_radius, track_grid, &mut out);
        }
        out
    }

    fn sample_rule_candidates<H, N, S, E>(
        &mut self,
        ctx: &ChunkEvalContext<'_>,
        rule_idx: usize,
        rule: &BiomeLayerRule,
        neighbors: i32,
        samplers: &SurfaceSamplers<H, N, S, E>,
    ) where
        H: Fn(f32, f32) -> f32,
        N: Fn(f32, f32) -> Vec3,
        S: Fn(f32, f32) -> f32,
        E: Fn(f32, f32) -> bool,
    {
        let chunk = ctx.chunk;
        let PcgChunk {
            origin: [origin_x, origin_z],
            size: chunk_size,
            seed,
        } = chunk;
        let [cx, cz] = ctx.chunk_coord;
        let grid_side = ((rule.candidates_per_chunk as f32).sqrt().ceil() as usize).max(2);
        let cell_w = chunk_size / grid_side as f32;

        for oz in -neighbors..=neighbors {
            let Some(ncz) = cz.checked_add(oz) else {
                continue;
            };
            let n_origin_z = origin_z + oz as f32 * chunk_size;
            for ox in -neighbors..=neighbors {
                let Some(ncx) = cx.checked_add(ox) else {
                    continue;
                };
                let n_origin_x = origin_x + ox as f32 * chunk_size;
                let local = ox == 0 && oz == 0;

                for k in 0..rule.candidates_per_chunk {
                    let mut rng = biome_candidate_rng(seed, ncx, ncz, rule_idx, k);
                    let gx = k % grid_side;
                    let gz = (k / grid_side) % grid_side;
                    let jx = rng.range(0.08, 0.92);
                    let jz = rng.range(0.08, 0.92);
                    let [dx, dz] = ctx.pattern.offset([gx, gz], [jx, jz]);
                    let x = n_origin_x + (gx as f32 + dx) * cell_w;
                    let z = n_origin_z + (gz as f32 + dz) * cell_w;

                    let tier = if let Some(max_r) = ctx.halo_radius {
                        let Some(tier) =
                            chunk.boundary_tier([n_origin_x, n_origin_z], [x, z], max_r)
                        else {
                            continue;
                        };
                        tier
                    } else {
                        0
                    };

                    if (samplers.exclude)(x, z) || (samplers.shore_dist)(x, z) < rule.min_shore_dist
                    {
                        continue;
                    }
                    let y = (samplers.height)(x, z);
                    if y < rule.min_altitude || y > rule.max_altitude {
                        continue;
                    }
                    let n = (samplers.normal)(x, z);
                    if n.y < rule.min_normal_y || n.y > rule.max_normal_y {
                        continue;
                    }
                    if ctx.steepness_falloff > 1e-4 {
                        let smooth = engine_core::smoothstep(
                            (n.y - rule.min_normal_y) / ctx.steepness_falloff,
                        );
                        if rng.next_f32() > smooth {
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
                    self.tiers[tier].push((local, placement));
                }
            }
        }
    }

    fn resolve_rule_tiers(
        &mut self,
        rule_radius: f32,
        track_grid: bool,
        out: &mut Vec<PcgPlacement>,
    ) {
        if !track_grid {
            for tier in &mut self.tiers {
                out.extend(tier.drain(..).map(|(local, placement)| {
                    debug_assert!(local);
                    placement
                }));
            }
            return;
        }
        for tier in &mut self.tiers {
            for (local, placement) in tier.drain(..) {
                let Vec3 { x, z, .. } = placement.position;
                if self.grid.conflicts(x, z, rule_radius) {
                    continue;
                }
                // Later layers can require spacing even from an earlier zero-radius point.
                self.grid.insert(x, z, rule_radius);
                if local {
                    out.push(placement);
                }
            }
        }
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
    let samplers = SurfaceSamplers {
        height: height_fn,
        normal: normal_fn,
        shore_dist: shore_dist_fn,
        exclude: exclude_fn,
    };
    evaluate_pcg_chunk_ex(
        pattern,
        chunk,
        rules,
        BiomeEvaluationOptions::default(),
        &samplers,
    )
}

/// Extended PCG evaluator with O(1) cross-layer Poisson exclusion, continuous steepness density,
/// and 3×3 deterministic halo neighbor seeding eliminating chunk-border dead-zone corridors.
pub fn evaluate_pcg_chunk_ex<H, N, S, E>(
    pattern: &dyn PointPattern,
    chunk: PcgChunk,
    rules: &[BiomeLayerRule],
    options: BiomeEvaluationOptions,
    samplers: &SurfaceSamplers<H, N, S, E>,
) -> Vec<PcgPlacement>
where
    H: Fn(f32, f32) -> f32,
    N: Fn(f32, f32) -> Vec3,
    S: Fn(f32, f32) -> f32,
    E: Fn(f32, f32) -> bool,
{
    BiomeEvalScratch::default().evaluate(pattern, chunk, rules, options, samplers)
}

#[cfg(test)]
mod tests;
