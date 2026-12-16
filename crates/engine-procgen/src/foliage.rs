//! High-Precision 3D Botanical Tree & Conifer Assembly Generator (`procgen-foliage`).
//! Inspired by UE 5.6/5.7 Procedural Vegetation Editor (PVE) + Nanite Assemblies + Nanite Skinning:
//! - Generates true 3D curved fluted trunks with flared roots, golden-angle phyllotaxis primary whorl
//!   boughs, secondary lateral shoots, and dense V-folded 3D needle/frond assemblies (ZERO alpha cards!)
//! - Encodes 3D volumetric crown AO in `uv.x` and bark/needle/snow material class in `uv.y`
//! - Automatically binds our 12-bone hierarchical wind skeleton (`skin_foliage_mesh`) — ZERO WPO!
//! - Also synthesizes procedural seamless bark PBR textures (`Albedo`, `NormalGL`, `ORM`).

use engine_assets::{AssemblyPartPlacement, MeshAsset, TextureAsset, skin_foliage_mesh};
use glam::{Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::f32::consts::TAU;

const GOLDEN_ANGLE: f32 = 2.399_963_1; // ~137.508° natural botanical phyllotaxis

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TreeSpecies {
    AlpineSpruce,
    ScotsPine,
    SubalpineFir,
    NordicBirch,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FoliageRecipe {
    pub name: String,
    pub species: TreeSpecies,
    pub height_m: f32,
    pub crown_radius_m: f32,
    pub trunk_radius_m: f32,
    /// Number of primary branch whorls ascending the trunk (higher = denser high-precision geometry).
    pub whorl_count: usize,
    /// Branches per whorl (typically 4–7).
    pub branches_per_whorl: usize,
    /// Secondary lateral shoots + 3D needle frond sprays along each primary bough.
    pub shoots_per_branch: usize,
    /// Gravity droop factor on lower boughs (`0.0` stiff upright, `0.6` heavy snowy Nordic spruce droop).
    pub droop: f32,
    /// Alpine snow dusting on sky-exposed upper boughs (`0.0..1.0`).
    pub snow_dusting: f32,
    /// Deterministic PRNG seed.
    pub seed: u64,
}

impl FoliageRecipe {
    pub fn alpine_spruce(name: impl Into<String>, height_m: f32, seed: u64) -> Self {
        Self {
            name: name.into(),
            species: TreeSpecies::AlpineSpruce,
            height_m,
            crown_radius_m: height_m * 0.27,
            trunk_radius_m: (height_m * 0.025).clamp(0.18, 0.58),
            whorl_count: 14,
            branches_per_whorl: 6,
            shoots_per_branch: 5,
            droop: 0.42,
            snow_dusting: 0.28,
            seed,
        }
    }

    pub fn scots_pine(name: impl Into<String>, height_m: f32, seed: u64) -> Self {
        Self {
            name: name.into(),
            species: TreeSpecies::ScotsPine,
            height_m,
            crown_radius_m: height_m * 0.34,
            trunk_radius_m: (height_m * 0.028).clamp(0.20, 0.62),
            whorl_count: 10,
            branches_per_whorl: 5,
            shoots_per_branch: 6,
            droop: 0.16,
            snow_dusting: 0.18,
            seed,
        }
    }

    pub fn subalpine_fir(name: impl Into<String>, height_m: f32, seed: u64) -> Self {
        Self {
            name: name.into(),
            species: TreeSpecies::SubalpineFir,
            height_m,
            crown_radius_m: height_m * 0.21,
            trunk_radius_m: (height_m * 0.022).clamp(0.16, 0.48),
            whorl_count: 18,
            branches_per_whorl: 5,
            shoots_per_branch: 4,
            droop: 0.52,
            snow_dusting: 0.45,
            seed,
        }
    }
}

pub struct GeneratedFoliageAsset {
    /// Unified single-draw 12-bone skeletal mesh (trunk + branches + 3D needle fronds + baked volumetric AO/snow);
    /// distant `ProxyOnly` chunks directly render its Unified DAG Root SGGX Voxel Clusters (zero legacy cube proxies!).
    pub unified_mesh: MeshAsset,
    /// Separated wood mesh (trunk + primary/secondary boughs) for multi-material rendering.
    pub wood_mesh: MeshAsset,
    /// Separated 3D needle/foliage assembly mesh (ZERO alpha cards!).
    pub canopy_mesh: MeshAsset,
    /// Procedural seamless bark Albedo / NormalGL / ORM textures.
    pub bark_albedo: TextureAsset,
    pub bark_normal: TextureAsset,
    pub bark_orm: TextureAsset,
}

/// UE 5.7-style **Nanite Assembly** generated from a `FoliageRecipe`:
/// stores 1 unique trunk + 3 reusable 3D branch/needle parts + dozens of golden-angle placements
/// (`8×–12×` unique geometry/DAG VRAM compression vs monolithic tree meshes!).
pub struct GeneratedFoliageAssembly {
    pub name: String,
    /// `[0] = Trunk`, `[1] = Lower Bough`, `[2] = Mid Bough`, `[3] = Upper Crown Bough`.
    pub part_meshes: Vec<MeshAsset>,
    pub placements: Vec<AssemblyPartPlacement>,
    pub bounds_radius: f32,
}

impl GeneratedFoliageAssembly {
    pub fn unique_triangles(&self) -> u32 {
        self.part_meshes
            .iter()
            .map(|m| (m.indices.len() / 3) as u32)
            .sum()
    }

    pub fn effective_triangles(&self) -> u32 {
        self.placements
            .iter()
            .filter_map(|p| self.part_meshes.get(p.part_index as usize))
            .map(|m| (m.indices.len() / 3) as u32)
            .sum()
    }

    pub fn compression_ratio(&self) -> f32 {
        self.effective_triangles() as f32 / self.unique_triangles().max(1) as f32
    }
}

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }
    fn next_f32(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 40) as u32) as f32 / ((1u32 << 24) as f32)
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

