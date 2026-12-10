//! Official UE 5.7+ Nanite Skinning for Foliage (ZERO vertex WPO!) and
//! Unified Wood+Canopy Foliage Merger (`merge_foliage_wood_canopy`) for SGGX Cluster DAG Baking.
//!
//! Architecture ported from UE `ue5-main` (`NaniteEncodeSkinning.cpp`, `SkinningSceneDataDecode.ush`,
//! `NaniteVertexDeformation.ush`, `TransformProviders.usf`):
//! - **12-Bone Hierarchical Botanical Tree Skeleton**:
//!   - Trunk spine chain (`0..=4`): `TrunkBase -> LowerTrunk -> MidTrunk -> UpperTrunk -> CrownTip`
//!   - 4 radial Lower Primary Bough bones (`5..=8`, parented to `LowerTrunk`, 90° azimuths)
//!   - 3 radial Upper Primary Bough bones (`9..=11`, parented to `MidTrunk`, 120° azimuths)
//! - **Exact-Sum Weight Quantization (`quantize_weights_u8`)** matching UE `QuantizeWeights`
//! - **Dual Current + Previous Frame `TransformProvider`** (`evaluate_foliage_wind_palettes_dual`)
//!   giving BOTH skinned triangle meshlets AND skinned `4×4×4` voxel bricks exact TAA motion vectors!

use crate::registry::AssetRegistry;
use crate::sggx::quantize_weights_u8;
use crate::types::{MeshAsset, SkeletonAsset};
use engine_core::AssetHandle;
use glam::{Mat4, Quat, Vec3};
use std::f32::consts::TAU;

/// 12-bone hierarchical botanical tree skeleton:
/// - `0..=4`: Trunk spine (`TrunkBase -> LowerTrunk -> MidTrunk -> UpperTrunk -> CrownTip`)
/// - `5..=8`: 4 radial Lower Primary Bough bones (parent: `LowerTrunk`)
/// - `9..=11`: 3 radial Upper Primary Bough bones (parent: `MidTrunk`)
pub const FOLIAGE_BONE_COUNT: usize = 12;

/// 32 spatially desynchronized skeletal wind variants (`32 × 12 = 384` bones = 24 KiB per frame slot!),
/// allowing thousands of instanced trees & voxel canopies to sway with real multi-branch hierarchical
/// bone skinning + exact dual-frame skeletal velocity (ZERO WPO!).
pub const FOLIAGE_WIND_VARIANTS: usize = 32;

const LOWER_BOUGH_ANGLES: [f32; 4] = [0.0, TAU * 0.25, TAU * 0.50, TAU * 0.75];
const UPPER_BOUGH_ANGLES: [f32; 3] = [TAU * 0.125, TAU * 0.4583333, TAU * 0.7916667];

