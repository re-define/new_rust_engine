//! Live `engine-procgen` integration for Kovir · Valdrest Fjord:
//! - Generates procedural Voronoi-fractured basalt outcrops & fjord boulders (`generate_high_precision_rock`)
//!   with baked PBR Albedo/Normal/ORM maps.
//! - Generates a modular UE 5.7-style Nanite Assembly Nordic spruce (`generate_conifer_assembly`)
//!   activating GPU Zero-Flatten Assemblies (`NaniteAssemblyAsset`).
//! - Mounts a multi-tier `HiGenConfig` via `HiGenRuntime` streaming zero-entity `FastGeoPage`
//!   visual instances and surrogate static `FastGeoCollider`s flush onto the real Kovir terrain.

use super::{Group, Manifest, Pose, actors, library, yup};
use anyhow::{Context, Result};
use engine_assets::{
    AssetRegistry, MaterialAsset, MaterialFlags, MeshAsset, MeshFlags, NaniteAssemblyAsset,
    NaniteAssemblyPart, ShadingModel,
};
use engine_core::{AssetHandle, AssetId, EntityTags as T};
use engine_procgen::{
    BiomeEvaluationOptions, BiomeLayerRule, FoliageRecipe, GeologyRecipe, HiGenConfig, HiGenTier,
    RockKind, generate_conifer_assembly, generate_high_precision_rock,
};
use engine_runtime::{HiGenAssetSpec, HiGenRuntime, HiGenSurface, scene::SceneBuilder};
use engine_world::FastGeoShape;
use glam::{Vec2, Vec3};
use std::{collections::HashMap, sync::Arc};

const LAYER_BASALT_CRAG: u32 = 10;
const LAYER_FJORD_BOULDER: u32 = 11;
const LAYER_SPRUCE_ASSEMBLY: u32 = 12;

struct KovirTerrainSurface {
    min_x: f32,
    min_z: f32,
    inv_cell: f32,
    nx: usize,
    nz: usize,
    heights: Vec<f32>,
    normals: Vec<Vec3>,
    valid: Vec<bool>,
    path_segments: Vec<(Vec2, Vec2, f32)>,
    building_discs: Vec<(Vec2, f32)>,
}

impl KovirTerrainSurface {
    fn from_scene(
        doc: &Manifest,
        library: &library::Library,
        assets: &AssetRegistry,
        rides: &[actors::Ride],
        walks: &[actors::WalkRoute],
    ) -> Self {
        let mut terrain_placements: Vec<(AssetId, Pose)> = Vec::new();
        let mut building_discs: Vec<(Vec2, f32)> = Vec::new();
        collect_placements(
            doc,
            library,
            &doc.world,
            Pose::IDENTITY,
            0,
            &mut terrain_placements,
            &mut building_discs,
        );

        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_z = f32::INFINITY;
        let mut max_z = f32::NEG_INFINITY;
        let mut samples: Vec<(Vec3, Vec3)> = Vec::new();

        for &(mesh_id, pose) in &terrain_placements {
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(mesh_id)) else {
                continue;
            };
            let has_normals = mesh.normals.len() == mesh.positions.len();
            for (i, &p) in mesh.positions.iter().enumerate() {
                let lp = Vec3::from_array(p) * pose.scale;
                let wp = pose.position.as_vec3() + pose.rotation * lp;
                let wn = if has_normals {
                    (pose.rotation * Vec3::from_array(mesh.normals[i])).normalize_or(Vec3::Y)
                } else {
                    Vec3::Y
                };
                min_x = min_x.min(wp.x);
                max_x = max_x.max(wp.x);
                min_z = min_z.min(wp.z);
                max_z = max_z.max(wp.z);
                samples.push((wp, wn));
            }
        }

        let cell_size = 2.0f32;
        if !min_x.is_finite() || samples.is_empty() {
            return Self {
                min_x: 0.0,
                min_z: 0.0,
                inv_cell: 1.0 / cell_size,
                nx: 1,
                nz: 1,
                heights: vec![0.0],
                normals: vec![Vec3::Y],
                valid: vec![false],
                path_segments: Vec::new(),
                building_discs,
            };
        }

        let nx = (((max_x - min_x) / cell_size).ceil() as usize + 2).clamp(2, 512);
        let nz = (((max_z - min_z) / cell_size).ceil() as usize + 2).clamp(2, 512);
        let inv_cell = 1.0 / cell_size;
        let count = nx * nz;
        let mut sum_h = vec![0.0f32; count];
        let mut sum_n = vec![Vec3::ZERO; count];
        let mut hits = vec![0u32; count];