struct MeshAcc {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

impl MeshAcc {
    fn with_capacity(v: usize, i: usize) -> Self {
        Self {
            positions: Vec::with_capacity(v),
            normals: Vec::with_capacity(v),
            uvs: Vec::with_capacity(v),
            indices: Vec::with_capacity(i),
        }
    }

    fn push_tri(
        &mut self,
        a: Vec3,
        b: Vec3,
        c: Vec3,
        uv_a: [f32; 2],
        uv_b: [f32; 2],
        uv_c: [f32; 2],
    ) {
        let n = (b - a).cross(c - a).normalize_or_zero();
        let n = if n.length_squared() < 1e-6 {
            Vec3::Y
        } else {
            n
        };
        let base = self.positions.len() as u32;
        self.positions
            .extend_from_slice(&[a.to_array(), b.to_array(), c.to_array()]);
        self.normals.extend_from_slice(&[n.to_array(); 3]);
        self.uvs.extend_from_slice(&[uv_a, uv_b, uv_c]);
        self.indices.extend_from_slice(&[base, base + 1, base + 2]);
    }

    /// Extrude a smooth curved tapered tubular branch segment along a list of `(center, radius, tangent)` rings.
    fn push_tube(
        &mut self,
        rings: &[(Vec3, f32, Vec3)],
        sides: usize,
        height_ref: f32,
        flute_amp: f32,
    ) {
        if rings.len() < 2 {
            return;
        }
        let base_start = self.positions.len() as u32;
        for (ri, &(center, radius, tang)) in rings.iter().enumerate() {
            let t = tang.normalize_or_zero();
            let up = if t.y.abs() > 0.92 { Vec3::X } else { Vec3::Y };
            let right = t.cross(up).normalize_or_zero();
            let fwd = right.cross(t).normalize_or_zero();
            let yn = (center.y / height_ref.max(1.0)).clamp(0.0, 1.0);
            let root_flare = if ri == 0 {
                1.48
            } else if ri == 1 {
                1.15
            } else {
                1.0
            };
            for s in 0..sides {
                let a = (s as f32 / sides as f32) * TAU;
                let flute = 1.0 + flute_amp * (a * 5.0 + ri as f32 * 0.4).sin() * (1.0 - yn);
                let dir = right * a.cos() + fwd * a.sin();
                let pos = center + dir * (radius * root_flare * flute);
                let ao = (0.38 + 0.42 * yn).clamp(0.28, 0.95);
                self.positions.push(pos.to_array());
                self.normals.push(dir.normalize_or_zero().to_array());
                self.uvs.push([ao, 0.0]); // uv.y = 0.0 => bark
            }
        }
        let stride = sides as u32;
        for ri in 0..(rings.len() - 1) {
            let r0 = base_start + ri as u32 * stride;
            let r1 = base_start + (ri as u32 + 1) * stride;
            for s in 0..sides as u32 {
                let ns = (s + 1) % stride;
                self.indices.extend_from_slice(&[
                    r0 + s,
                    r0 + ns,
                    r1 + ns,
                    r0 + s,
                    r1 + ns,
                    r1 + s,
                ]);
            }
        }
    }