/// Register a real 12-bone hierarchical botanical tree `SkeletonAsset` in `AssetRegistry`.
pub fn create_foliage_skeleton(
    registry: &AssetRegistry,
    key: &str,
    height_m: f32,
) -> AssetHandle<SkeletonAsset> {
    let h = height_m.max(1.0);
    let r = h * 0.16;
    let pivots = [
        Vec3::new(0.0, 0.0, 0.0),                                                // 0: TrunkBase
        Vec3::new(0.0, h * 0.24, 0.0),                                           // 1: LowerTrunk
        Vec3::new(0.0, h * 0.52, 0.0),                                           // 2: MidTrunk
        Vec3::new(0.0, h * 0.76, 0.0),                                           // 3: UpperTrunk
        Vec3::new(0.0, h * 0.92, 0.0),                                           // 4: CrownTip
        Vec3::new(r * LOWER_BOUGH_ANGLES[0].cos(), h * 0.34, r * LOWER_BOUGH_ANGLES[0].sin()), // 5
        Vec3::new(r * LOWER_BOUGH_ANGLES[1].cos(), h * 0.34, r * LOWER_BOUGH_ANGLES[1].sin()), // 6
        Vec3::new(r * LOWER_BOUGH_ANGLES[2].cos(), h * 0.34, r * LOWER_BOUGH_ANGLES[2].sin()), // 7
        Vec3::new(r * LOWER_BOUGH_ANGLES[3].cos(), h * 0.34, r * LOWER_BOUGH_ANGLES[3].sin()), // 8
        Vec3::new(r * 0.7 * UPPER_BOUGH_ANGLES[0].cos(), h * 0.64, r * 0.7 * UPPER_BOUGH_ANGLES[0].sin()), // 9
        Vec3::new(r * 0.7 * UPPER_BOUGH_ANGLES[1].cos(), h * 0.64, r * 0.7 * UPPER_BOUGH_ANGLES[1].sin()), // 10
        Vec3::new(r * 0.7 * UPPER_BOUGH_ANGLES[2].cos(), h * 0.64, r * 0.7 * UPPER_BOUGH_ANGLES[2].sin()), // 11
    ];
    let parents: Vec<Option<u16>> = vec![
        None,    // 0
        Some(0), // 1
        Some(1), // 2
        Some(2), // 3
        Some(3), // 4
        Some(1), // 5: LowerBough_E
        Some(1), // 6: LowerBough_N
        Some(1), // 7: LowerBough_W
        Some(1), // 8: LowerBough_S
        Some(2), // 9: UpperBough_0
        Some(2), // 10: UpperBough_1
        Some(2), // 11: UpperBough_2
    ];
    let mut locals = Vec::with_capacity(FOLIAGE_BONE_COUNT);
    let mut ibms = Vec::with_capacity(FOLIAGE_BONE_COUNT);
    for i in 0..FOLIAGE_BONE_COUNT {
        let parent_p = parents[i].map(|pi| pivots[pi as usize]).unwrap_or(Vec3::ZERO);
        locals.push(Mat4::from_translation(pivots[i] - parent_p));
        ibms.push(Mat4::from_translation(-pivots[i]));
    }
    registry.insert_named(
        key,
        SkeletonAsset {
            name: key.into(),
            joint_names: vec![
                "TrunkBase".into(),
                "LowerTrunk".into(),
                "MidTrunk".into(),
                "UpperTrunk".into(),
                "CrownTip".into(),
                "LowerBough_0".into(),
                "LowerBough_1".into(),
                "LowerBough_2".into(),
                "LowerBough_3".into(),
                "UpperBough_0".into(),
                "UpperBough_1".into(),
                "UpperBough_2".into(),
            ],
            parents,
            inverse_bind_matrices: ibms,
            bind_local_transforms: locals,
        },
    )
}

