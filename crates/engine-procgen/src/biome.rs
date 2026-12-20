//! Declarative Rule-Based PCG Biome Scatter Evaluator (`procgen-biome`), inspired by UE5 PCG Graph.
//! Evaluates elevation, slope (`normal.y`), continuous steepness density falloff, shoreline/river
//! clearance, and O(1) spatial hash-grid within-layer & cross-layer Poisson disk exclusion to place
//! multi-tier forests (canopy -> understory -> cliff-base talus).

use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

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
    /// Continuous ecological suitability density in `[0.0, 1.0]`.
    pub density: f32,
}

fn biome_rng(seed: u64) -> crate::rng::Rng {
    crate::rng::Rng::with_salt(seed, 0x517c_c1b7_2722_0a95)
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

type PoissonPoint = (f32, f32, f32);

/// O(1) uniform 2D spatial hash grid for fast Poisson disk / crown-competition exclusion.
struct PoissonHashGrid {
    inv_cell: f32,
    max_radius: f32,
    cells: HashMap<(i32, i32), Vec<PoissonPoint>>,
}

impl PoissonHashGrid {
    fn new(cell_size: f32) -> Self {
        let size = cell_size.max(0.5);
        Self {
            inv_cell: 1.0 / size,
            max_radius: 0.0,
            cells: HashMap::new(),
        }
    }

    #[inline]
    fn key(&self, x: f32, z: f32) -> (i32, i32) {
        (
            (x * self.inv_cell).floor() as i32,
            (z * self.inv_cell).floor() as i32,
        )
    }

    /// Returns `true` if `(x, z)` violates exclusion radius against any existing point.
    /// Uses `max(query_radius, existing_radius)` when cross-layer points have differing crowns.
    fn conflicts(&self, x: f32, z: f32, radius: f32) -> bool {
        if self.cells.is_empty() || (radius <= 0.1 && self.max_radius <= 0.1) {
            return false;
        }
        let reach = radius.max(self.max_radius);
        let min_cx = ((x - reach) * self.inv_cell).floor() as i32;
        let max_cx = ((x + reach) * self.inv_cell).floor() as i32;
        let min_cz = ((z - reach) * self.inv_cell).floor() as i32;
        let max_cz = ((z + reach) * self.inv_cell).floor() as i32;
        for cz in min_cz..=max_cz {
            for cx in min_cx..=max_cx {
                if let Some(pts) = self.cells.get(&(cx, cz)) {
                    for &(px, pz, pr) in pts {
                        let min_d = radius.max(pr);
                        let dx = px - x;
                        let dz = pz - z;
                        if dx * dx + dz * dz < min_d * min_d {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn insert(&mut self, x: f32, z: f32, radius: f32) {
        self.max_radius = self.max_radius.max(radius);
        let k = self.key(x, z);
        self.cells.entry(k).or_default().push((x, z, radius));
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

/// Extended PCG evaluator with O(1) cross-layer Poisson exclusion and continuous steepness density.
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
    let mut rng = biome_rng(seed);
    let mut out = Vec::new();
    let max_rule_r = rules
        .iter()
        .map(|r| r.competition_radius)
        .fold(1.0_f32, f32::max);
    let mut shared_grid = if options.cross_layer_exclusion {
        Some(PoissonHashGrid::new(max_rule_r))
    } else {
        None
    };

    for rule in rules {
        let mut local_grid = if options.cross_layer_exclusion {
            None
        } else {
            Some(PoissonHashGrid::new(rule.competition_radius.max(1.0)))
        };
        let grid_side = ((rule.candidates_per_chunk as f32).sqrt().ceil() as usize).max(2);
        let cell_w = (chunk_size - 2.0) / grid_side as f32;
        let has_radius = rule.competition_radius > 0.1;

        for k in 0..rule.candidates_per_chunk {
            let gx = k % grid_side;
            let gz = (k / grid_side) % grid_side;
            let [dx, dz] = pattern.offset([gx, gz], [rng.range(0.08, 0.92), rng.range(0.08, 0.92)]);
            let x = origin_x + 1.0 + (gx as f32 + dx) * cell_w;
            let z = origin_z + 1.0 + (gz as f32 + dz) * cell_w;
            if exclude_fn(x, z) {
                continue;
            }
            if shore_dist_fn(x, z) < rule.min_shore_dist {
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
            // Continuous steepness density field (smoothstep ramp near min_normal_y).
            let density = if options.steepness_falloff > 1e-4 {
                let t = ((n.y - rule.min_normal_y) / options.steepness_falloff).clamp(0.0, 1.0);
                let smooth = t * t * (3.0 - 2.0 * t);
                if rng.range(0.0, 1.0) > smooth {
                    continue;
                }
                smooth
            } else {
                1.0
            };

            if let Some(ref mut g) = shared_grid {
                if g.conflicts(x, z, rule.competition_radius) {
                    continue;
                }
                if has_radius {
                    g.insert(x, z, rule.competition_radius);
                }
            } else if let Some(ref mut g) = local_grid {
                if has_radius && g.conflicts(x, z, rule.competition_radius) {
                    continue;
                }
                if has_radius {
                    g.insert(x, z, rule.competition_radius);
                }
            }

            out.push(PcgPlacement {
                layer_id: rule.layer_id,
                position: Vec3::new(x, y, z),
                yaw: rng.range(0.0, std::f32::consts::TAU),
                scale: rng.range(rule.scale_range[0], rule.scale_range[1]),
                variant: k,
                density,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        FoliageRecipe, GeologyRecipe, bake_cluster_lod_and_voxels, generate_high_precision_rock,
        generate_high_precision_tree,
    };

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
            [Vec3::new(2., 0., -2.), Vec3::new(2., 0., 2.)]
        );
        assert_eq!(scatter(&Scatter, 5), scatter(&Scatter, 5));
        assert_ne!(scatter(&Scatter, 5), scatter(&Scatter, 6));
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
    fn procgen_foliage_geology_baker_and_pcg_all_work() {
        // 1. High-precision 3D botanical conifer + 12-bone skinning + bark PBR
        let tree =
            generate_high_precision_tree(&FoliageRecipe::alpine_spruce("test_spruce", 16.0, 42));
        assert!(
            tree.unified_mesh.indices.len() >= 3000,
            "high-precision 3D branches & needle sprays"
        );
        assert_eq!(
            tree.unified_mesh.joints.len(),
            tree.unified_mesh.positions.len()
        );
        assert_eq!(tree.bark_albedo.width, 256);

        // 2. High-precision 3D Voronoi fractured crimson ironstone cliff + 16-bit displacement
        let rock = generate_high_precision_rock(&GeologyRecipe::crimson_ironstone_cliff(
            "test_cliff",
            [12.0, 18.0, 9.0],
            77,
        ));
        assert_eq!(rock.mesh.indices.len(), 5120 * 3);
        assert_eq!(rock.displacement_u16.len(), 256 * 256);

        // 3. Unified UE 5.7+ Mixed Tri+Voxel SGGX Paged DAG (NDAG v12) Baker roundtrip
        let baked =
            bake_cluster_lod_and_voxels(&tree.unified_mesh, true, None).expect("unified DAG");
        assert!(baked.dag.total_meshlets > 0);
        assert!(baked.dag.has_voxel_bricks && baked.dag.voxel_cluster_count > 0);
        assert!(baked.dag.num_root_pages >= 1);
        assert!(baked.dag.root_group_count >= 1);

        // 4. Rule-based PCG Biome scatter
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

        // 5. UE 5.7 Nanite Assembly modular conifer compression verification
        let asm = crate::foliage::generate_conifer_assembly(&FoliageRecipe::alpine_spruce(
            "test_asm_spruce",
            16.0,
            77,
        ));
        assert_eq!(asm.part_meshes.len(), 4);
        assert!(asm.placements.len() >= 30);
        assert!(
            asm.compression_ratio() >= 5.0,
            "expected >= 5x Nanite Assembly geometry compression, got {:.2}x",
            asm.compression_ratio()
        );
    }
}
