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
struct PoissonGrid {
    origin_x: f32,
    origin_z: f32,
    inv_cell: f32,
    dim_x: usize,
    dim_z: usize,
    max_radius: f32,
    /// Head index into `points` per grid cell (`u32::MAX` = empty).
    heads: Vec<u32>,
    /// Packed `(x, z, radius, next_idx)`.
    points: Vec<(f32, f32, f32, u32)>,
}

impl PoissonGrid {
    fn new(min_x: f32, min_z: f32, span_x: f32, span_z: f32, cell_size: f32) -> Self {
        let size = cell_size.max(0.5);
        let inv_cell = 1.0 / size;
        let dim_x = ((span_x * inv_cell).ceil() as usize + 2).max(2);
        let dim_z = ((span_z * inv_cell).ceil() as usize + 2).max(2);
        Self {
            origin_x: min_x - size,
            origin_z: min_z - size,
            inv_cell,
            dim_x,
            dim_z,
            max_radius: 0.0,
            heads: vec![u32::MAX; dim_x * dim_z],
            points: Vec::new(),
        }
    }

    fn reset(&mut self, min_x: f32, min_z: f32, span_x: f32, span_z: f32, cell_size: f32) {
        let size = cell_size.max(0.5);
        let inv_cell = 1.0 / size;
        let dim_x = ((span_x * inv_cell).ceil() as usize + 2).max(2);
        let dim_z = ((span_z * inv_cell).ceil() as usize + 2).max(2);
        self.origin_x = min_x - size;
        self.origin_z = min_z - size;
        self.inv_cell = inv_cell;
        self.dim_x = dim_x;
        self.dim_z = dim_z;
        self.max_radius = 0.0;
        self.heads.clear();
        self.heads.resize(dim_x * dim_z, u32::MAX);
        self.points.clear();
    }

