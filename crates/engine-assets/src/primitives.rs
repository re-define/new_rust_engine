//! Procedural primitive meshes and Citadel 8-material physical SurfacePalette texture.

use crate::types::{MeshAsset, TextureAsset};
use std::f32::consts::{PI, TAU};

pub fn unit_cube() -> MeshAsset {
    #[rustfmt::skip]
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        ([0., 0., 1.],  [[-0.5,-0.5, 0.5], [ 0.5,-0.5, 0.5], [ 0.5, 0.5, 0.5], [-0.5, 0.5, 0.5]]),
        ([0., 0., -1.], [[ 0.5,-0.5,-0.5], [-0.5,-0.5,-0.5], [-0.5, 0.5,-0.5], [ 0.5, 0.5,-0.5]]),
        ([1., 0., 0.],  [[ 0.5,-0.5, 0.5], [ 0.5,-0.5,-0.5], [ 0.5, 0.5,-0.5], [ 0.5, 0.5, 0.5]]),
        ([-1., 0., 0.], [[-0.5,-0.5,-0.5], [-0.5,-0.5, 0.5], [-0.5, 0.5, 0.5], [-0.5, 0.5,-0.5]]),
        ([0., 1., 0.],  [[-0.5, 0.5, 0.5], [ 0.5, 0.5, 0.5], [ 0.5, 0.5,-0.5], [-0.5, 0.5,-0.5]]),
        ([0., -1., 0.], [[-0.5,-0.5,-0.5], [ 0.5,-0.5,-0.5], [ 0.5,-0.5, 0.5], [-0.5,-0.5, 0.5]]),
    ];
    let mut positions = Vec::with_capacity(24);
    let mut normals = Vec::with_capacity(24);
    let mut uvs = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for (n, verts) in faces {
        let base = positions.len() as u32;
        for (i, p) in verts.into_iter().enumerate() {
            positions.push(p);
            normals.push(n);
            uvs.push(match i {
                0 => [0.0, 0.0],
                1 => [1.0, 0.0],
                2 => [1.0, 1.0],
                _ => [0.0, 1.0],
            });
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let mut mesh = MeshAsset {
        name: "unit_cube".into(),
        positions,
        normals,
        uvs,
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: 0.866,
        flags: crate::types::MeshFlags::NONE,
        clod_streams: None,
        clod_paging: None,
        pages_path: None,
        plant: None,
    };
    mesh.compute_bounds();
    mesh
}

pub fn uv_sphere(segments: u32, rings: u32) -> MeshAsset {
    let segs = segments.max(6);
    let rings = rings.max(4);
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    for r in 0..=rings {
        let v = r as f32 / rings as f32;
        let theta = v * PI;
        let (st, ct) = theta.sin_cos();
        for s in 0..=segs {
            let u = s as f32 / segs as f32;
            let phi = u * TAU;
            let (sp, cp) = phi.sin_cos();
            let p = [st * cp * 0.5, ct * 0.5, st * sp * 0.5];
            positions.push(p);
            normals.push([st * cp, ct, st * sp]);
            uvs.push([u, v]);
        }
    }
    let stride = segs + 1;
    for r in 0..rings {
        for s in 0..segs {
            let a = r * stride + s;
            let b = a + 1;
            let c = a + stride + 1;
            let d = a + stride;
            indices.extend_from_slice(&[a, b, c, a, c, d]);
        }
    }
    let mut mesh = MeshAsset {
        name: "uv_sphere".into(),
        positions,
        normals,
        uvs,
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: 0.5,
        flags: crate::types::MeshFlags::NONE,
        clod_streams: None,
        clod_paging: None,
        pages_path: None,
        plant: None,
    };
    mesh.compute_bounds();
    mesh
}

/// Build a generic 2-row discrete surface lookup table texture (`MaterialFlags::UV_LUT`).
/// - Row 0: sRGB-encoded linear albedo (`[r, g, b]`)
/// - Row 1: `[255, roughness_u8, metallic_u8, 255]`
/// Sampled by integer swatch index encoded in `uv.x` (`0..swatches.len()`).
pub fn build_uv_lut_texture(name: &str, swatches: &[([f32; 3], f32, f32)]) -> TextureAsset {
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let w = swatches.len().max(1);
    let mut rgba8 = vec![255u8; w * 2 * 4];
    for (i, &(rgb, r, m)) in swatches.iter().enumerate() {
        let row0 = i * 4;
        rgba8[row0] = crate::bcn::linear_to_srgb_u8(rgb[0]);
        rgba8[row0 + 1] = crate::bcn::linear_to_srgb_u8(rgb[1]);
        rgba8[row0 + 2] = crate::bcn::linear_to_srgb_u8(rgb[2]);
        rgba8[row0 + 3] = 255;

        let row1 = (w + i) * 4;
        rgba8[row1] = 255;
        rgba8[row1 + 1] = to_u8(r);
        rgba8[row1 + 2] = to_u8(m);
        rgba8[row1 + 3] = 255;
    }
    TextureAsset {
        name: name.into(),
        width: w as u32,
        height: 2,
        srgb: false,
        rgba8,
    }
}

#[cfg(test)]
mod tests {
    use crate::clod::load_clod_v2;
    use std::path::Path;

    #[test]
    fn load_real_citadel_clod_asset_if_present() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/citadel/astral_spire.clod");
        if p.is_file() {
            let arc = load_clod_v2(&p).expect("decode Citadel astral_spire.clod");
            assert!(arc.mesh.positions.len() > 1000);
            assert!(arc.mesh.indices.len() > 3000);
            assert!(arc.mesh.clod_streams.is_some());
            assert!(arc.mesh.clod_paging.is_some());
        }
    }
}