        for (wp, wn) in samples {
            let ix =
                (((wp.x - min_x) * inv_cell).round() as isize).clamp(0, nx as isize - 1) as usize;
            let iz =
                (((wp.z - min_z) * inv_cell).round() as isize).clamp(0, nz as isize - 1) as usize;
            let idx = iz * nx + ix;
            sum_h[idx] += wp.y;
            sum_n[idx] += wn;
            hits[idx] += 1;
        }

        let mut heights = vec![0.0f32; count];
        let mut normals = vec![Vec3::Y; count];
        let mut valid = vec![false; count];
        for i in 0..count {
            if hits[i] > 0 {
                heights[i] = sum_h[i] / hits[i] as f32;
                normals[i] = sum_n[i].normalize_or(Vec3::Y);
                valid[i] = true;
            }
        }

        // Fill tiny gaps between vertex grid samples from immediate 4-neighbors.
        for _ in 0..2 {
            let prev_v = valid.clone();
            let prev_h = heights.clone();
            let prev_n = normals.clone();
            for z in 1..(nz - 1) {
                for x in 1..(nx - 1) {
                    let idx = z * nx + x;
                    if prev_v[idx] {
                        continue;
                    }
                    let mut h_acc = 0.0;
                    let mut n_acc = Vec3::ZERO;
                    let mut c = 0u32;
                    for n_idx in [idx - 1, idx + 1, idx - nx, idx + nx] {
                        if prev_v[n_idx] {
                            h_acc += prev_h[n_idx];
                            n_acc += prev_n[n_idx];
                            c += 1;
                        }
                    }
                    if c > 0 {
                        heights[idx] = h_acc / c as f32;
                        normals[idx] = n_acc.normalize_or(Vec3::Y);
                        valid[idx] = true;
                    }
                }
            }
        }

        let mut path_segments = Vec::new();
        for ride in rides {
            let pts: Vec<Vec2> = ride
                .points
                .iter()
                .map(|&p| {
                    let v = yup(p);
                    Vec2::new(v.x, v.z)
                })
                .collect();
            for seg in pts.windows(2) {
                path_segments.push((seg[0], seg[1], 6.5));
            }
        }
        for walk in walks {
            let a = yup(walk.a);
            let b = yup(walk.b);
            path_segments.push((Vec2::new(a.x, a.z), Vec2::new(b.x, b.z), 4.5));
        }

        Self {
            min_x,
            min_z,
            inv_cell,
            nx,
            nz,
            heights,
            normals,
            valid,
            path_segments,
            building_discs,
        }
    }

    fn sample_cell(&self, x: f32, z: f32) -> Option<(f32, Vec3)> {
        let fx = (x - self.min_x) * self.inv_cell;
        let fz = (z - self.min_z) * self.inv_cell;
        if fx < 0.0 || fz < 0.0 || fx >= (self.nx - 1) as f32 || fz >= (self.nz - 1) as f32 {
            return None;
        }
        let x0 = fx.floor() as usize;
        let z0 = fz.floor() as usize;
        let tx = fx - x0 as f32;
        let tz = fz - z0 as f32;
        let i00 = z0 * self.nx + x0;
        let i10 = i00 + 1;
        let i01 = i00 + self.nx;
        let i11 = i01 + 1;
        if !(self.valid[i00] && self.valid[i10] && self.valid[i01] && self.valid[i11]) {
            return None;
        }
        let h0 = self.heights[i00] + (self.heights[i10] - self.heights[i00]) * tx;
        let h1 = self.heights[i01] + (self.heights[i11] - self.heights[i01]) * tx;
        let h = h0 + (h1 - h0) * tz;

        let n0 = self.normals[i00].lerp(self.normals[i10], tx);
        let n1 = self.normals[i01].lerp(self.normals[i11], tx);
        let n = n0.lerp(n1, tz).normalize_or(Vec3::Y);
        Some((h, n))
    }
}

impl HiGenSurface for KovirTerrainSurface {
    fn height(&self, x: f32, z: f32) -> f32 {
        self.sample_cell(x, z).map_or(-100.0, |(h, _)| h)
    }

    fn normal(&self, x: f32, z: f32) -> Vec3 {
        self.sample_cell(x, z).map_or(Vec3::Y, |(_, n)| n)
    }

