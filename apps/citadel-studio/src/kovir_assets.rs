//! Procedural Geometry & Analytical Alpine Heightfield for "Kovir Valley & Valdrest Port" (3.2 km × 3.2 km):
//! - Deterministic ridged-multifractal alpine terrain (`kovir_height`), glacial river & coastal fjord bay,
//!   Valdrest snow-dusted river terrace, foreground cliff overlook, and distant peninsula fortress headland
//! - Seamless chunked terrain meshes (`17×17` FullDetail & `9×9` ProxyOnly) with perimeter anti-crack skirts
//! - Sculpted multi-material medieval Nordic timber & stone cottages (stone plinth + weathered planks +
//!   steep slate roofs + warm emissive hearth windows), arched stone river bridge, and HLOD fortress proxies.

use engine_assets::MeshAsset;
use glam::{Vec2, Vec3};
use std::f32::consts::{PI, TAU};

#[inline]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn hash2(ix: i32, iz: i32) -> f32 {
    let mut n = (ix.wrapping_mul(374_761_393))
        .wrapping_add(iz.wrapping_mul(668_265_263))
        .wrapping_add(0x27d4_eb2d);
    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    ((n ^ (n >> 16)) as u32 & 0x00ff_ffff) as f32 / (0x0100_0000 as f32)
}

fn value_noise(x: f32, z: f32) -> f32 {
    let ix = x.floor() as i32;
    let iz = z.floor() as i32;
    let fx = x - ix as f32;
    let fz = z - iz as f32;
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uz = fz * fz * (3.0 - 2.0 * fz);
    let a = hash2(ix, iz);
    let b = hash2(ix + 1, iz);
    let c = hash2(ix, iz + 1);
    let d = hash2(ix + 1, iz + 1);
    (a + (b - a) * ux) + ((c + (d - c) * ux) - (a + (b - a) * ux)) * uz
}

/// Multi-octave FBM in `[0, 1]`.
pub fn fbm2(mut x: f32, mut z: f32, octaves: usize) -> f32 {
    let mut sum = 0.0f32;
    let mut amp = 0.5f32;
    let mut norm = 0.0f32;
    for _ in 0..octaves {
        sum += amp * value_noise(x, z);
        norm += amp;
        let nx = x * 1.64 - z * 1.22 + 19.3;
        let nz = x * 1.22 + z * 1.64 + 37.1;
        x = nx;
        z = nz;
        amp *= 0.5;
    }
    sum / norm.max(1e-4)
}

/// Ridged multifractal noise in `[0, 1]` producing razor-sharp alpine ridges, arêtes & ironstone gullies!
pub fn ridged2(mut x: f32, mut z: f32, octaves: usize) -> f32 {
    let mut sum = 0.0f32;
    let mut amp = 0.54f32;
    let mut weight = 1.0f32;
    let mut norm = 0.0f32;
    for _ in 0..octaves {
        let n = value_noise(x, z);
        let mut r = 1.0 - (2.0 * n - 1.0).abs();
        r = (r * r) * weight;
        weight = (r * 1.85).clamp(0.15, 1.0);
        sum += r * amp;
        norm += amp;
        let nx = x * 1.72 + z * 1.14 + 41.7;
        let nz = -x * 1.14 + z * 1.72 + 13.9;
        x = nx;
        z = nz;
        amp *= 0.48;
    }
    (sum / norm.max(1e-4)).clamp(0.0, 1.0)
}

/// Winding glacial river centerline `x(z)` running from South-East gorge past Valdrest into North-West fjord bay.
pub fn river_center_x(z: f32) -> f32 {
    let bend = -62.0 + 0.34 * z + 52.0 * (z * 0.0042 + 0.45).sin() - 18.0 * (z * 0.0095).cos();
    // Curve further West into the broad coastal fjord bay in the North-West (z < -180)
    let bay_pull = smoothstep(-150.0, -680.0, z) * -280.0;
    bend + bay_pull
}

/// Half-width of the glacial river & coastal fjord bay at world coordinate `z`.
pub fn river_half_width(z: f32) -> f32 {
    let base = 24.0 + 14.0 * smoothstep(380.0, -60.0, z);
    let fjord_flare = smoothstep(-165.0, -620.0, z) * 285.0;
    base + fjord_flare
}

/// Distance to river edge (`< 0` means submerged underwater in river/fjord).
pub fn river_signed_dist(x: f32, z: f32) -> f32 {
    (x - river_center_x(z)).abs() - river_half_width(z)
}

/// True inside Valdrest Medieval Port Village footprint (East snow-dusted riverbank terrace).
pub fn valdrest_town_blend(x: f32, z: f32) -> f32 {
    let rx = river_center_x(z) + river_half_width(z);
    let dx_in = smoothstep(rx + 2.0, rx + 22.0, x) * (1.0 - smoothstep(104.0, 154.0, x));
    let dz_in = smoothstep(-126.0, -86.0, z) * (1.0 - smoothstep(52.0, 102.0, z));
    (dx_in * dz_in).clamp(0.0, 1.0)
}

/// True on the Distant North-West Peninsula Citadel headland (`center ≈ (-455, -490)`).
pub fn peninsula_fort_blend(x: f32, z: f32) -> f32 {
    let d = Vec2::new(x + 455.0, z + 490.0).length();
    1.0 - smoothstep(64.0, 138.0, d)
}