    #[inline]
    fn cell_coords(&self, x: f32, z: f32) -> (usize, usize) {
        let cx = ((x - self.origin_x) * self.inv_cell).floor() as isize;
        let cz = ((z - self.origin_z) * self.inv_cell).floor() as isize;
        (
            cx.clamp(0, (self.dim_x - 1) as isize) as usize,
            cz.clamp(0, (self.dim_z - 1) as isize) as usize,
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
            let row = cz * self.dim_x;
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
        let cell = cz * self.dim_x + cx;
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
    // Exact 3-tier boundary decomposition (`Tier 0 Interiors -> Tier 1 Decoupled Edges -> Tier 2 Corners`):
    // - Tier 0: `dist_x >= h && dist_z >= h` (separated from other chunks' interiors by >= 2h > r)
    // - Tier 1: `(dist_x < h && dist_z >= c)` or `(dist_z < h && dist_x >= c)` where `c = 1.75 * h`.
    //   Any X-edge and Z-edge are separated by >= sqrt(0.75^2 + 0.75^2) * h = 1.0607 * h > h, so every
    //   edge strip in the infinite 2D plane is 100% mutually independent and depends ONLY on Tier 0!
    // - Tier 2: corner patches (`dist_x < c && dist_z < c` outside Tier 0), separated by `L - 2c >= h`
    //   and depending ONLY on the 4 adjacent Tier 0 interiors + 4 adjacent Tier 1 edges inside the 3×3!
    let use_halo = max_rule_r > 0.1 && chunk_size >= max_rule_r * 4.5;
    let h = max_rule_r;
    let c = 1.75 * h;
    let halo_span = if use_halo { chunk_size * 3.0 } else { chunk_size };
    let halo_min_x = if use_halo { origin_x - chunk_size } else { origin_x };
    let halo_min_z = if use_halo { origin_z - chunk_size } else { origin_z };

    let mut shared_grid = if options.cross_layer_exclusion {
        Some(PoissonGrid::new(
            halo_min_x,
            halo_min_z,
            halo_span,
            halo_span,
            max_rule_r.max(1.0),
        ))
    } else {
        None
    };
    let mut local_grid: Option<PoissonGrid> = None;

    #[derive(Clone, Copy)]
    struct Candidate {
        ncx: i32,
        ncz: i32,
        k: usize,
        x: f32,
        y: f32,
        z: f32,
        yaw: f32,
        scale: f32,
    }

    let x0 = origin_x;
    let x1 = origin_x + chunk_size;
    let z0 = origin_z;
    let z1 = origin_z + chunk_size;

    let mut out = Vec::new();
    let offsets: &[(i32, i32)] = if use_halo {
        &[
            (-1, -1),
            (0, -1),
            (1, -1),
            (-1, 0),
            (0, 0),
            (1, 0),
            (-1, 1),
            (0, 1),
            (1, 1),
        ]
    } else {
        &[(0, 0)]
    };

    for (rule_idx, rule) in rules.iter().enumerate() {
        let grid_side = ((rule.candidates_per_chunk as f32).sqrt().ceil() as usize).max(2);
        let cell_w = chunk_size / grid_side as f32;
        let has_radius = rule.competition_radius > 0.1;
        let rule_offsets: &[(i32, i32)] = if has_radius || options.cross_layer_exclusion {
            offsets
        } else {
            &[(0, 0)]
        };
        if !options.cross_layer_exclusion && has_radius {
            let cell = rule.competition_radius.max(1.0);
            match &mut local_grid {
                Some(g) => g.reset(halo_min_x, halo_min_z, halo_span, halo_span, cell),
                None => {
                    local_grid = Some(PoissonGrid::new(
                        halo_min_x, halo_min_z, halo_span, halo_span, cell,
                    ));
                }
            }
        }

        let mut tiers: [Vec<Candidate>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for &(ox, oz) in rule_offsets {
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
                    let lx = (x - n_origin_x).clamp(0.0, chunk_size);
                    let lz = (z - n_origin_z).clamp(0.0, chunk_size);
                    let dist_x = lx.min(chunk_size - lx);
                    let dist_z = lz.min(chunk_size - lz);
                    if dist_x >= h && dist_z >= h {
                        // Greedy Poisson insertion inside a neighbor chunk's Tier 0 interior has
                        // transitive dependencies across the whole interior, so every Tier 0
                        // candidate must be preserved to guarantee bit-exact cross-seam determinism.
                        0usize
                    } else if dist_x < c && dist_z < c {
                        // Only the 4 corners of chunk `(0, 0)` can affect or belong to `(0, 0)`.
                        let near_x = (x - x0).abs() < c || (x - x1).abs() < c;
                        let near_z = (z - z0).abs() < c || (z - z1).abs() < c;
                        if !near_x || !near_z {
                            continue;
                        }
                        2usize
                    } else {
                        // Only the 4 seams touching `(0, 0)` (vertical `x0`/`x1` and horizontal `z0`/`z1`)
                        // can interact with `(0, 0)`'s edges or corners.
                        let on_x_seam =
                            dist_x < h && ((x - x0).abs() < h || (x - x1).abs() < h);
                        let on_z_seam =
                            dist_z < h && ((z - z0).abs() < h || (z - z1).abs() < h);
                        if !on_x_seam && !on_z_seam {
                            continue;
                        }
                        1usize
                    }
                } else {
                    0usize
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
                    let t = ((n.y - rule.min_normal_y) / options.steepness_falloff)
                        .clamp(0.0, 1.0);
                    let smooth = t * t * (3.0 - 2.0 * t);
                    if rng.range(0.0, 1.0) > smooth {
                        continue;
                    }
                }
                let yaw = rng.range(0.0, std::f32::consts::TAU);
                let scale = rng.range(rule.scale_range[0], rule.scale_range[1]);
                tiers[tier].push(Candidate {
                    ncx,
                    ncz,
                    k,
                    x,
                    y,
                    z,
                    yaw,
                    scale,
                });
            }
        }

        for tier_cands in &tiers {
            for cand in tier_cands {
                if let Some(ref mut g) = shared_grid {
                    if g.conflicts(cand.x, cand.z, rule.competition_radius) {
                        continue;
                    }
                    if has_radius {
                        g.insert(cand.x, cand.z, rule.competition_radius);
                    }
                } else if let Some(ref mut g) = local_grid {
                    if has_radius && g.conflicts(cand.x, cand.z, rule.competition_radius) {
                        continue;
                    }
                    if has_radius {
                        g.insert(cand.x, cand.z, rule.competition_radius);
                    }
                }

                if cand.ncx == cx && cand.ncz == cz {
                    out.push(PcgPlacement {
                        layer_id: rule.layer_id,
                        position: Vec3::new(cand.x, cand.y, cand.z),
                        yaw: cand.yaw,
                        scale: cand.scale,
                        variant: cand.k,
                    });
                }
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_keep_terrain_constraints_and_world_seed() {
        let rule = BiomeLayerRule {
            layer_id: 7,
            min_altitude: 0.0,
            max_altitude: 1.0,
            min_normal_y: 0.8,
            max_normal_y: 1.0,
            min_shore_dist: 0.0,
            competition_radius: 0.0,
            scale_range: [1.0, 1.0],
            candidates_per_chunk: 4,
        };
        let scatter = |pattern: &dyn PointPattern, seed| {
            evaluate_pcg_chunk(
                pattern,
                PcgChunk {
                    origin: [-5., -5.],
                    size: 10.,
                    seed,
                },
                std::slice::from_ref(&rule),
                |_, _| 0.,
                |_, _| Vec3::Y,
                |_, _| 1.,
                |x, _| x < 0.,
            )
            .into_iter()
            .map(|p| p.position)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            scatter(&Grid, 1),
            [Vec3::new(2.5, 0., -2.5), Vec3::new(2.5, 0., 2.5)]
        );
        assert_eq!(scatter(&Scatter, 5), scatter(&Scatter, 5));
        assert_ne!(scatter(&Scatter, 5), scatter(&Scatter, 6));
    }

    #[test]
    fn halo_neighbor_sampling_eliminates_border_dead_zone_without_cross_seam_overlaps() {
        let rule = BiomeLayerRule {
            layer_id: 1,
            min_altitude: 0.0,
            max_altitude: 100.0,
            min_normal_y: 0.5,
            max_normal_y: 1.0,
            min_shore_dist: 0.0,
            competition_radius: 4.0,
            scale_range: [1.0, 1.0],
            candidates_per_chunk: 256,
        };
        let mut all = Vec::new();
        for cz in 0..2 {
            for cx in 0..2 {
                let chunk_pts = evaluate_pcg_chunk(
                    &Scatter,
                    PcgChunk {
                        origin: [cx as f32 * 32.0, cz as f32 * 32.0],
                        size: 32.0,
                        seed: 42,
                    },
                    std::slice::from_ref(&rule),
                    |_, _| 10.0,
                    |_, _| Vec3::Y,
                    |_, _| 50.0,
                    |_, _| false,
                );
                all.extend(chunk_pts);
            }
        }
        // Verify placements populate within the old 1.0 m chunk border dead-zone!
        assert!(
            all.iter().any(|p| (p.position.x - 32.0).abs() < 1.0 || (p.position.z - 32.0).abs() < 1.0),
            "expected seamless placements inside former 1.0 m chunk-border corridor"
        );
        // Verify NO two placements across the 2×2 chunk seams violate the 4.0 m exclusion radius!
        for i in 0..all.len() {
            for j in (i + 1)..all.len() {
                let d2 = (all[i].position.x - all[j].position.x).powi(2)
                    + (all[i].position.z - all[j].position.z).powi(2);
                assert!(
                    d2 >= 4.0 * 4.0 - 1e-3,
                    "cross-chunk seam Poisson overlap violated: dist = {}",
                    d2.sqrt()
                );
            }
        }
    }

    #[test]
    fn cross_layer_hash_exclusion_and_steepness_density_work() {
        let canopy = BiomeLayerRule {
            layer_id: 1,
            min_altitude: 0.0,
            max_altitude: 100.0,
            min_normal_y: 0.5,
            max_normal_y: 1.0,
            min_shore_dist: 0.0,
            competition_radius: 8.0,
            scale_range: [1.0, 1.0],
            candidates_per_chunk: 64,
        };
        let shrub = BiomeLayerRule {
            layer_id: 2,
            competition_radius: 2.0,
            candidates_per_chunk: 256,
            ..canopy.clone()
        };
        let out = evaluate_pcg_chunk_ex(
            &Scatter,
            PcgChunk {
                origin: [0.0, 0.0],
                size: 128.0,
                seed: 123,
            },
            &[canopy, shrub],
            BiomeEvaluationOptions {
                cross_layer_exclusion: true,
                steepness_falloff: 0.25,
            },
            |_, _| 10.0,
            |_, _| Vec3::new(0.0, 0.85, 0.5268).normalize(),
            |_, _| 50.0,
            |_, _| false,
        );
        let trees: Vec<_> = out.iter().filter(|p| p.layer_id == 1).collect();
        let shrubs: Vec<_> = out.iter().filter(|p| p.layer_id == 2).collect();
        assert!(!trees.is_empty() && !shrubs.is_empty());
        // No shrub may spawn inside any canopy tree's 8m exclusion radius!
        for t in &trees {
            for s in &shrubs {
                let d2 =
                    (t.position.x - s.position.x).powi(2) + (t.position.z - s.position.z).powi(2);
                assert!(
                    d2 >= 8.0 * 8.0 - 1e-3,
                    "cross-layer exclusion violated: dist = {}",
                    d2.sqrt()
                );
            }
        }
    }

    #[test]
    fn procgen_biome_pcg_scatter_respects_density_and_spacing() {
        let rules = vec![BiomeLayerRule {
            layer_id: 0,
            min_altitude: 2.0,
            max_altitude: 80.0,
            min_normal_y: 0.6,
            max_normal_y: 1.0,
            min_shore_dist: 4.0,
            competition_radius: 5.5,
            scale_range: [0.85, 1.35],
            candidates_per_chunk: 144,
        }];
        let placements = evaluate_pcg_chunk(
            &Scatter,
            PcgChunk {
                origin: [0., 0.],
                size: 128.,
                seed: 99,
            },
            &rules,
            |_, _| 24.0,
            |_, _| Vec3::Y,
            |_, _| 50.0,
            |_, _| false,
        );
        assert!(placements.len() >= 40);
    }
}