/// Bind smooth hierarchical 12-bone botanical skin weights (`joints` & `weights`, quantized via
/// official UE `QuantizeWeights` exact-sum normalization) onto any foliage `MeshAsset` using a shared
/// height/radius envelope `(min_y, max_y, max_r)` — essential so multi-part trees (trunk + canopy)
/// deform in lockstep with independent radial branch sway and ZERO seam separation!
pub fn skin_foliage_mesh_in_bounds(mesh: &mut MeshAsset, min_y: f32, max_y: f32, max_r: f32) {
    if mesh.positions.is_empty() {
        return;
    }
    let h = (max_y - min_y).max(0.25);
    let r_lim = max_r.max(0.05);

    mesh.joints.clear();
    mesh.weights.clear();
    mesh.joints.reserve(mesh.positions.len());
    mesh.weights.reserve(mesh.positions.len());

    let smoothstep = |e0: f32, e1: f32, x: f32| -> f32 {
        let t = ((x - e0) / (e1 - e0).max(1e-6)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };

    for &p in &mesh.positions {
        let yn = ((p[1] - min_y) / h).clamp(0.0, 1.0);
        let rad = p[0].hypot(p[2]);
        let rn = (rad / r_lim).clamp(0.0, 1.0);

        // Anchor lowest 6% strictly to Bone 0 (TrunkBase) -> zero root sliding on steep slopes!
        if yn < 0.06 {
            mesh.joints.push([0, 0, 0, 0]);
            mesh.weights.push([1.0, 0.0, 0.0, 0.0]);
            continue;
        }

        // 1. Trunk spine B-spline interpolation across bones 0..=4
        let s = (yn * 4.0).clamp(0.0, 4.0);
        let seg = (s.floor() as usize).min(3);
        let u = (s - seg as f32).clamp(0.0, 1.0);
        let t = u * u * (3.0 - 2.0 * u);
        let b_lo = seg as u16;
        let b_hi = (seg + 1) as u16;
        let w_lo = 1.0 - t;
        let w_hi = t;

        // 2. Radial Primary Bough attachment for vertices extending outward from the trunk!
        //    Lower crown (yn in 0.14..0.60) blends onto nearest radial LowerBough (5..=8);
        //    Upper crown (yn in 0.48..0.90) blends onto nearest radial UpperBough (9..=11).
        let az = p[2].atan2(p[0]).rem_euclid(TAU);
        let out_branch = smoothstep(0.16, 0.58, rn) * smoothstep(0.10, 0.24, yn) * (1.0 - smoothstep(0.84, 0.96, yn));

        let mut cand_j = [b_lo, b_hi, 0u16, 0u16];
        let mut cand_w = [w_lo * (1.0 - out_branch * 0.72), w_hi * (1.0 - out_branch * 0.72), 0.0f32, 0.0f32];

        if out_branch > 0.01 {
            let upper_mix = smoothstep(0.46, 0.62, yn);
            let lower_w = out_branch * 0.72 * (1.0 - upper_mix);
            let upper_w = out_branch * 0.72 * upper_mix;

            if lower_w > 0.005 {
                let mut best_bi = 0usize;
                let mut best_cos = -2.0f32;
                for (bi, &ba) in LOWER_BOUGH_ANGLES.iter().enumerate() {
                    let c = (az - ba).cos();
                    if c > best_cos {
                        best_cos = c;
                        best_bi = bi;
                    }
                }
                cand_j[2] = (5 + best_bi) as u16;
                cand_w[2] = lower_w;
            }
            if upper_w > 0.005 {
                let mut best_bi = 0usize;
                let mut best_cos = -2.0f32;
                for (bi, &ba) in UPPER_BOUGH_ANGLES.iter().enumerate() {
                    let c = (az - ba).cos();
                    if c > best_cos {
                        best_cos = c;
                        best_bi = bi;
                    }
                }
                if cand_w[2] > 0.0 {
                    cand_j[3] = (9 + best_bi) as u16;
                    cand_w[3] = upper_w;
                } else {
                    cand_j[2] = (9 + best_bi) as u16;
                    cand_w[2] = upper_w;
                }
            }
        }

        // Exact-sum UE `QuantizeWeights` normalization -> sums strictly to 1.0 (255/255)!
        let q = quantize_weights_u8(&cand_w);
        let norm_w = [
            q[0] as f32 / 255.0,
            q[1] as f32 / 255.0,
            q[2] as f32 / 255.0,
            q[3] as f32 / 255.0,
        ];
        mesh.joints.push(cand_j);
        mesh.weights.push(norm_w);
    }
}

/// Bind smooth hierarchical 12-bone skin weights (`joints` & `weights`) onto any foliage `MeshAsset`
/// (works uniformly for `.clod` v2 conifers, Poly Haven photogrammetry glTF trees, and voxel canopies).
pub fn skin_foliage_mesh(mesh: &mut MeshAsset) {
    if mesh.positions.is_empty() {
        return;
    }
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut max_r = 0.01f32;
    for &p in &mesh.positions {
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
        max_r = max_r.max(p[0].hypot(p[2]));
    }
    skin_foliage_mesh_in_bounds(mesh, min_y, max_y, max_r);
}

/// Evaluate all `FOLIAGE_WIND_VARIANTS` (32) × `FOLIAGE_BONE_COUNT` (12) hierarchical botanical tree
/// skinning matrices (Trunk spine `0..=4` + 4 Lower Boughs `5..=8` + 3 Upper Boughs `9..=11`) for GPU
/// Nanite Skinning without WPO. Scale-invariant root-anchored FK so 0.6m ferns and 22m pines alike
/// bend organically with independent radial branch phase lag!
pub fn evaluate_foliage_wind_palettes(
    time_s: f32,
    wind_strength: f32,
    _ref_height_m: f32,
) -> Vec<Mat4> {
    let wind = wind_strength.clamp(0.0, 3.0);
    let mut out = Vec::with_capacity(FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT);

    for v in 0..FOLIAGE_WIND_VARIANTS {
        let phase = (v as f32 / FOLIAGE_WIND_VARIANTS as f32) * TAU;
        let gust_freq = 0.65 + 0.14 * (phase * 2.0).sin();
        let flutter_freq = 1.85 + 0.35 * (phase * 3.0).cos();

        let g1 = (time_s * gust_freq + phase).sin();
        let g2 = (time_s * gust_freq * 1.43 + phase * 1.7 + 0.9).sin();
        let f3 = (time_s * flutter_freq + phase * 2.3).sin();

        // 0: TrunkBase (strictly anchored to terrain)
        let m0 = Mat4::IDENTITY;

        // 1: LowerTrunk (subtle rigid trunk lean)
        let r1 = Quat::from_euler(
            glam::EulerRot::XYZ,
            (0.004 + 0.007 * g1) * wind,
            0.002 * g2 * wind,
            0.005 * g2 * wind,
        );
        let m1 = m0 * Mat4::from_quat(r1);

        // 2: MidTrunk (progressive mid-trunk flex with wind phase lag)
        let r2 = Quat::from_euler(
            glam::EulerRot::XYZ,
            (0.006 + 0.011 * (time_s * gust_freq + phase - 0.30).sin()) * wind,
            0.005 * f3 * wind,
            0.008 * (time_s * gust_freq * 1.28 + phase - 0.22).cos() * wind,
        );
        let m2 = m1 * Mat4::from_quat(r2);

        // 3: UpperTrunk (elastic upper canopy flex)
        let r3 = Quat::from_euler(
            glam::EulerRot::XYZ,
            (0.008 + 0.014 * (time_s * gust_freq + phase - 0.58).sin() + 0.004 * f3) * wind,
            0.008 * f3 * wind,
            0.010 * (time_s * flutter_freq * 0.72 + phase - 0.4).cos() * wind,
        );
        let m3 = m2 * Mat4::from_quat(r3);

        // 4: CrownTip (leader spire harmonic whip)
        let r4 = Quat::from_euler(
            glam::EulerRot::XYZ,
            (0.009 + 0.016 * (time_s * gust_freq + phase - 0.85).sin() + 0.006 * f3) * wind,
            0.010 * (time_s * flutter_freq * 1.1 + phase).sin() * wind,
            0.012 * (time_s * flutter_freq * 0.85 + phase).cos() * wind,
        );
        let m4 = m3 * Mat4::from_quat(r4);

        out.push(m0);
        out.push(m1);
        out.push(m2);
        out.push(m3);
        out.push(m4);

        // 5..=8: 4 Radial Lower Primary Boughs (child of LowerTrunk `m1`, independent radial gust flutter!)
        for (bi, &ba) in LOWER_BOUGH_ANGLES.iter().enumerate() {
            let bp = phase + ba * 1.37 + bi as f32 * 0.8;
            let b_gust = (time_s * (gust_freq * 1.18) + bp).sin();
            let b_flut = (time_s * (flutter_freq * 1.25) + bp * 1.9).sin();
            // Pitch bough gently around its tangential axis + subtle yaw sway
            let tang = Vec3::new(-ba.sin(), 0.0, ba.cos());
            let pitch_ang = (0.010 * b_gust + 0.007 * b_flut) * wind;
            let yaw_ang = (0.014 * (time_s * gust_freq * 0.95 + bp).cos()) * wind;
            let rb = Quat::from_axis_angle(Vec3::Y, yaw_ang) * Quat::from_axis_angle(tang, pitch_ang);
            out.push(m1 * Mat4::from_quat(rb));
        }

        // 9..=11: 3 Radial Upper Primary Boughs (child of MidTrunk `m2`, livelier high-crown flutter!)
        for (bi, &ba) in UPPER_BOUGH_ANGLES.iter().enumerate() {
            let bp = phase + ba * 1.61 + bi as f32 * 1.2;
            let b_gust = (time_s * (gust_freq * 1.32) + bp).sin();
            let b_flut = (time_s * (flutter_freq * 1.48) + bp * 2.1).sin();
            let tang = Vec3::new(-ba.sin(), 0.0, ba.cos());
            let pitch_ang = (0.013 * b_gust + 0.009 * b_flut) * wind;
            let yaw_ang = (0.018 * (time_s * gust_freq * 1.08 + bp).cos()) * wind;
            let rb = Quat::from_axis_angle(Vec3::Y, yaw_ang) * Quat::from_axis_angle(tang, pitch_ang);
            out.push(m2 * Mat4::from_quat(rb));
        }
    }
    out
}

/// Official UE Dual Current + Previous Frame Foliage Wind `TransformProvider`!
/// Returns `(curr_palettes, prev_palettes)` so BOTH skinned triangle clusters AND skinned `4×4×4`
/// voxel bricks compute 100% exact skeletal TAA motion vectors (zero ghosting on swaying branches!).
pub fn evaluate_foliage_wind_palettes_dual(
    time_s: f32,
    prev_time_s: f32,
    wind_strength: f32,
    ref_height_m: f32,
) -> (Vec<Mat4>, Vec<Mat4>) {
    (
        evaluate_foliage_wind_palettes(time_s, wind_strength, ref_height_m),
        evaluate_foliage_wind_palettes(prev_time_s, wind_strength, ref_height_m),
    )
}

/// Merge high-precision trunk + canopy foliage meshes into a single unified 12-bone skinned
/// `MeshAsset` whose `uv.x` encodes volumetric crown AO (`[0.32..1.0]`) and `uv.y` encodes
/// material class (`0.0 = bark`, `0.55 = evergreen canopy`, `0.85..1.0 = snow-dusted tips`).
///
/// Fed directly into `dag_bvh::bake_mesh_dag_bvh` so distant `ProxyOnly` chunks render true
/// **Unified DAG Root SGGX Voxel Clusters** (via 64-bucket Front-to-Back DDA + Analytic SGGX BRDF)
/// instead of legacy exposed-face cube proxies!
pub fn merge_foliage_wood_canopy(
    name: &str,
    trunk_meshes: &[&MeshAsset],
    canopy_meshes: &[&MeshAsset],
    snow_dusting: f32,
) -> MeshAsset {
    let mut bmin = Vec3::splat(f32::INFINITY);
    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
    let mut total_verts = 0usize;
    let mut total_indices = 0usize;
    for m in trunk_meshes.iter().chain(canopy_meshes.iter()) {
        total_verts += m.positions.len();
        total_indices += m.indices.len();
        for &p in &m.positions {
            let v = Vec3::from_array(p);
            bmin = bmin.min(v);
            bmax = bmax.max(v);
        }
    }
    if !bmin.x.is_finite() {
        bmin = Vec3::new(-2.0, 0.0, -2.0);
        bmax = Vec3::new(2.0, 8.0, 2.0);
    }
    let ext_y = (bmax.y - bmin.y).max(0.5);
    let center_xz = Vec3::new((bmin.x + bmax.x) * 0.5, 0.0, (bmin.z + bmax.z) * 0.5);
    let max_r = ((bmax.x - bmin.x).hypot(bmax.z - bmin.z) * 0.5).max(0.5);
    let snow = snow_dusting.clamp(0.0, 1.0);

    let mut positions = Vec::with_capacity(total_verts);
    let mut normals = Vec::with_capacity(total_verts);
    let mut uvs = Vec::with_capacity(total_verts);
    let mut indices = Vec::with_capacity(total_indices);

    for (meshes, is_canopy) in [(trunk_meshes, false), (canopy_meshes, true)] {
        for m in meshes {
            let base = positions.len() as u32;
            for (vi, &p) in m.positions.iter().enumerate() {
                let n = m.normals.get(vi).copied().unwrap_or([0.0, 1.0, 0.0]);
                let h_frac = ((p[1] - bmin.y) / ext_y).clamp(0.0, 1.0);
                let rad_frac =
                    ((p[0] - center_xz.x).hypot(p[2] - center_xz.z) / max_r).clamp(0.0, 1.0);
                let ao = (0.36 + 0.34 * h_frac + 0.30 * rad_frac).clamp(0.30, 1.0);
                let cls = if !is_canopy {
                    0.0
                } else {
                    let sky_top = (n[1] * 0.5 + 0.5).clamp(0.0, 1.0);
                    let frost = snow * (h_frac * 0.65 + sky_top * 0.35);
                    (0.54 + frost * 0.44).clamp(0.50, 0.98)
                };
                positions.push(p);
                normals.push(n);
                uvs.push([ao, cls]);
            }
            for &idx in &m.indices {
                if (idx as usize) < m.positions.len() {
                    indices.push(base + idx);
                }
            }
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
        flags: crate::types::MeshFlags::EXPLICIT_SET
            | crate::types::MeshFlags::DAG_ELIGIBLE
            | crate::types::MeshFlags::FOLIAGE_VOXEL_DAG,
        clod_streams: None,
        clod_paging: None,
        pages_path: None,
        plant: None,
    };
    mesh.compute_bounds();
    skin_foliage_mesh(&mut mesh);
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives;

    #[test]
    fn foliage_12_bone_skinning_and_unified_merger_work() {
        let mut trunk = primitives::unit_cube();
        for p in &mut trunk.positions {
            p[0] *= 0.4;
            p[1] = (p[1] + 0.5) * 4.0;
            p[2] *= 0.4;
        }
        let mut canopy = primitives::uv_sphere(12, 8);
        for p in &mut canopy.positions {
            p[0] *= 2.4;
            p[1] = p[1] * 3.0 + 5.5;
            p[2] *= 2.4;
        }

        let unified = merge_foliage_wood_canopy("test_unified_pine", &[&trunk], &[&canopy], 0.65);
        assert_eq!(unified.positions.len(), trunk.positions.len() + canopy.positions.len());
        assert_eq!(unified.indices.len(), trunk.indices.len() + canopy.indices.len());
        assert_eq!(unified.joints.len(), unified.positions.len());
        assert_eq!(unified.weights.len(), unified.positions.len());
        assert!(unified.uvs.iter().all(|uv| uv[0] >= 0.29 && uv[0] <= 1.01));
        assert!(unified.uvs.iter().any(|uv| uv[1] == 0.0));
        assert!(unified.uvs.iter().any(|uv| uv[1] > 0.78));

        let (curr, prev) = evaluate_foliage_wind_palettes_dual(3.2, 3.18, 1.2, 10.0);
        assert_eq!(curr.len(), FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT);
        assert_eq!(prev.len(), FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT);
        for v in 0..FOLIAGE_WIND_VARIANTS {
            assert_eq!(curr[v * FOLIAGE_BONE_COUNT], Mat4::IDENTITY);
            assert_eq!(prev[v * FOLIAGE_BONE_COUNT], Mat4::IDENTITY);
        }
    }
}