/// Deterministic 3.2 km × 3.2 km Kovir Alpine Fjord heightfield (`y` in meters; water surface is `y = 0.0`).
/// Uses wide organic valley cross-sections & multi-octave ridged alpine spurs so peaks descend naturally
/// into rocky foothills with ZERO unnatural flat vertical walls!
pub fn kovir_height(x: f32, z: f32) -> f32 {
    let r_dist = river_signed_dist(x, z);
    let town_t = valdrest_town_blend(x, z);
    let fort_t = peninsula_fort_blend(x, z);

    // 1. Wide organic canyon valley envelope — rises smoothly away from the river/fjord so cliffs never shear vertically!
    let canyon_open = smoothstep(4.0, 290.0, r_dist.max(0.0));
    let bank_slope = smoothstep(0.0, 220.0, r_dist.max(0.0));
    let valley_hills = (fbm2(x * 0.0026, z * 0.0026, 4) - 0.15).max(0.0) * 58.0 * bank_slope;
    let micro_undul = (fbm2(x * 0.010, z * 0.010, 3) - 0.5) * 6.0 * smoothstep(2.0, 40.0, r_dist);

    // 2. Massive Jagged East / North-East Crimson-Ironstone Massif (prominent right/upper-right of Frame 0!)
    let east_wall = smoothstep(105.0, 460.0, x + 36.0 * (z * 0.0038).sin()) * canyon_open;
    let east_ridge = ridged2(x * 0.0028 + 3.1, z * 0.0028 - 1.4, 5);
    let east_crags = ridged2(x * 0.0082 - 2.0, z * 0.0082 + 4.3, 4);
    let east_peaks = east_wall * (105.0 + 255.0 * east_ridge.powf(1.35) + 96.0 * east_crags);

    // 3. Towering North / Center-Back Dramatic Alpine Sawtooth Peaks behind Valdrest & Fjord Bay!
    let north_wall = smoothstep(-185.0, -760.0, z - 0.18 * x.max(0.0)) * canyon_open;
    let north_ridge = ridged2(x * 0.0023 - 4.7, z * 0.0023 + 2.8, 5);
    let north_crags = ridged2(x * 0.0074 + 1.2, z * 0.0074 - 5.1, 4);
    let north_peaks = north_wall * (120.0 + 280.0 * north_ridge.powf(1.3) + 92.0 * north_crags);

    // 4. West Valley Mountain Ridge (left flank of sweeping conifer valley & fjord)
    let west_wall = smoothstep(-215.0, -720.0, x - 0.14 * z) * canyon_open;
    let west_ridge = ridged2(x * 0.0024 + 6.2, z * 0.0024 + 5.1, 5);
    let west_crags = ridged2(x * 0.0065 - 3.3, z * 0.0065 + 2.1, 3);
    let west_peaks = west_wall * (90.0 + 215.0 * west_ridge.powf(1.35) + 52.0 * west_crags);

    // 5. South Enclosing Basin Ridge (behind the overlook camera so 360° free-fly stays inside alpine basin)
    let south_wall = smoothstep(430.0, 960.0, z) * canyon_open;
    let south_ridge = ridged2(x * 0.0023 - 1.8, z * 0.0023 + 7.3, 4);
    let south_peaks = south_wall * (85.0 + 175.0 * south_ridge);

    // 6. Iconic Foreground South-East Cliff Overlook Spur around (+215, +295) descending cleanly into conifer valley!
    let d_overlook = Vec2::new((x - 222.0) * 0.88, z - 305.0).length();
    let overlook_spur = (1.0 - smoothstep(22.0, 145.0, d_overlook)) * 42.0;

    // Combine base topography
    let mut h = 3.2
        + bank_slope * 28.0
        + valley_hills
        + micro_undul
        + east_peaks.max(north_peaks).max(west_peaks).max(south_peaks)
        + 0.30 * (east_peaks.min(north_peaks))
        + overlook_spur;

    // 7. Smoothly terrace Valdrest Port Village riverbank shelf (y = 3.2..13.0m sloping gently up away from river)
    if town_t > 0.001 {
        let rx_edge = river_center_x(z) + river_half_width(z);
        let terrace_y = 3.2 + ((x - rx_edge).clamp(0.0, 120.0) * 0.082) + 1.0 * (fbm2(x * 0.02, z * 0.02, 2) - 0.5);
        h = h + (terrace_y - h) * town_t;
    }

    // 8. Carve glacial riverbed smoothly below water level (y = 0.0)
    if r_dist < 22.0 {
        let bank_t = smoothstep(-16.0, 22.0, r_dist);
        let bed_y = -7.8 + 1.4 * value_noise(x * 0.03, z * 0.03);
        h = bed_y + (h - bed_y) * bank_t;
    }

    // 9. Raise the Distant North-West Peninsula Citadel Sea-Stack Headland with rugged craggy shores!
    if fort_t > 0.001 {
        let shore_crag = (ridged2(x * 0.022, z * 0.022, 4) - 0.35) * 14.0 * (1.0 - smoothstep(0.52, 0.92, fort_t));
        let fort_y = 22.5 + shore_crag;
        h = h + (fort_y - h) * fort_t;
    }

    h
}