    fn shore_distance(&self, x: f32, z: f32) -> f32 {
        // Approximate signed height margin above fjord waterline (y ~ 0.0).
        (self.height(x, z) - 0.85) * 4.0
    }

    fn is_excluded(&self, x: f32, z: f32) -> bool {
        let Some((h, _)) = self.sample_cell(x, z) else {
            return true;
        };
        if h < 1.35 {
            return true;
        }
        // Keep Valdrest market plaza, forge, harbor quays, and Act 1 camera corridor pristine.
        if (-26.0..=24.0).contains(&x) && (-24.0..=28.0).contains(&z) {
            return true;
        }
        if (-2.0..=15.0).contains(&x) && (-68.0..=-40.0).contains(&z) {
            return true;
        }
        let p = Vec2::new(x, z);
        for &(a, b, r) in &self.path_segments {
            if dist_point_segment_sq(p, a, b) < r * r {
                return true;
            }
        }
        for &(center, r) in &self.building_discs {
            if p.distance_squared(center) < r * r {
                return true;
            }
        }
        false
    }
}

fn dist_point_segment_sq(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let denom = ab.length_squared();
    if denom <= 1e-6 {
        return p.distance_squared(a);
    }
    let t = ((p - a).dot(ab) / denom).clamp(0.0, 1.0);
    p.distance_squared(a + ab * t)
}

fn collect_placements(
    source: &Manifest,
    library: &library::Library,
    group: &Group,
    pose: Pose,
    depth: u32,
    terrain: &mut Vec<(AssetId, Pose)>,
    exclusions: &mut Vec<(Vec2, f32)>,
) {
    if depth > 12 {
        return;
    }
    for (key, p, yaw, scale) in &group.parts {
        let Ok(placement) = pose.place(*p, *yaw, *scale) else {
            continue;
        };
        if let Some(sub) = source.assemblies.get(key) {
            collect_placements(
                source,
                library,
                sub,
                placement,
                depth + 1,
                terrain,
                exclusions,
            );
            continue;
        }
        let Some(model) = library.get(key) else {
            continue;
        };
        if key.starts_with("KovirTerrain_") {
            for part in &model.parts {
                terrain.push((part.mesh, placement));
            }
        } else if key.starts_with("Nordic")
            || key.starts_with("Harbor")
            || key.starts_with("Blacksmith")
            || key.starts_with("Market")
            || key.starts_with("StoneQuay")
            || key.starts_with("Timber")
            || key.starts_with("Viking")
        {
            let center = Vec2::new(placement.position.x as f32, placement.position.z as f32);
            let r = (placement.scale.x.max(placement.scale.z) * 5.0).clamp(4.0, 14.0);
            exclusions.push((center, r));
        }
    }
}

fn register_procgen_rock(
    assets: &AssetRegistry,
    recipe: &GeologyRecipe,
    coat_strength: f32,
) -> (AssetId, AssetId, f32) {
    let mut rock = generate_high_precision_rock(recipe);
    let albedo = assets.insert_named(&format!("{}/albedo", recipe.name), rock.albedo_tex);
    let normal = assets.insert_named(&format!("{}/normal", recipe.name), rock.normal_tex);
    let orm = assets.insert_named(&format!("{}/orm", recipe.name), rock.orm_tex);

    let mat = MaterialAsset {
        name: format!("{}_mat", recipe.name),
        shading: ShadingModel::PBR,
        base_color: [1.0, 1.0, 1.0, 1.0],
        metallic: 0.02,
        roughness: 0.86,
        albedo_tex: Some(albedo),
        normal_tex: Some(normal),
        orm_tex: Some(orm),
        flags: MaterialFlags::TOP_COAT,
        coat_strength,
        ..Default::default()
    };
    let mat_handle = assets.insert_named(&format!("{}/material", recipe.name), mat);

    rock.mesh.flags |= MeshFlags::DAG_ELIGIBLE;
    if let Some(authored) = assets.get(mat_handle) {
        rock.mesh.bind_bake_surface(&authored, assets);
    }
    let bounds_radius = rock.mesh.bounds_radius.max(0.5);
    let mesh_handle = assets.insert_named(&format!("{}/mesh", recipe.name), rock.mesh);
    (mesh_handle.id, mat_handle.id, bounds_radius)
}