    /// Instance one true-3D V-folded conifer needle spray (6 volumetric triangles forming a crossed 3D
    /// bottlebrush frond — ZERO alpha cards, crisp silhouette from every viewing angle!).
    fn push_needle_frond(
        &mut self,
        origin: Vec3,
        dir: Vec3,
        length: f32,
        width: f32,
        ao: f32,
        snow_cls: f32,
    ) {
        let d = dir.normalize_or_zero();
        let ref_up = if d.y.abs() > 0.9 { Vec3::X } else { Vec3::Y };
        let side = d.cross(ref_up).normalize_or_zero();
        let up = side.cross(d).normalize_or_zero();

        let mid = origin + d * (length * 0.45);
        let tip = origin + d * length;
        let uv_root = [(ao * 0.80).clamp(0.24, 1.0), 0.50];
        let uv_tip = [(ao * 1.08).clamp(0.28, 1.0), snow_cls];

        // 3 radially-angled 3D V-folded needle fins (forms a plush 3D botanical sprig!)
        for fin in 0..3usize {
            let ang = fin as f32 * (TAU / 3.0) + 0.25;
            let lat = (side * ang.cos() + up * ang.sin()) * width;
            let loft = (up * 0.42 + side * (ang.sin() * 0.25)) * (width * 0.65);
            let p_l = mid - lat + loft;
            let p_r = mid + lat + loft;
            let uv_top = if up.y > 0.25 && fin == 0 {
                uv_tip
            } else {
                [(ao * 0.96).clamp(0.24, 1.0), 0.50]
            };
            self.push_tri(origin, p_r, tip, uv_root, uv_top, uv_tip);
            self.push_tri(origin, tip, p_l, uv_root, uv_tip, uv_top);
        }
    }