/// Finite-difference outward terrain surface normal at `(x, z)`.
pub fn kovir_normal(x: f32, z: f32) -> Vec3 {
    let eps = 2.0f32;
    let hx = kovir_height(x + eps, z) - kovir_height(x - eps, z);
    let hz = kovir_height(x, z + eps) - kovir_height(x, z - eps);
    Vec3::new(-hx, 2.0 * eps, -hz).normalize()
}

/// Build one `128m × 128m` streamed terrain chunk mesh centered around `(origin_x + size*0.5, 0, origin_z + size*0.5)`
/// in local XZ `[-size*0.5..+size*0.5]` so its entity position always sits at the exact chunk midpoint!
/// Includes a downward perimeter anti-crack skirt so `17×17` FullDetail and `9×9` ProxyOnly chunks NEVER show seams!
pub fn build_kovir_terrain_chunk(
    name: &str,
    origin_x: f32,
    origin_z: f32,
    chunk_size: f32,
    divs: usize,
    skirt_depth: f32,
) -> MeshAsset {
    let side = divs + 1;
    let half = chunk_size * 0.5;
    let vert_cap = side * side + side * 4;
    let mut positions = Vec::with_capacity(vert_cap);
    let mut normals = Vec::with_capacity(vert_cap);
    let mut uvs = Vec::with_capacity(vert_cap);
    let mut indices = Vec::with_capacity(divs * divs * 6 + divs * 4 * 6);

    let step = chunk_size / divs as f32;
    for iz in 0..side {
        for ix in 0..side {
            let lx = ix as f32 * step - half;
            let lz = iz as f32 * step - half;
            let wx = origin_x + half + lx;
            let wz = origin_z + half + lz;
            let wy = kovir_height(wx, wz);
            let n = kovir_normal(wx, wz);
            positions.push([lx, wy, lz]);
            normals.push(n.to_array());
            uvs.push([wx * 0.04, wz * 0.04]);
        }
    }

    for iz in 0..divs {
        for ix in 0..divs {
            let i00 = (iz * side + ix) as u32;
            let i10 = i00 + 1;
            let i01 = i00 + side as u32;
            let i11 = i01 + 1;
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    // Perimeter downward anti-crack skirts on all 4 edges (hides T-junctions between 17×17 & 9×9 LOD rings!)
    if skirt_depth > 0.1 {
        let mut add_skirt_edge = |edge_indices: Vec<u32>, flip: bool| {
            let base = positions.len() as u32;
            for &vi in &edge_indices {
                let mut p = positions[vi as usize];
                p[1] -= skirt_depth;
                positions.push(p);
                normals.push(normals[vi as usize]);
                uvs.push(uvs[vi as usize]);
            }
            for k in 0..(edge_indices.len() - 1) {
                let top0 = edge_indices[k];
                let top1 = edge_indices[k + 1];
                let bot0 = base + k as u32;
                let bot1 = base + k as u32 + 1;
                if flip {
                    indices.extend_from_slice(&[top0, bot0, top1, top1, bot0, bot1]);
                } else {
                    indices.extend_from_slice(&[top0, top1, bot0, top1, bot1, bot0]);
                }
            }
        };
        add_skirt_edge((0..side).map(|ix| ix as u32).collect(), false); // North edge (z=0)
        add_skirt_edge((0..side).map(|ix| ((side - 1) * side + ix) as u32).collect(), true); // South edge (z=size)
        add_skirt_edge((0..side).map(|iz| (iz * side) as u32).collect(), true); // West edge (x=0)
        add_skirt_edge((0..side).map(|iz| (iz * side + side - 1) as u32).collect(), false); // East edge (x=size)
    }

    let mut mesh = MeshAsset {
        name: name.into(),
        positions,
        normals,
        uvs,
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: 0.0,
        flags: engine_assets::MeshFlags::EXPLICIT_SET
            | engine_assets::MeshFlags::TERRAIN_TRADITIONAL,
        clod_streams: None,
        clod_paging: None,
        pages_path: None,
        plant: None,
    };
    mesh.compute_bounds();
    mesh
}

// =============================================================================
// SCULPTED MEDIEVAL NORDIC ARCHITECTURE (Multi-Material PBR Sub-Meshes)
// =============================================================================

struct SimpleMeshBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

impl SimpleMeshBuilder {
    fn new() -> Self {
        Self {
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            indices: Vec::new(),
        }
    }

    fn push_quad(&mut self, p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, uv_scale: f32) {
        let e1 = p1 - p0;
        let e2 = p3 - p0;
        let n = e1.cross(e2).normalize_or_zero();
        let w = e1.length() * uv_scale;
        let h = e2.length() * uv_scale;
        let b = self.positions.len() as u32;
        self.positions.extend_from_slice(&[p0.to_array(), p1.to_array(), p2.to_array(), p3.to_array()]);
        self.normals.extend_from_slice(&[n.to_array(); 4]);
        self.uvs.extend_from_slice(&[[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]]);
        self.indices.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
    }

    fn push_tri(&mut self, p0: Vec3, p1: Vec3, p2: Vec3, uv_scale: f32) {
        let e1 = p1 - p0;
        let e2 = p2 - p0;
        let n = e1.cross(e2).normalize_or_zero();
        let w = e1.length() * uv_scale;
        let h = e2.length() * uv_scale;
        let b = self.positions.len() as u32;
        self.positions.extend_from_slice(&[p0.to_array(), p1.to_array(), p2.to_array()]);
        self.normals.extend_from_slice(&[n.to_array(); 3]);
        self.uvs.extend_from_slice(&[[0.0, 0.0], [w, 0.0], [w * 0.5, h]]);
        self.indices.extend_from_slice(&[b, b + 1, b + 2]);
    }

    fn add_box(&mut self, min: Vec3, max: Vec3, uv_scale: f32) {
        let (x0, y0, z0) = (min.x, min.y, min.z);
        let (x1, y1, z1) = (max.x, max.y, max.z);
        // +Z
        self.push_quad(Vec3::new(x0, y0, z1), Vec3::new(x1, y0, z1), Vec3::new(x1, y1, z1), Vec3::new(x0, y1, z1), uv_scale);
        // -Z
        self.push_quad(Vec3::new(x1, y0, z0), Vec3::new(x0, y0, z0), Vec3::new(x0, y1, z0), Vec3::new(x1, y1, z0), uv_scale);
        // +X
        self.push_quad(Vec3::new(x1, y0, z1), Vec3::new(x1, y0, z0), Vec3::new(x1, y1, z0), Vec3::new(x1, y1, z1), uv_scale);
        // -X
        self.push_quad(Vec3::new(x0, y0, z0), Vec3::new(x0, y0, z1), Vec3::new(x0, y1, z1), Vec3::new(x0, y1, z0), uv_scale);
        // +Y
        self.push_quad(Vec3::new(x0, y1, z1), Vec3::new(x1, y1, z1), Vec3::new(x1, y1, z0), Vec3::new(x0, y1, z0), uv_scale);
        // -Y
        self.push_quad(Vec3::new(x0, y0, z0), Vec3::new(x1, y0, z0), Vec3::new(x1, y0, z1), Vec3::new(x0, y0, z1), uv_scale);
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
            flags: engine_assets::MeshFlags::NONE,
            clod_streams: None,
            clod_paging: None,
            pages_path: None,
            plant: None,
        };
        m.compute_bounds();
        m
    }
}

/// Multi-part Nordic/Medieval timber-framed cottage (4 material layers: Stone + Timber + Slate Roof + Glowing Windows).
pub struct NordicCottageKit {
    pub stone: MeshAsset,
    pub timber: MeshAsset,
    pub roof: MeshAsset,
    pub windows: MeshAsset,
}

pub fn build_nordic_cottage(name: &str, width: f32, depth: f32, wall_h: f32, roof_h: f32) -> NordicCottageKit {
    let mut stone = SimpleMeshBuilder::new();
    let mut timber = SimpleMeshBuilder::new();
    let mut roof = SimpleMeshBuilder::new();
    let mut windows = SimpleMeshBuilder::new();

    let hw = width * 0.5;
    let hd = depth * 0.5;
    let plinth_h = (wall_h * 0.42).max(1.6);

    // 1. Deep Stone Foundation Plinth (extends -3.2m down so buildings NEVER float on sloped terrain!) + Chimney!
    stone.add_box(Vec3::new(-hw - 0.18, -3.2, -hd - 0.18), Vec3::new(hw + 0.18, plinth_h, hd + 0.18), 0.35);
    stone.add_box(
        Vec3::new(hw * 0.38, plinth_h, -hd * 0.45),
        Vec3::new(hw * 0.38 + 1.15, wall_h + roof_h + 1.25, -hd * 0.45 + 1.15),
        0.45,
    );

    // 2. Upper Timber-Framed Story (slightly overhanging medieval jetty!) + Gable Triangles + Corner Posts!
    let oh = 0.24;
    timber.add_box(Vec3::new(-hw - oh, plinth_h, -hd - oh), Vec3::new(hw + oh, wall_h, hd + oh), 0.40);
    // Front & back gable triangles (+Z and -Z)
    let ridge_y = wall_h + roof_h;
    timber.push_tri(
        Vec3::new(-hw - oh, wall_h, hd + oh),
        Vec3::new(hw + oh, wall_h, hd + oh),
        Vec3::new(0.0, ridge_y, hd + oh),
        0.40,
    );
    timber.push_tri(
        Vec3::new(hw + oh, wall_h, -hd - oh),
        Vec3::new(-hw - oh, wall_h, -hd - oh),
        Vec3::new(0.0, ridge_y, -hd - oh),
        0.40,
    );
    // Heavy corner timber beams
    for sx in [-1.0f32, 1.0] {
        for sz in [-1.0f32, 1.0] {
            let cx = sx * (hw + oh + 0.04);
            let cz = sz * (hd + oh + 0.04);
            timber.add_box(
                Vec3::new(cx - 0.16, -0.5, cz - 0.16),
                Vec3::new(cx + 0.16, wall_h + 0.1, cz + 0.16),
                0.5,
            );
        }
    }

    // 3. Steeply Pitched Nordic Slate Roof (overhanging eaves + thick roof fascia + ridge cap!)
    let eave_x = hw + oh + 0.78;
    let eave_z = hd + oh + 0.72;
    let eave_y = wall_h - 0.45;
    let thick = 0.28;
    // Right roof slope (+X)
    let r_b0 = Vec3::new(eave_x, eave_y, eave_z);
    let r_b1 = Vec3::new(eave_x, eave_y, -eave_z);
    let r_t1 = Vec3::new(0.0, ridge_y + 0.22, -eave_z);
    let r_t0 = Vec3::new(0.0, ridge_y + 0.22, eave_z);
    roof.push_quad(r_b0, r_b1, r_t1, r_t0, 0.32);
    roof.push_quad(r_b1 - Vec3::Y * thick, r_b0 - Vec3::Y * thick, r_t0 - Vec3::Y * thick, r_t1 - Vec3::Y * thick, 0.32);
    // Left roof slope (-X)
    let l_b0 = Vec3::new(-eave_x, eave_y, -eave_z);
    let l_b1 = Vec3::new(-eave_x, eave_y, eave_z);
    roof.push_quad(l_b0, l_b1, r_t0, r_t1, 0.32);
    roof.push_quad(l_b1 - Vec3::Y * thick, l_b0 - Vec3::Y * thick, r_t1 - Vec3::Y * thick, r_t0 - Vec3::Y * thick, 0.32);
    // Ridge beam cap
    roof.add_box(Vec3::new(-0.24, ridge_y + 0.05, -eave_z - 0.1), Vec3::new(0.24, ridge_y + 0.45, eave_z + 0.1), 0.5);

    // 4. Warm Hearth-Lit Mullioned Windows strictly flush inside the timber wall bounds!
    let wy0 = plinth_h + 0.55;
    let wy1 = (wy0 + 1.22).min(wall_h - 0.35);
    let n_win = ((depth / 3.6).floor() as i32).clamp(1, 3);
    for wi in 0..n_win {
        let wzc = if n_win == 1 {
            0.0
        } else {
            -hd * 0.54 + (wi as f32 / (n_win - 1) as f32) * (hd * 1.08)
        };
        windows.add_box(
            Vec3::new(hw + oh + 0.01, wy0, wzc - 0.38),
            Vec3::new(hw + oh + 0.07, wy1, wzc + 0.38),
            1.0,
        );
        windows.add_box(
            Vec3::new(-hw - oh - 0.07, wy0, wzc - 0.38),
            Vec3::new(-hw - oh - 0.01, wy1, wzc + 0.38),
            1.0,
        );
    }
    // Front & back gable loft windows
    windows.add_box(
        Vec3::new(-0.48, wall_h + roof_h * 0.24, hd + oh + 0.01),
        Vec3::new(0.48, wall_h + roof_h * 0.52, hd + oh + 0.08),
        1.0,
    );
    windows.add_box(
        Vec3::new(-0.48, wall_h + roof_h * 0.24, -hd - oh - 0.08),
        Vec3::new(0.48, wall_h + roof_h * 0.52, -hd - oh - 0.01),
        1.0,
    );

    NordicCottageKit {
        stone: stone.finish(&format!("{name}_stone")),
        timber: timber.finish(&format!("{name}_timber")),
        roof: roof.finish(&format!("{name}_roof")),
        windows: windows.finish(&format!("{name}_windows")),
    }
}

/// Lightweight single-mesh HLOD Proxy Cottage (for `ProxyOnly` chunks beyond 620m, catching sunlight,
/// far shadows & snow-roof contrast cleanly!).
pub fn build_proxy_cottage_mesh(name: &str, width: f32, depth: f32, wall_h: f32, roof_h: f32) -> MeshAsset {
    let mut b = SimpleMeshBuilder::new();
    let hw = width * 0.5;
    let hd = depth * 0.5;
    b.add_box(Vec3::new(-hw, -2.5, -hd), Vec3::new(hw, wall_h, hd), 0.35);
    let ridge_y = wall_h + roof_h;
    let ex = hw + 0.55;
    let ez = hd + 0.55;
    b.push_quad(Vec3::new(ex, wall_h - 0.2, ez), Vec3::new(ex, wall_h - 0.2, -ez), Vec3::new(0.0, ridge_y, -ez), Vec3::new(0.0, ridge_y, ez), 0.35);
    b.push_quad(Vec3::new(-ex, wall_h - 0.2, -ez), Vec3::new(-ex, wall_h - 0.2, ez), Vec3::new(0.0, ridge_y, ez), Vec3::new(0.0, ridge_y, -ez), 0.35);
    b.push_tri(Vec3::new(-ex, wall_h - 0.2, ez), Vec3::new(ex, wall_h - 0.2, ez), Vec3::new(0.0, ridge_y, ez), 0.35);
    b.push_tri(Vec3::new(ex, wall_h - 0.2, -ez), Vec3::new(-ex, wall_h - 0.2, -ez), Vec3::new(0.0, ridge_y, -ez), 0.35);
    b.finish(name)
}

/// Sculpted Multi-Arch Medieval Stone Bridge spanning `length` meters along local X (width along Z),
/// with piers anchored down to `y = -10.5m` (riverbed), arched underside vaults & crenellated parapets!
pub fn build_stone_bridge_mesh(name: &str, length: f32, width: f32, arch_count: usize) -> MeshAsset {
    let mut b = SimpleMeshBuilder::new();
    let half_l = length * 0.5;
    let half_w = width * 0.5;
    let deck_y = 6.2f32;
    let span = length / arch_count as f32;

    // Continuous roadway deck + side stone parapets
    b.add_box(Vec3::new(-half_l, deck_y - 1.15, -half_w), Vec3::new(half_l, deck_y, half_w), 0.28);
    for sz in [-1.0f32, 1.0] {
        let z0 = if sz > 0.0 { half_w - 0.55 } else { -half_w };
        let z1 = if sz > 0.0 { half_w } else { -half_w + 0.55 };
        b.add_box(Vec3::new(-half_l, deck_y, z0), Vec3::new(half_l, deck_y + 1.18, z1), 0.35);
    }

    // Cutwater Stone Piers + Parapet Buttresses + Segmented Arch Spandrels!
    for i in 0..=arch_count {
        let px = -half_l + i as f32 * span;
        b.add_box(
            Vec3::new(px - 1.65, -10.5, -half_w - 0.65),
            Vec3::new(px + 1.65, deck_y - 0.2, half_w + 0.65),
            0.25,
        );
        // Parapet refuge alcoves above each pier
        for sz in [-1.0f32, 1.0] {
            let cz = sz * (half_w + 0.25);
            b.add_box(
                Vec3::new(px - 0.9, deck_y, cz - 0.55),
                Vec3::new(px + 0.9, deck_y + 1.55, cz + 0.55),
                0.35,
            );
        }
        // Arch ring & spandrel wall connecting pier i -> pier i+1
        if i < arch_count {
            let segs = 10usize;
            let arch_r = (span - 3.0) * 0.5;
            let cx = px + span * 0.5;
            let spring_y = 1.4f32;
            for s in 0..segs {
                let a0 = PI * (1.0 - s as f32 / segs as f32);
                let a1 = PI * (1.0 - (s + 1) as f32 / segs as f32);
                let x0 = cx + a0.cos() * arch_r;
                let y0 = spring_y + a0.sin() * (deck_y - 1.35 - spring_y);
                let x1 = cx + a1.cos() * arch_r;
                let y1 = spring_y + a1.sin() * (deck_y - 1.35 - spring_y);
                // Side spandrel quads (+Z and -Z)
                b.push_quad(
                    Vec3::new(x0, y0, half_w),
                    Vec3::new(x1, y1, half_w),
                    Vec3::new(x1, deck_y - 0.8, half_w),
                    Vec3::new(x0, deck_y - 0.8, half_w),
                    0.30,
                );
                b.push_quad(
                    Vec3::new(x1, y1, -half_w),
                    Vec3::new(x0, y0, -half_w),
                    Vec3::new(x0, deck_y - 0.8, -half_w),
                    Vec3::new(x1, deck_y - 0.8, -half_w),
                    0.30,
                );
                // Underside vault soffit
                b.push_quad(
                    Vec3::new(x0, y0, -half_w),
                    Vec3::new(x1, y1, -half_w),
                    Vec3::new(x1, y1, half_w),
                    Vec3::new(x0, y0, half_w),
                    0.30,
                );
            }
        }
    }

    b.finish(name)
}

/// Faceted HLOD Proxy Fortress Keep (central keep + 4 corner round towers + curtain walls) for
/// `ProxyOnly` chunks beyond 620m so distant coastal citadels silhouette cleanly across the fjord!
pub fn build_proxy_fortress_mesh(name: &str) -> MeshAsset {
    let mut b = SimpleMeshBuilder::new();
    // Central stone keep + roof
    b.add_box(Vec3::new(-9.0, -4.0, -7.0), Vec3::new(9.0, 14.0, 7.0), 0.25);
    // Curtain walls enclosing a 38m × 34m citadel courtyard
    b.add_box(Vec3::new(-19.0, -4.0, -17.0), Vec3::new(19.0, 8.5, -14.5), 0.25);
    b.add_box(Vec3::new(-19.0, -4.0, 14.5), Vec3::new(19.0, 8.5, 17.0), 0.25);
    b.add_box(Vec3::new(-19.0, -4.0, -14.5), Vec3::new(-16.5, 8.5, 14.5), 0.25);
    b.add_box(Vec3::new(16.5, -4.0, -14.5), Vec3::new(19.0, 8.5, 14.5), 0.25);
    // 4 Octagonal Corner Towers with pointed slate spires!
    for &(tx, tz, th) in &[
        (-18.5f32, -16.5f32, 16.5f32),
        (18.5, -16.5, 15.0),
        (18.5, 16.5, 17.5),
        (-18.5, 16.5, 14.5),
    ] {
        let segs = 8usize;
        let r = 4.6f32;
        let mut bot = Vec::with_capacity(segs);
        let mut top = Vec::with_capacity(segs);
        for i in 0..segs {
            let a = (i as f32 / segs as f32) * TAU;
            bot.push(Vec3::new(tx + a.cos() * r, -4.0, tz + a.sin() * r));
            top.push(Vec3::new(tx + a.cos() * r * 0.94, th, tz + a.sin() * r * 0.94));
        }
        let apex = Vec3::new(tx, th + 6.5, tz);
        for i in 0..segs {
            let ni = (i + 1) % segs;
            b.push_quad(bot[i], bot[ni], top[ni], top[i], 0.25);
            b.push_tri(top[i], top[ni], apex, 0.25);
        }
    }
    b.finish(name)
}

/// Sculpted High-Precision Unified Pointed Nordic Alpine Spruce / Fir Tree (trunk + 7 cascading
/// serrated conifer bough tiers + precomputed volumetric crown AO in `uv.x` + bark/needle/snow class
/// in `uv.y`) in ONE single draw-instanced mesh!
/// Rigged with our 12-bone hierarchical Nanite Skinning wind skeleton (`skin_foliage_mesh`) — ZERO WPO!
#[allow(dead_code)]
pub fn build_unified_alpine_spruce(
    name: &str,
    height: f32,
    base_radius: f32,
    snow_dusting: f32,
    seed: u32,
) -> MeshAsset {
    // Build separate trunk & canopy geometry first, then merge into a single unified AO/material-tagged
    // 12-bone skinned `MeshAsset` whose Unified Tri+SGGX Voxel DAG renders both near triangles & far voxels!
    let mut trunk = SimpleMeshBuilder::new();
    let mut canopy = SimpleMeshBuilder::new();

    // 1. Tapered 6-sided spruce trunk anchored -1.6m into ground so roots NEVER float on steep 35° alpine slopes!
    let t_segs = 6usize;
    let r_bot = (base_radius * 0.14).clamp(0.24, 0.56);
    let r_mid = r_bot * 0.58;
    let r_top = r_bot * 0.14;
    let y0 = -1.6f32;
    let y1 = height * 0.42;
    let y2 = height * 0.90;
    for i in 0..t_segs {
        let a0 = (i as f32 / t_segs as f32) * TAU;
        let a1 = ((i + 1) as f32 / t_segs as f32) * TAU;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        trunk.push_quad(
            Vec3::new(c0 * r_bot, y0, s0 * r_bot),
            Vec3::new(c1 * r_bot, y0, s1 * r_bot),
            Vec3::new(c1 * r_mid, y1, s1 * r_mid),
            Vec3::new(c0 * r_mid, y1, s0 * r_mid),
            0.4,
        );
        trunk.push_quad(
            Vec3::new(c0 * r_mid, y1, s0 * r_mid),
            Vec3::new(c1 * r_mid, y1, s1 * r_mid),
            Vec3::new(c1 * r_top, y2, s1 * r_top),
            Vec3::new(c0 * r_top, y2, s0 * r_top),
            0.4,
        );
    }

    // 2. 7 Cascading Pointed Conifer Bough Tiers (lush overlapping star-serrated alpine spruce skirts!)
    let tiers = 7usize;
    let skirt_start = height * 0.10;
    for tier in 0..tiers {
        let f = tier as f32 / (tiers - 1) as f32;
        let y_base = skirt_start + f * (height * 0.75);
        let tier_h = (height * 0.27) * (1.0 - f * 0.36);
        let y_apex = (y_base + tier_h).min(height);
        let r_outer = base_radius * (1.0 - f * 0.78) * (1.0 + 0.09 * ((tier as f32 * 2.3 + seed as f32).sin()));
        let r_inner = r_outer * 0.56;
        let petals = if tier < 3 { 7usize } else if tier < 5 { 6 } else { 5 };
        let phase = seed as f32 * 1.17 + tier as f32 * 0.73;

        let apex = Vec3::new(0.0, y_apex, 0.0);
        let droop = tier_h * 0.28;
        let mut ring = Vec::with_capacity(petals * 2);
        for k in 0..(petals * 2) {
            let a = phase + (k as f32 / (petals * 2) as f32) * TAU;
            let is_tip = k % 2 == 0;
            let jitter = 0.88 + 0.24 * ((k as f32 * 3.7 + seed as f32 * 1.9 + tier as f32).sin() * 0.5 + 0.5);
            let r = (if is_tip { r_outer } else { r_inner }) * jitter;
            let y = if is_tip { y_base - droop * jitter } else { y_base + droop * 0.32 };
            ring.push(Vec3::new(a.cos() * r, y, a.sin() * r));
        }

        // Upper sun-catching serrated spruce needles (outward/upward normal!) + underside shadow skirt
        let under_center = Vec3::new(0.0, y_base + tier_h * 0.18, 0.0);
        for k in 0..ring.len() {
            let nk = (k + 1) % ring.len();
            canopy.push_tri(ring[nk], ring[k], apex, 0.5);
            canopy.push_tri(ring[k], ring[nk], under_center, 0.5);
        }
    }

    // Crisp pointed spruce spire leader at very top
    let top_y = height;
    let tip = Vec3::new(0.0, top_y + height * 0.08, 0.0);
    let r_sp = base_radius * 0.17;
    for k in 0..4usize {
        let a0 = (k as f32 / 4.0) * TAU + seed as f32;
        let a1 = ((k + 1) as f32 / 4.0) * TAU + seed as f32;
        canopy.push_tri(
            Vec3::new(a1.cos() * r_sp, top_y - height * 0.10, a1.sin() * r_sp),
            Vec3::new(a0.cos() * r_sp, top_y - height * 0.10, a0.sin() * r_sp),
            tip,
            0.5,
        );
    }

    let trunk_mesh = trunk.finish(&format!("{name}_trunk"));
    let canopy_mesh = canopy.finish(&format!("{name}_canopy"));

    // Build unified single-mesh spruce encoding `(volumetric_ao, material_class)` in `uv`:
    //   `uv.x` = smooth crown AO (deep dark shaded interior & base -> bright sunlit crown tips!)
    //   `uv.y` = 0.0 bark, 0.50 evergreen needle, 0.72..0.95 light alpine snow dusting on upper sky-facing boughs!
    let mut positions = Vec::with_capacity(trunk_mesh.positions.len() + canopy_mesh.positions.len());
    let mut normals = Vec::with_capacity(positions.capacity());
    let mut uvs = Vec::with_capacity(positions.capacity());
    let mut indices = Vec::with_capacity(trunk_mesh.indices.len() + canopy_mesh.indices.len());

    for (p, n) in trunk_mesh.positions.iter().zip(trunk_mesh.normals.iter()) {
        let yn = (p[1] / height.max(1.0)).clamp(0.0, 1.0);
        positions.push(*p);
        normals.push(*n);
        uvs.push([0.45 + 0.35 * yn, 0.0]);
    }
    indices.extend_from_slice(&trunk_mesh.indices);

    let base_c = positions.len() as u32;
    for (p, n) in canopy_mesh.positions.iter().zip(canopy_mesh.normals.iter()) {
        let yn = (p[1] / height.max(1.0)).clamp(0.0, 1.0);
        let rn = (p[0].hypot(p[2]) / base_radius.max(0.5)).clamp(0.0, 1.0);
        let up_face = n[1].max(0.0);
        // Dark shaded underside/interior vs bright sun-catching outer/upper needles!
        let ao = (0.34 + 0.38 * yn + 0.24 * rn + 0.16 * up_face).clamp(0.28, 1.0);
        let snow_cls = if snow_dusting > 0.02 && up_face > 0.45 && yn > 0.42 {
            0.50 + snow_dusting * 0.48 * ((yn - 0.35) / 0.65).clamp(0.0, 1.0) * up_face
        } else {
            0.50
        };
        positions.push(*p);
        normals.push(*n);
        uvs.push([ao, snow_cls]);
    }
    for &idx in &canopy_mesh.indices {
        indices.push(base_c + idx);
    }

    let mut unified = MeshAsset {
        name: name.into(),
        positions,
        normals,
        uvs,
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: 0.0,
        flags: engine_assets::MeshFlags::EXPLICIT_SET
            | engine_assets::MeshFlags::DAG_ELIGIBLE
            | engine_assets::MeshFlags::FOLIAGE_VOXEL_DAG,
        clod_streams: None,
        clod_paging: None,
        pages_path: None,
        plant: None,
    };
    unified.compute_bounds();
    engine_assets::skin_foliage_mesh(&mut unified);
    unified
}

/// Pack `count` (e.g. 4) varied-height unified alpine conifers into ONE single 12-bone skinned
/// `ProxyOnly` Grove `MeshAsset` baked into a Unified Tri+SGGX Voxel Cluster DAG (`NDAG`).
/// At `ProxyOnly` horizon distances, `cluster_instances.slang` bypasses BVH8 traversal and emits
/// this grove's root SGGX `4×4×4` voxel clusters directly (zero legacy cube-mesh proxies!).
#[allow(dead_code)]
pub fn build_unified_spruce_grove(
    name: &str,
    species: &[&MeshAsset],
    count: usize,
    spread_r: f32,
    seed: u32,
) -> MeshAsset {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();

    for i in 0..count {
        let src = species[(i + seed as usize) % species.len()];
        let (ox, oz, sc, yaw, y_drop) = if i == 0 {
            (0.0f32, 0.0f32, 1.08f32, seed as f32 * 0.7, -0.6f32)
        } else {
            let a = (i as f32 / (count - 1).max(1) as f32) * TAU + seed as f32 * 1.13;
            let r = spread_r * (0.68 + 0.32 * ((i as f32 * 2.7 + seed as f32).sin() * 0.5 + 0.5));
            let s = 0.76 + 0.34 * ((i as f32 * 1.9 + seed as f32 * 0.7).cos() * 0.5 + 0.5);
            (a.cos() * r, a.sin() * r, s, a * 1.7, -1.6)
        };
        let (sy, cy) = yaw.sin_cos();
        let base_v = positions.len() as u32;
        for k in 0..src.positions.len() {
            let p = src.positions[k];
            let n = src.normals[k];
            let rx = p[0] * cy - p[2] * sy;
            let rz = p[0] * sy + p[2] * cy;
            let nx = n[0] * cy - n[2] * sy;
            let nz = n[0] * sy + n[2] * cy;
            positions.push([rx * sc + ox, p[1] * sc + y_drop, rz * sc + oz]);
            normals.push([nx, n[1], nz]);
            uvs.push(src.uvs[k]);
        }
        for &idx in &src.indices {
            indices.push(base_v + idx);
        }
    }

    let mut mesh = MeshAsset {
        name: name.into(),
        positions,
        normals,
        uvs,
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: 0.0,
        flags: engine_assets::MeshFlags::EXPLICIT_SET
            | engine_assets::MeshFlags::DAG_ELIGIBLE
            | engine_assets::MeshFlags::FOLIAGE_VOXEL_DAG,
        clod_streams: None,
        clod_paging: None,
        pages_path: None,
        plant: None,
    };
    mesh.compute_bounds();
    engine_assets::skin_foliage_mesh(&mut mesh);
    mesh
}