fn register_procgen_spruce_assembly(
    assets: &AssetRegistry,
    library: &library::Library,
) -> Result<(AssetId, f32)> {
    // Reuse Kovir's authored spruce bark & needle materials if present, falling back to procedural defaults.
    let (bark_mat_id, needle_mat_id) = library
        .get("KovirSpruceMid")
        .map(|m| {
            let first = m.parts.first().map_or(AssetId::INVALID, |p| p.material);
            let last = m.parts.last().map_or(first, |p| p.material);
            (first, last)
        })
        .unwrap_or((AssetId::INVALID, AssetId::INVALID));

    let bark_mat = if bark_mat_id.is_valid() {
        AssetHandle::<MaterialAsset>::new(bark_mat_id)
    } else {
        assets.insert_named(
            "kovir/procgen/spruce_bark_mat",
            MaterialAsset {
                name: "procgen_spruce_bark".into(),
                shading: ShadingModel::PBR,
                base_color: [0.24, 0.18, 0.13, 1.0],
                metallic: 0.0,
                roughness: 0.90,
                ..Default::default()
            },
        )
    };
    let needle_mat = if needle_mat_id.is_valid() {
        AssetHandle::<MaterialAsset>::new(needle_mat_id)
    } else {
        let m = MaterialAsset {
            name: "procgen_spruce_needle".into(),
            shading: ShadingModel::FOLIAGE,
            base_color: [0.14, 0.28, 0.15, 1.0],
            metallic: 0.0,
            roughness: 0.78,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::TOP_COAT,
            coat_strength: 0.55,
            ..Default::default()
        };
        assets.insert_named("kovir/procgen/spruce_needle_mat", m)
    };

    let mut recipe =
        FoliageRecipe::alpine_spruce("kovir/procgen/spruce_asm", 6.2, 0x4B4F_5649_5203);
    recipe.whorl_count = 8;
    recipe.branches_per_whorl = 5;
    recipe.shoots_per_branch = 4;
    let generated = generate_conifer_assembly(&recipe);

    let mut parts = Vec::with_capacity(generated.part_meshes.len());
    for (idx, mut part_mesh) in generated.part_meshes.into_iter().enumerate() {
        let is_foliage = idx > 0;
        let mat_handle = if is_foliage { needle_mat } else { bark_mat };
        part_mesh.flags |= MeshFlags::DAG_ELIGIBLE | MeshFlags::ALLOW_VOXEL_FALLBACK;
        let authored = assets
            .get(mat_handle)
            .context("missing spruce assembly material")?;
        part_mesh.bind_bake_surface(&authored, assets);
        let tri_count = (part_mesh.indices.len() / 3) as u32;
        let part_name = part_mesh.name.clone();
        let mesh_handle =
            assets.insert_named(&format!("kovir/procgen/part/{part_name}"), part_mesh);
        parts.push(NaniteAssemblyPart {
            name: part_name,
            mesh: mesh_handle,
            material: mat_handle,
            is_foliage,
            triangle_count: tri_count,
        });
    }

    let bounds_radius = generated.bounds_radius.max(2.5);
    let asm = NaniteAssemblyAsset {
        name: generated.name,
        parts,
        placements: generated.placements,
        bounds_radius,
    };
    let handle = assets.insert_named("kovir/procgen/spruce_assembly", asm);
    Ok((handle.id, bounds_radius))
}

