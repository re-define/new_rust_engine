//! Shared heightmap-to-PBR (`Albedo`, `NormalGL`, `ORM`) texture synthesizer.

use engine_assets::{TextureAsset, linear_to_srgb_u8};
use glam::Vec3;

/// Per-texel linear albedo, AO, roughness, and metallic byte evaluated from
/// `(height, laplacian_curvature)`.
pub(crate) struct PbrSample {
    pub linear_albedo: Vec3,
    pub ao: f32,
    pub roughness: f32,
    pub metallic_u8: u8,
}

/// Convert a tileable square `[0, 1]` heightmap (`size × size`) into `(Albedo, NormalGL, ORM)`
/// `TextureAsset`s with central-difference tangent normals and caller-supplied shading curves.
pub(crate) fn synthesize_heightmap_pbr(
    prefix: &str,
    size: usize,
    hmap: &[f32],
    normal_strength: f32,
    mut shade: impl FnMut(f32, f32) -> PbrSample,
) -> (TextureAsset, TextureAsset, TextureAsset) {
    let mut alb = vec![0u8; size * size * 4];
    let mut nrm = vec![0u8; size * size * 4];
    let mut orm = vec![0u8; size * size * 4];

    for y in 0..size {
        for x in 0..size {
            let h = hmap[y * size + x];
            let hl = hmap[y * size + (x + size - 1) % size];
            let hr = hmap[y * size + (x + 1) % size];
            let hu = hmap[((y + size - 1) % size) * size + x];
            let hd = hmap[((y + 1) % size) * size + x];
            let n = Vec3::new(
                (hl - hr) * normal_strength,
                (hu - hd) * normal_strength,
                1.0,
            )
            .normalize();
            let lap = (h - 0.25 * (hl + hr + hu + hd)).clamp(-0.25, 0.25);

            let sample = shade(h, lap);
            let i = (y * size + x) * 4;
            alb[i] = linear_to_srgb_u8(sample.linear_albedo.x);
            alb[i + 1] = linear_to_srgb_u8(sample.linear_albedo.y);
            alb[i + 2] = linear_to_srgb_u8(sample.linear_albedo.z);
            alb[i + 3] = 255;

            nrm[i] = ((n.x * 0.5 + 0.5) * 255.0).clamp(0.0, 255.0) as u8;
            nrm[i + 1] = ((n.y * 0.5 + 0.5) * 255.0).clamp(0.0, 255.0) as u8;
            nrm[i + 2] = ((n.z * 0.5 + 0.5) * 255.0).clamp(0.0, 255.0) as u8;
            nrm[i + 3] = 255;

            orm[i] = (sample.ao.clamp(0.0, 1.0) * 255.0) as u8;
            orm[i + 1] = (sample.roughness.clamp(0.0, 1.0) * 255.0) as u8;
            orm[i + 2] = sample.metallic_u8;
            orm[i + 3] = 255;
        }
    }

    let dim = size as u32;
    (
        TextureAsset {
            name: format!("{prefix}_alb"),
            width: dim,
            height: dim,
            srgb: true,
            rgba8: alb,
        },
        TextureAsset {
            name: format!("{prefix}_nor"),
            width: dim,
            height: dim,
            srgb: false,
            rgba8: nrm,
        },
        TextureAsset {
            name: format!("{prefix}_orm"),
            width: dim,
            height: dim,
            srgb: false,
            rgba8: orm,
        },
    )
}