    fn finish(self, name: &str) -> MeshAsset {
        let mut m = MeshAsset {
            name: name.into(),
            positions: self.positions,
            normals: self.normals,
            uvs: self.uvs,
            joints: Vec::new(),
            weights: Vec::new(),
            indices: self.indices,
            bounds_center: [0.0; 3],
            bounds_radius: 0.0,
            flags: engine_assets::MeshFlags::DAG_ELIGIBLE
                | engine_assets::MeshFlags::ALLOW_VOXEL_FALLBACK
                | engine_assets::MeshFlags::UV_BAKED_VERTEX_ATTRS,
            bake_surface: None,
            plant: None,
        };
        m.compute_bounds();
        m
    }
}

/// Generate a high-precision botanical 3D tree with curved trunk, phyllotaxis primary & secondary
/// boughs, true 3D needle sprays, 4-bone skeletal wind rigging, matching 3D Micro-Voxel proxy, and
/// procedural seamless bark PBR maps (`Albedo`, `NormalGL`, `ORM`).
pub fn generate_high_precision_tree(recipe: &FoliageRecipe) -> GeneratedFoliageAsset {
    let mut rng = Rng::new(recipe.seed);
    let h = recipe.height_m.max(2.0);
    let crown_r = recipe.crown_radius_m.max(0.8);
    let trunk_r = recipe.trunk_radius_m.max(0.08);

    let mut wood = MeshAcc::with_capacity(2048, 6144);
    let mut canopy = MeshAcc::with_capacity(6144, 18432);

    // 1. Curved organic fluted trunk (anchored -1.4m below ground so sloped mountain roots NEVER float!)
    let trunk_segs = 14usize;
    let sway_x = rng.range(-0.35, 0.35);
    let sway_z = rng.range(-0.35, 0.35);
    let mut trunk_rings = Vec::with_capacity(trunk_segs + 1);
    for i in 0..=trunk_segs {
        let f = i as f32 / trunk_segs as f32;
        let y = -1.4 + f * (h + 1.4);
        let bend = f * f;
        let cx = sway_x * bend + (f * 4.5).sin() * 0.08 * f;
        let cz = sway_z * bend + (f * 3.8).cos() * 0.08 * f;
        let r = trunk_r * (1.0 - f * 0.90).powf(1.15).max(0.025);
        let tang = Vec3::new(sway_x * 2.0 * f / h, 1.0, sway_z * 2.0 * f / h).normalize();
        trunk_rings.push((Vec3::new(cx, y, cz), r, tang));
    }
    wood.push_tube(&trunk_rings, 9, h, 0.14);

    let sample_trunk_center = |f: f32| -> Vec3 {
        let f = f.clamp(0.0, 1.0);
        let y = f * h;
        let bend = f * f;
        Vec3::new(
            sway_x * bend + (f * 4.5).sin() * 0.08 * f,
            y,
            sway_z * bend + (f * 3.8).cos() * 0.08 * f,
        )
    };

    // 2. Botanical Whorl Branches (Level-1 primary boughs + Level-2 lateral shoots + 3D Needle Assemblies!)
    let start_frac = match recipe.species {
        TreeSpecies::ScotsPine => 0.36,
        TreeSpecies::NordicBirch => 0.28,
        TreeSpecies::SubalpineFir => 0.11,
        TreeSpecies::AlpineSpruce => 0.14,
    };
    let whorls = recipe.whorl_count.clamp(4, 28);
    let mut phi_acc = rng.range(0.0, TAU);

    for wi in 0..whorls {
        let wf = wi as f32 / (whorls - 1).max(1) as f32;
        let trunk_f = start_frac + wf * (0.95 - start_frac);
        let attach = sample_trunk_center(trunk_f);

        // Species crown profile envelope (conical spire for spruce/fir, umbrella dome for Scots pine)
        let profile = match recipe.species {
            TreeSpecies::AlpineSpruce => (1.0 - wf * 0.86).powf(0.85),
            TreeSpecies::SubalpineFir => (1.0 - wf * 0.90).powf(1.10),
            TreeSpecies::ScotsPine => {
                (0.45 + 0.55 * (wf * std::f32::consts::PI).sin()) * (1.0 - wf * 0.42)
            }
            TreeSpecies::NordicBirch => 0.35 + 0.75 * (wf * std::f32::consts::PI).sin(),
        };
        let b_count = ((recipe.branches_per_whorl as f32) * (1.0 - wf * 0.42))
            .round()
            .max(3.0) as usize;
        phi_acc += GOLDEN_ANGLE;

        for bi in 0..b_count {
            let az = phi_acc + (bi as f32 / b_count as f32) * TAU + rng.range(-0.22, 0.22);
            let b_len = crown_r * profile * rng.range(0.84, 1.16);
            if b_len < 0.35 {
                continue;
            }
            let horiz = Vec3::new(az.cos(), 0.0, az.sin());
            let droop_y = -recipe.droop * (1.0 - wf * 0.72) + wf * 0.28;
            let b_rad0 = (trunk_r * 0.28 * profile).clamp(0.028, 0.16);

            // Curved 4-ring primary bough (droops outward then curls gently upward at tip toward sunlight!)
            let mut b_rings = Vec::with_capacity(4);
            for si in 0..4usize {
                let sf = si as f32 / 3.0;
                let curve_y = droop_y * sf + 0.22 * sf * sf;
                let p = attach + horiz * (b_len * sf) + Vec3::Y * (b_len * curve_y);
                let tang = (horiz + Vec3::Y * (droop_y + 0.44 * sf)).normalize();
                let r = b_rad0 * (1.0 - sf * 0.78);
                b_rings.push((p, r, tang));
            }
            wood.push_tube(&b_rings, 5, h, 0.0);

            // Secondary lateral shoots + true 3D V-folded needle frond clusters along the primary bough!
            let shoots = ((recipe.shoots_per_branch as f32) * (0.55 + 0.45 * profile))
                .round()
                .max(2.0) as usize;
            let lateral = Vec3::new(-az.sin(), 0.0, az.cos());
            for sh in 0..shoots {
                let sf = 0.28 + (sh as f32 / shoots.max(1) as f32) * 0.72;
                let idx_f = sf * 3.0;
                let i0 = (idx_f.floor() as usize).min(2);
                let frac = idx_f - i0 as f32;
                let b_pt = b_rings[i0].0.lerp(b_rings[i0 + 1].0, frac);
                let b_tan = b_rings[i0].2.lerp(b_rings[i0 + 1].2, frac).normalize();

                // Volumetric AO: interior trunk joints shaded (~0.32), upper sunlit tips bright (~0.98)!
                let ao = (0.30 + 0.36 * trunk_f + 0.34 * sf).clamp(0.26, 1.0);
                let snow_cls = if recipe.snow_dusting > 0.02 && trunk_f > 0.35 {
                    let s_amt = recipe.snow_dusting
                        * ((trunk_f - 0.25) / 0.75).clamp(0.0, 1.0)
                        * (0.4 + 0.6 * sf);
                    0.50 + s_amt * 0.48
                } else {
                    0.50
                };

                let frond_len = (b_len * 0.34 * (1.12 - sf * 0.35)).clamp(0.45, 2.2);
                let frond_w = (frond_len * 0.38).clamp(0.18, 0.85);
                for side_sign in [-1.0f32, 1.0] {
                    let f_dir = (b_tan * 0.72
                        + lateral * (side_sign * 0.62)
                        + Vec3::Y * rng.range(-0.18, 0.28))
                    .normalize();
                    canopy.push_needle_frond(b_pt, f_dir, frond_len, frond_w, ao, snow_cls);
                }
            }
            // Terminal crown tip needle spray at end of primary bough
            let tip_pt = b_rings[3].0;
            let tip_dir = (b_rings[3].2 + Vec3::Y * 0.18).normalize();
            let tip_ao = (0.52 + 0.46 * trunk_f).clamp(0.35, 1.0);
            let tip_snow = 0.50 + recipe.snow_dusting * trunk_f * 0.48;
            canopy.push_needle_frond(
                tip_pt,
                tip_dir,
                (b_len * 0.32).clamp(0.45, 1.8),
                (b_len * 0.14).clamp(0.20, 0.72),
                tip_ao,
                tip_snow,
            );
        }
    }

    // 3. Pointed Alpine Leader Spire at very apex of tree
    let apex = sample_trunk_center(0.96);
    for k in 0..4usize {
        let a = k as f32 * (TAU * 0.25) + 0.3;
        let dir = Vec3::new(a.cos() * 0.24, 1.0, a.sin() * 0.24).normalize();
        canopy.push_needle_frond(
            apex,
            dir,
            (h * 0.11).clamp(0.6, 2.2),
            (h * 0.038).clamp(0.22, 0.75),
            0.96,
            0.50 + recipe.snow_dusting * 0.48,
        );
    }

    // Merge wood + canopy into unified single-mesh skeletal asset while keeping separated meshes too!
    let mut unified = MeshAcc::with_capacity(
        wood.positions.len() + canopy.positions.len(),
        wood.indices.len() + canopy.indices.len(),
    );
    unified.positions.extend_from_slice(&wood.positions);
    unified.normals.extend_from_slice(&wood.normals);
    unified.uvs.extend_from_slice(&wood.uvs);
    unified.indices.extend_from_slice(&wood.indices);
    let c_off = unified.positions.len() as u32;
    unified.positions.extend_from_slice(&canopy.positions);
    unified.normals.extend_from_slice(&canopy.normals);
    unified.uvs.extend_from_slice(&canopy.uvs);
    unified
        .indices
        .extend(canopy.indices.iter().map(|&i| i + c_off));

    let mut wood_mesh = wood.finish(&format!("{}_wood", recipe.name));
    let mut canopy_mesh = canopy.finish(&format!("{}_canopy", recipe.name));
    let mut unified_mesh = unified.finish(&recipe.name);
    skin_foliage_mesh(&mut unified_mesh);
    skin_foliage_mesh(&mut wood_mesh);
    skin_foliage_mesh(&mut canopy_mesh);

    let (bark_albedo, bark_normal, bark_orm) =
        generate_bark_pbr_textures(&recipe.name, 256, recipe.seed);

    GeneratedFoliageAsset {
        unified_mesh,
        wood_mesh,
        canopy_mesh,
        bark_albedo,
        bark_normal,
        bark_orm,
    }
}

/// Synthesize procedural tileable furrowed conifer bark PBR textures (`Albedo`, `NormalGL`, `ORM`).
pub fn generate_bark_pbr_textures(
    prefix: &str,
    size: u32,
    seed: u64,
) -> (TextureAsset, TextureAsset, TextureAsset) {
    let s = size.clamp(64, 512) as usize;
    let mut hmap = vec![0.0f32; s * s];
    let phase = (seed % 997) as f32 * 0.13;
    for y in 0..s {
        for x in 0..s {
            let u = x as f32 / s as f32;
            let v = y as f32 / s as f32;
            // Periodic vertical bark ridges + horizontal scale plates
            let ridge1 = ((u * 14.0 * TAU + (v * 3.0 * TAU + phase).sin() * 1.4).sin() * 0.5 + 0.5)
                .powf(0.65);
            let ridge2 = ((u * 29.0 * TAU - (v * 7.0 * TAU).cos() * 0.9).sin() * 0.5 + 0.5) * 0.35;
            let plate = ((v * 18.0 * TAU + (u * 9.0 * TAU).sin()).sin() * 0.5 + 0.5) * 0.25;
            hmap[y * s + x] = (ridge1 * 0.65 + ridge2 + plate * 0.4).clamp(0.0, 1.0);
        }
    }

    let mut alb = vec![0u8; s * s * 4];
    let mut nrm = vec![0u8; s * s * 4];
    let mut orm = vec![0u8; s * s * 4];
    for y in 0..s {
        for x in 0..s {
            let h = hmap[y * s + x];
            let hl = hmap[y * s + (x + s - 1) % s];
            let hr = hmap[y * s + (x + 1) % s];
            let hu = hmap[((y + s - 1) % s) * s + x];
            let hd = hmap[((y + 1) % s) * s + x];
            let n = Vec3::new((hl - hr) * 3.2, (hu - hd) * 3.2, 1.0).normalize();

            let i = (y * s + x) * 4;
            // Dark weathered conifer bark crevices -> warm reddish-brown outer scales (true sRGB)
            alb[i] = engine_assets::linear_to_srgb_u8(0.16 + 0.24 * h);
            alb[i + 1] = engine_assets::linear_to_srgb_u8(0.11 + 0.17 * h);
            alb[i + 2] = engine_assets::linear_to_srgb_u8(0.08 + 0.11 * h);
            alb[i + 3] = 255;

            nrm[i] = ((n.x * 0.5 + 0.5) * 255.0).clamp(0.0, 255.0) as u8;
            nrm[i + 1] = ((n.y * 0.5 + 0.5) * 255.0).clamp(0.0, 255.0) as u8;
            nrm[i + 2] = ((n.z * 0.5 + 0.5) * 255.0).clamp(0.0, 255.0) as u8;
            nrm[i + 3] = 255;

            let ao = (0.45 + 0.55 * h).clamp(0.0, 1.0);
            let rough = (0.94 - 0.14 * h).clamp(0.0, 1.0);
            orm[i] = (ao * 255.0) as u8;
            orm[i + 1] = (rough * 255.0) as u8;
            orm[i + 2] = 0;
            orm[i + 3] = 255;
        }
    }
    (
        TextureAsset {
            name: format!("{prefix}_bark_alb"),
            width: s as u32,
            height: s as u32,
            srgb: true,
            rgba8: alb,
        },
        TextureAsset {
            name: format!("{prefix}_bark_nor"),
            width: s as u32,
            height: s as u32,
            srgb: false,
            rgba8: nrm,
        },
        TextureAsset {
            name: format!("{prefix}_bark_orm"),
            width: s as u32,
            height: s as u32,
            srgb: false,
            rgba8: orm,
        },
    )
}

/// Generate a UE 5.7-style modular **Nanite Assembly** conifer (1 unique trunk + 3 reusable 3D branch
/// cluster parts micro-instanced across 45–65 golden-angle phyllotaxis placements bound to skeletal bones!).
pub fn generate_conifer_assembly(recipe: &FoliageRecipe) -> GeneratedFoliageAssembly {
    let mut rng = Rng::new(recipe.seed ^ 0xA55E_B107);
    let h = recipe.height_m.max(2.0);
    let crown_r = recipe.crown_radius_m.max(0.8);
    let trunk_r = recipe.trunk_radius_m.max(0.08);

    // Part 0: Unique curved fluted trunk + pointed leader spire
    let mut trunk_acc = MeshAcc::with_capacity(512, 1536);
    let trunk_segs = 12usize;
    let mut trunk_rings = Vec::with_capacity(trunk_segs + 1);
    for i in 0..=trunk_segs {
        let f = i as f32 / trunk_segs as f32;
        let y = -1.2 + f * (h + 1.2);
        let r = trunk_r * (1.0 - f * 0.90).powf(1.15).max(0.025);
        trunk_rings.push((Vec3::new(0.0, y, 0.0), r, Vec3::Y));
    }
    trunk_acc.push_tube(&trunk_rings, 8, h, 0.12);
    for k in 0..4usize {
        let a = k as f32 * (TAU * 0.25) + 0.3;
        let dir = Vec3::new(a.cos() * 0.22, 1.0, a.sin() * 0.22).normalize();
        trunk_acc.push_needle_frond(
            Vec3::new(0.0, h * 0.94, 0.0),
            dir,
            (h * 0.12).clamp(0.6, 2.0),
            (h * 0.04).clamp(0.22, 0.7),
            0.94,
            0.50 + recipe.snow_dusting * 0.45,
        );
    }
    let mut trunk_mesh = trunk_acc.finish(&format!("{}_asm_trunk", recipe.name));
    skin_foliage_mesh(&mut trunk_mesh);

    // Parts 1..3: 3 Reusable 3D Branch+Needle Spray Cluster Parts authored along local +X (`len = 1.0`)!
    let mut part_meshes = Vec::with_capacity(4);
    part_meshes.push(trunk_mesh);
    let variants = [
        ("bough_low", -recipe.droop, 0.38f32, 0.50f32, 6usize),
        (
            "bough_mid",
            -recipe.droop * 0.45,
            0.56f32,
            0.50 + recipe.snow_dusting * 0.25,
            5usize,
        ),
        (
            "bough_top",
            0.22f32,
            0.78f32,
            0.50 + recipe.snow_dusting * 0.48,
            4usize,
        ),
    ];
    for (label, droop_y, base_ao, snow_cls, shoots) in variants {
        let mut acc = MeshAcc::with_capacity(512, 1536);
        let mut rings = Vec::with_capacity(4);
        for si in 0..4usize {
            let sf = si as f32 / 3.0;
            let p = Vec3::new(sf, droop_y * sf + 0.18 * sf * sf, 0.0);
            let tang = Vec3::new(1.0, droop_y + 0.36 * sf, 0.0).normalize();
            rings.push((p, 0.042 * (1.0 - sf * 0.75), tang));
        }
        acc.push_tube(&rings, 5, 2.0, 0.0);
        for sh in 0..shoots {
            let sf = 0.22 + (sh as f32 / shoots as f32) * 0.78;
            let idx_f = sf * 3.0;
            let i0 = (idx_f.floor() as usize).min(2);
            let frac = idx_f - i0 as f32;
            let b_pt = rings[i0].0.lerp(rings[i0 + 1].0, frac);
            let b_tan = rings[i0].2.lerp(rings[i0 + 1].2, frac).normalize();
            let ao = (base_ao + 0.32 * sf).clamp(0.28, 1.0);
            let fl = 0.38 * (1.12 - sf * 0.35);
            let fw = fl * 0.42;
            for side in [-1.0f32, 1.0] {
                let dir = (b_tan * 0.70 + Vec3::Z * (side * 0.65) + Vec3::Y * 0.12).normalize();
                acc.push_needle_frond(b_pt, dir, fl, fw, ao, snow_cls);
            }
        }
        acc.push_needle_frond(
            rings[3].0,
            (rings[3].2 + Vec3::Y * 0.16).normalize(),
            0.36,
            0.16,
            (base_ao + 0.22).clamp(0.35, 1.0),
            snow_cls,
        );
        let mut bm = acc.finish(&format!("{}_asm_{label}", recipe.name));
        // Bough base `(x == 0)` stays anchored to bone 0 (identity) so `BoneSocketAttachment` locks
        // it cleanly onto its parent trunk bone `pl.bone_index`, while outer needle tips blend smoothly
        // onto a secondary bough bone for gentle independent tip flutter!
        let max_x = bm
            .positions
            .iter()
            .map(|p| p[0].max(0.0))
            .fold(0.25f32, f32::max);
        bm.joints.reserve(bm.positions.len());
        bm.weights.reserve(bm.positions.len());
        let tip_bone: u16 = match label {
            "bough_low" => 5,
            "bough_mid" => 9,
            _ => 4,
        };
        for &p in &bm.positions {
            let t = (p[0] / max_x).clamp(0.0, 1.0);
            let w_tip = (t * t * 0.45).clamp(0.0, 0.45);
            bm.joints.push([0, tip_bone, 0, 0]);
            bm.weights.push([1.0 - w_tip, w_tip, 0.0, 0.0]);
        }
        part_meshes.push(bm);
    }

    // Place 1 trunk + golden-angle phyllotaxis micro-instances of the 3 shared bough parts!
    let mut placements = Vec::with_capacity(64);
    placements.push(AssemblyPartPlacement {
        part_index: 0,
        local_transform: Mat4::IDENTITY,
        bone_index: 0,
        tint: [1.0; 4],
    });

    let whorls = recipe.whorl_count.clamp(6, 20);
    let mut phi = rng.range(0.0, TAU);
    for wi in 0..whorls {
        let wf = wi as f32 / (whorls - 1).max(1) as f32;
        let trunk_f = 0.15 + wf * 0.80;
        let profile = (1.0 - wf * 0.86).powf(0.88);
        let b_cnt = ((recipe.branches_per_whorl as f32) * (1.0 - wf * 0.40))
            .round()
            .max(3.0) as usize;
        let part_index = if wf < 0.35 {
            1
        } else if wf < 0.72 {
            2
        } else {
            3
        };
        let bone_index = if trunk_f < 0.32 {
            1
        } else if trunk_f < 0.68 {
            2
        } else {
            3
        };
        phi += GOLDEN_ANGLE;
        for bi in 0..b_cnt {
            let az = phi + (bi as f32 / b_cnt as f32) * TAU + rng.range(-0.18, 0.18);
            let scale = (crown_r * profile * rng.range(0.85, 1.15)).max(0.55);
            let rot = Quat::from_rotation_y(-az) * Quat::from_rotation_z(rng.range(-0.08, 0.08));
            let pos = Vec3::new(0.0, trunk_f * h, 0.0);
            placements.push(AssemblyPartPlacement {
                part_index,
                local_transform: Mat4::from_scale_rotation_translation(
                    Vec3::splat(scale),
                    rot,
                    pos,
                ),
                bone_index,
                tint: [1.0; 4],
            });
        }
    }

    GeneratedFoliageAssembly {
        name: recipe.name.clone(),
        part_meshes,
        placements,
        bounds_radius: (h * 0.62).max(crown_r * 1.2),
    }
}