pub(super) fn install(
    builder: &mut SceneBuilder,
    doc: &Manifest,
    library: &library::Library,
) -> Result<()> {
    let assets = builder.assets();
    let surface = Arc::new(KovirTerrainSurface::from_scene(
        doc, library, &assets, &doc.rides, &doc.walks,
    ));

    let crag_recipe = GeologyRecipe {
        name: "kovir/procgen/basalt_crag".into(),
        kind: RockKind::DarkBasaltCrag,
        extents: [1.05, 0.72, 0.95],
        subdivision: 3,
        fracture_cells: 20,
        strata_dip_rad: 0.22,
        strata_strength: 0.30,
        seed: 0x4B4F_5649_5201,
    };
    let (crag_mesh, crag_mat, crag_radius) = register_procgen_rock(&assets, &crag_recipe, 0.65);

    let boulder_recipe =
        GeologyRecipe::granite_boulder("kovir/procgen/fjord_boulder", 0.56, 0x4B4F_5649_5202);
    let (boulder_mesh, boulder_mat, boulder_radius) =
        register_procgen_rock(&assets, &boulder_recipe, 0.55);

    let (spruce_asm, spruce_radius) = register_procgen_spruce_assembly(&assets, library)?;

    let mut catalog = HashMap::new();
    catalog.insert(
        LAYER_BASALT_CRAG,
        HiGenAssetSpec {
            mesh: crag_mesh,
            material: crag_mat,
            assembly: AssetId::INVALID,
            bounds_radius: crag_radius,
            tags: T::VISIBLE | T::CAST_SHADOW | T::CLUSTER_LOD,
            max_draw_distance_m: 220.0,
            collider_shape: Some(FastGeoShape::Sphere {
                radius: crag_radius * 0.78,
            }),
            sink_y: 0.22,
            slope_align: 0.55,
        },
    );
    catalog.insert(
        LAYER_FJORD_BOULDER,
        HiGenAssetSpec {
            mesh: boulder_mesh,
            material: boulder_mat,
            assembly: AssetId::INVALID,
            bounds_radius: boulder_radius,
            tags: T::VISIBLE | T::CAST_SHADOW | T::CLUSTER_LOD,
            max_draw_distance_m: 145.0,
            collider_shape: Some(FastGeoShape::Sphere {
                radius: boulder_radius * 0.80,
            }),
            sink_y: 0.14,
            slope_align: 0.70,
        },
    );
    catalog.insert(
        LAYER_SPRUCE_ASSEMBLY,
        HiGenAssetSpec {
            mesh: AssetId::INVALID,
            material: AssetId::INVALID,
            assembly: spruce_asm,
            bounds_radius: spruce_radius,
            tags: T::VISIBLE
                | T::CAST_SHADOW
                | T::CLUSTER_LOD
                | T::WIND_ANIMATED
                | T::VOXEL_FOLIAGE,
            max_draw_distance_m: 260.0,
            collider_shape: Some(FastGeoShape::CapsuleY {
                half_height: 2.2,
                radius: 0.28,
            }),
            sink_y: 0.18,
            slope_align: 0.08,
        },
    );

    let config = HiGenConfig {
        world_seed: 0x4B4F_5649_5200,
        direction_weight: 0.60,
        max_budget_ms: 2.0,
        tiers: vec![
            // Tier 0: 128m World Partition-aligned fjord basalt outcrops & modular Nanite Assembly alpine spruces
            HiGenTier {
                grid_size_m: 128.0,
                generation_radius_m: 192.0,
                cleanup_radius_m: 240.0,
                max_cells_per_frame: 4,
                rules: vec![
                    BiomeLayerRule {
                        layer_id: LAYER_SPRUCE_ASSEMBLY,
                        min_altitude: 3.0,
                        max_altitude: 38.0,
                        min_normal_y: 0.72,
                        max_normal_y: 1.0,
                        min_shore_dist: 4.0,
                        competition_radius: 13.0,
                        scale_range: [0.78, 1.18],
                        candidates_per_chunk: 56,
                    },
                    BiomeLayerRule {
                        layer_id: LAYER_BASALT_CRAG,
                        min_altitude: 1.8,
                        max_altitude: 44.0,
                        min_normal_y: 0.56,
                        max_normal_y: 1.0,
                        min_shore_dist: 1.5,
                        competition_radius: 8.5,
                        scale_range: [0.75, 1.35],
                        candidates_per_chunk: 84,
                    },
                ],
                options: BiomeEvaluationOptions {
                    cross_layer_exclusion: true,
                    steepness_falloff: 0.14,
                },
            },
            // Tier 1: 64m power-of-two sub-grid near-field fjord granite scree & mossy boulders
            HiGenTier {
                grid_size_m: 64.0,
                generation_radius_m: 128.0,
                cleanup_radius_m: 168.0,
                max_cells_per_frame: 6,
                rules: vec![BiomeLayerRule {
                    layer_id: LAYER_FJORD_BOULDER,
                    min_altitude: 1.5,
                    max_altitude: 34.0,
                    min_normal_y: 0.62,
                    max_normal_y: 1.0,
                    min_shore_dist: 1.0,
                    competition_radius: 6.0,
                    scale_range: [0.65, 1.25],
                    candidates_per_chunk: 44,
                }],
                options: BiomeEvaluationOptions {
                    cross_layer_exclusion: false,
                    steepness_falloff: 0.12,
                },
            },
        ],
    };

    builder.install_higen(HiGenRuntime::new(config, surface, catalog));
    Ok(())
}
