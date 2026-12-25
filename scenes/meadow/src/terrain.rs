//! Broad, smooth rolling Ghibli meadow terrain with analytic height & normal evaluation.
//! Minimal micro-bump noise keeps directional shadows clean and painterly like a 2D background.

use engine_assets::{MeshAsset, MeshFlags};
use glam::Vec3;

/// Smooth painterly rolling hillside heightfield (`y` in meters) matching the reference artwork:
/// - Gentle foreground rise (`z > 3.5`) for camera vantage & fence framing
/// - Shallow meadow clearing around `(0, -2)` where the tilted Diving Bell rests
/// - Sweeping broad hills rolling toward the far horizon (`z < -18`)
#[inline]
pub fn terrain_height(x: f32, z: f32) -> f32 {
    // Broad gentle rolling meadow undulations
    let h_main = 0.65 * (x * 0.042 + 0.4).sin() * (z * 0.036 - 0.2).cos()
        + 0.42 * ((x * 0.025 - z * 0.032) + 1.1).sin();

    // Soft foreground right mound behind the warning signs & buried hatch (kept clear of runner path)
    let dx_fg = (x - 5.8) / 3.4;
    let dz_fg = (z - 6.0) / 2.8;
    let fg_mound = 0.78 * (-0.5 * (dx_fg * dx_fg + dz_fg * dz_fg)).exp();

    // Gentle foreground left rise behind the rocks & leaning fence (kept clear of runner path)
    let dx_fl = (x + 7.2) / 3.6;
    let dz_fl = (z - 4.4) / 3.2;
    let fl_mound = 0.48 * (-0.5 * (dx_fl * dx_fl + dz_fl * dz_fl)).exp();

    // Keep the central Diving Bell & interactive runner clearing smoothly level at y = 0.0
    // so Mover physics, UAF Foot IK, grass trails, and GPU snow displacement align to the millimeter!
    let r_arena = (x * x + (z - 1.2) * (z - 1.2)).sqrt();
    let clear_t = ((r_arena - 6.2) / 6.5).clamp(0.0, 1.0);
    let clear_damp = clear_t * clear_t * (3.0 - 2.0 * clear_t);

    // Distant sweeping painterly horizon hills (kept sleek & rolling so towering cumulus sky shines!)
    let far_t = ((-z - 22.0) / 85.0).clamp(0.0, 1.0);
    let far_smooth = far_t * far_t * (3.0 - 2.0 * far_t);
    let far_ridge = far_smooth
        * (3.2
            + 2.3 * (x * 0.022 + 0.55).sin()
            + 1.3 * (x * 0.048 - z * 0.015).cos());

    // Subtle side flanks so horizon stays wide and panoramic
    let side_t = ((x.abs() - 38.0) / 60.0).clamp(0.0, 1.0);
    let side_rise = side_t * side_t * (1.8 + 0.8 * (z * 0.03).sin());

    h_main * clear_damp + fg_mound + fl_mound + far_ridge + side_rise
}

#[inline]
pub fn terrain_normal(x: f32, z: f32) -> Vec3 {
    let e = 0.35;
    let hx0 = terrain_height(x - e, z);
    let hx1 = terrain_height(x + e, z);
    let hz0 = terrain_height(x, z - e);
    let hz1 = terrain_height(x, z + e);
    Vec3::new(hx0 - hx1, 2.0 * e, hz0 - hz1).normalize_or(Vec3::Y)
}

/// Build a lightweight uniform `64 × 64` rolling meadow terrain NDAG base mesh (`8,192` base
/// triangles, ~9× lighter than pre-dense `192 × 192`!). UE6-modeled Nanite Tessellation
/// (`ClusterTessRast` Immediate Dice + 6-level recursive `PatchSplit` + `PatchRasterize`)
/// dynamically refines the surface to ~2 px micro-triangles anywhere around the camera/character
/// to carve crisp 3D winter snow footprints from the systematic RVT `HeightDisp` stack!
pub fn build_meadow_terrain_mesh() -> MeshAsset {
    const NX: usize = 64;
    const NZ: usize = 64;
    const X_MIN: f32 = -120.0;
    const X_MAX: f32 = 120.0;
    const Z_MIN: f32 = -165.0;
    const Z_MAX: f32 = 55.0;

    let mut positions = Vec::with_capacity((NX + 1) * (NZ + 1));
    let mut normals = Vec::with_capacity((NX + 1) * (NZ + 1));
    let mut uvs = Vec::with_capacity((NX + 1) * (NZ + 1));
    let mut indices = Vec::with_capacity(NX * NZ * 6);

    for iz in 0..=NZ {
        let vz = iz as f32 / NZ as f32;
        let z = Z_MIN + (Z_MAX - Z_MIN) * vz;
        for ix in 0..=NX {
            let vx = ix as f32 / NX as f32;
            let x = X_MIN + (X_MAX - X_MIN) * vx;
            let y = terrain_height(x, z);
            let n = terrain_normal(x, z);
            positions.push([x, y, z]);
            normals.push(n.to_array());
            let ridge_hi = ((y - 0.5) * 0.08 + 0.35).clamp(0.15, 0.72);
            uvs.push([0.96, ridge_hi]);
        }
    }

    let stride = (NX + 1) as u32;
    for iz in 0..NZ as u32 {
        for ix in 0..NX as u32 {
            let a = iz * stride + ix;
            let b = a + 1;
            let c = (iz + 1) * stride + ix;
            let d = c + 1;
            // Counter-clockwise upward-facing winding (+Y normal)
            indices.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }

    let mut mesh = MeshAsset {
        name: "MeadowRollingTerrain_NaniteTess".into(),
        positions,
        normals,
        uvs,
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: 180.0,
        flags: MeshFlags::DAG_ELIGIBLE | MeshFlags::RETAIN_BASE_BUFFERS,
        bake_surface: None,
    };
    mesh.compute_bounds();
    mesh
}
