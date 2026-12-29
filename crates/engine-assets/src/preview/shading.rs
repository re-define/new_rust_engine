//! Pure-CPU studio PBR lighting rigs, albedo/ORM sampling, UV checker, and ACES/BGRA8 conversion.

use crate::{MaterialAsset, MaterialFlags, ShadingModel, TextureAsset};
use glam::{Vec2, Vec3, Vec4};

use super::PreviewLightPreset;
use super::raster::MaterialTextures;

pub(super) struct LightRig {
    pub(super) key_dir: Vec3,
    pub(super) key_col: Vec3,
    pub(super) fill_dir: Vec3,
    pub(super) fill_col: Vec3,
    pub(super) rim_dir: Vec3,
    pub(super) rim_col: Vec3,
    pub(super) sky_top: Vec3,
    pub(super) sky_bot: Vec3,
}

pub(super) fn light_rig(preset: PreviewLightPreset) -> LightRig {
    match preset {
        PreviewLightPreset::Studio => LightRig {
            key_dir: Vec3::new(0.55, 0.72, 0.42).normalize(),
            key_col: Vec3::new(2.6, 2.48, 2.32),
            fill_dir: Vec3::new(-0.72, 0.35, 0.58).normalize(),
            fill_col: Vec3::new(0.70, 0.88, 1.18),
            rim_dir: Vec3::new(-0.35, 0.52, -0.78).normalize(),
            rim_col: Vec3::new(1.15, 1.30, 1.55),
            sky_top: Vec3::new(0.32, 0.40, 0.52),
            sky_bot: Vec3::new(0.11, 0.12, 0.14),
        },
        PreviewLightPreset::Outdoor => LightRig {
            key_dir: Vec3::new(0.62, 0.68, 0.38).normalize(),
            key_col: Vec3::new(3.2, 2.95, 2.55),
            fill_dir: Vec3::new(-0.5, 0.65, -0.45).normalize(),
            fill_col: Vec3::new(0.75, 1.05, 1.48),
            rim_dir: Vec3::new(-0.6, 0.25, -0.75).normalize(),
            rim_col: Vec3::new(0.65, 0.80, 0.95),
            sky_top: Vec3::new(0.45, 0.66, 0.95),
            sky_bot: Vec3::new(0.22, 0.20, 0.16),
        },
        PreviewLightPreset::WarmKey => LightRig {
            key_dir: Vec3::new(0.70, 0.42, 0.56).normalize(),
            key_col: Vec3::new(3.1, 2.25, 1.55),
            fill_dir: Vec3::new(-0.65, 0.45, 0.55).normalize(),
            fill_col: Vec3::new(0.50, 0.68, 0.98),
            rim_dir: Vec3::new(-0.20, 0.60, -0.78).normalize(),
            rim_col: Vec3::new(1.35, 0.95, 0.72),
            sky_top: Vec3::new(0.28, 0.25, 0.30),
            sky_bot: Vec3::new(0.12, 0.09, 0.08),
        },
        PreviewLightPreset::Rim => LightRig {
            key_dir: Vec3::new(0.30, 0.48, 0.82).normalize(),
            key_col: Vec3::new(1.15, 1.20, 1.32),
            fill_dir: Vec3::new(-0.80, 0.25, 0.25).normalize(),
            fill_col: Vec3::new(0.35, 0.52, 0.82),
            rim_dir: Vec3::new(-0.45, 0.62, -0.64).normalize(),
            rim_col: Vec3::new(2.85, 3.10, 3.60),
            sky_top: Vec3::new(0.16, 0.22, 0.32),
            sky_bot: Vec3::new(0.06, 0.07, 0.09),
        },
    }
}

pub(super) fn sample_albedo(
    material: &MaterialAsset,
    textures: &MaterialTextures,
    uv: Vec2,
) -> (Vec3, f32) {
    let mut base = Vec3::new(
        material.base_color[0],
        material.base_color[1],
        material.base_color[2],
    );
    let mut alpha = material.base_color[3];
    if material.flags.contains(MaterialFlags::VERTEX_PALETTE) {
        let ao = uv.x.clamp(0.22, 1.0);
        let cls = uv.y.clamp(0.0, 1.0);
        let sec = Vec3::from_array(material.vertex_palette_secondary);
        let tip_blend = material.vertex_palette_tip_blend.clamp(0.0, 1.0);
        let tip = (base * 1.20).lerp(Vec3::from_array(material.vertex_palette_tip), tip_blend);
        let c = if material.shading == ShadingModel::TOON {
            let t = engine_core::smoothstep_range(0.45, 0.98, cls) * tip_blend;
            base.lerp(sec, 0.25).lerp(tip, t)
        } else if cls < 0.25 {
            sec
        } else {
            base.lerp(tip, engine_core::smoothstep_range(0.74, 0.98, cls))
        };
        base = c * ao;
    } else if let Some(tex) = &textures.albedo {
        let s = sample_tex_bilinear(tex, uv);
        base *= Vec3::new(s.x, s.y, s.z);
        alpha *= s.w;
    }
    (base, alpha)
}

pub(super) fn shade_pbr(
    material: &MaterialAsset,
    textures: &MaterialTextures,
    uv: Vec2,
    albedo: Vec3,
    n: Vec3,
    v: Vec3,
    rig: &LightRig,
) -> Vec3 {
    let emissive = Vec3::from_array(material.emissive);
    if material.shading == ShadingModel::EMITTER {
        return emissive.max(albedo * 1.4);
    }

    let mut metallic = material.metallic.clamp(0.0, 1.0);
    let mut roughness = material.roughness.clamp(0.06, 0.99);
    let mut ao = 1.0f32;
    if let Some(orm) = &textures.orm {
        let s = sample_tex_bilinear(orm, uv);
        ao = s.x.clamp(0.2, 1.0);
        roughness = (roughness * s.y).clamp(0.06, 0.99);
        metallic = (metallic * s.z).clamp(0.0, 1.0);
    }

    let ndotv = n.dot(v).max(1e-4);
    let f0 = Vec3::splat(0.04).lerp(albedo, metallic);
    let kd_base = (1.0 - metallic) * albedo / std::f32::consts::PI;

    let mut direct = Vec3::ZERO;
    for (l_dir, l_col) in [
        (rig.key_dir, rig.key_col),
        (rig.fill_dir, rig.fill_col),
        (rig.rim_dir, rig.rim_col),
    ] {
        let ndotl = n.dot(l_dir);
        if material.shading == ShadingModel::TOON {
            let band = ((ndotl * 0.5 + 0.5) * 3.0).floor() / 3.0;
            let smooth = (ndotl.max(0.0) * 0.45 + band * 0.55).clamp(0.08, 1.0);
            direct += albedo * l_col * (smooth * 0.36);
            continue;
        }
        if ndotl <= 0.0 {
            if material.shading == ShadingModel::FOLIAGE {
                let wrap = (-ndotl).max(0.0) * 0.25;
                direct += kd_base * l_col * wrap;
            }
            continue;
        }
        let h = (v + l_dir).normalize_or(n);
        let ndoth = n.dot(h).max(0.0);
        let vdoth = v.dot(h).max(0.0);

        let a = roughness * roughness;
        let a2 = a * a;
        let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
        let d = a2 / (std::f32::consts::PI * denom * denom).max(1e-5);
        let k = (roughness + 1.0) * (roughness + 1.0) * 0.125;
        let g = (ndotv / (ndotv * (1.0 - k) + k)) * (ndotl / (ndotl * (1.0 - k) + k));
        let f = f0 + (Vec3::ONE - f0) * (1.0 - vdoth).powi(5);
        let spec = (d * g) * f / (4.0 * ndotv * ndotl).max(1e-4);
        let diff = (Vec3::ONE - f) * kd_base;
        direct += (diff + spec) * l_col * ndotl;
    }

    // Procedural studio hemisphere IBL (diffuse + roughness-filtered specular reflection).
    let hemi = (n.y * 0.5 + 0.5).clamp(0.0, 1.0);
    let env_diff = rig.sky_bot.lerp(rig.sky_top, hemi);
    let r_dir = (-v).reflect(n);
    let r_hemi = (r_dir.y * 0.5 + 0.5).clamp(0.0, 1.0);
    let env_spec = rig.sky_bot.lerp(
        rig.sky_top * 1.45,
        r_hemi.powf(1.0 + (1.0 - roughness) * 2.5),
    );
    let fresnel_ibl = f0 + (Vec3::splat(1.0 - roughness).max(f0) - f0) * (1.0 - ndotv).powi(5);
    let ibl = ((1.0 - metallic) * albedo * env_diff
        + fresnel_ibl * env_spec * (1.0 - roughness * 0.55))
        * ao;

    direct + ibl + emissive
}

pub(super) fn eval_uv_checker(uv: Vec2) -> Vec3 {
    let u = (uv.x.rem_euclid(1.0) * 8.0).floor() as i32;
    let v = (uv.y.rem_euclid(1.0) * 8.0).floor() as i32;
    let odd = (u + v) & 1 != 0;
    let base = if odd {
        Vec3::new(0.82, 0.86, 0.90)
    } else {
        Vec3::new(0.18, 0.24, 0.34)
    };
    Vec3::new(
        base.x * (0.65 + 0.35 * uv.x.rem_euclid(1.0)),
        base.y * (0.65 + 0.35 * uv.y.rem_euclid(1.0)),
        base.z,
    )
}

pub(super) fn sample_tex_bilinear(tex: &TextureAsset, uv: Vec2) -> Vec4 {
    if tex.width == 0 || tex.height == 0 || tex.rgba8.len() < (tex.width * tex.height * 4) as usize
    {
        return Vec4::ONE;
    }
    let u = uv.x.rem_euclid(1.0) * tex.width as f32 - 0.5;
    let v = uv.y.rem_euclid(1.0) * tex.height as f32 - 0.5;
    let x0 = u.floor() as i32;
    let y0 = v.floor() as i32;
    let fx = u - x0 as f32;
    let fy = v - y0 as f32;
    let w = tex.width as i32;
    let h = tex.height as i32;
    let fetch = |x: i32, y: i32| -> Vec4 {
        let xi = x.rem_euclid(w) as usize;
        let yi = y.rem_euclid(h) as usize;
        let i = (yi * tex.width as usize + xi) * 4;
        let a = tex.rgba8[i + 3] as f32 * (1.0 / 255.0);
        if tex.srgb {
            Vec4::new(
                crate::bcn::srgb_u8_to_linear(tex.rgba8[i]),
                crate::bcn::srgb_u8_to_linear(tex.rgba8[i + 1]),
                crate::bcn::srgb_u8_to_linear(tex.rgba8[i + 2]),
                a,
            )
        } else {
            Vec4::new(
                tex.rgba8[i] as f32 * (1.0 / 255.0),
                tex.rgba8[i + 1] as f32 * (1.0 / 255.0),
                tex.rgba8[i + 2] as f32 * (1.0 / 255.0),
                a,
            )
        }
    };
    let c00 = fetch(x0, y0);
    let c10 = fetch(x0 + 1, y0);
    let c01 = fetch(x0, y0 + 1);
    let c11 = fetch(x0 + 1, y0 + 1);
    c00.lerp(c10, fx).lerp(c01.lerp(c11, fx), fy)
}

#[inline]
pub(super) fn aces_tonemap(x: Vec3) -> Vec3 {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    ((x * (a * x + Vec3::splat(b))) / (x * (c * x + Vec3::splat(d)) + Vec3::splat(e)))
        .clamp(Vec3::ZERO, Vec3::ONE)
}

#[inline]
pub(super) fn linear_to_bgra(c: Vec3) -> [u8; 4] {
    [
        crate::bcn::linear_to_srgb_u8(c.z),
        crate::bcn::linear_to_srgb_u8(c.y),
        crate::bcn::linear_to_srgb_u8(c.x),
        255,
    ]
}

#[inline]
pub(super) fn linear_from_bgra(p: [u8; 4]) -> Vec3 {
    Vec3::new(
        crate::bcn::srgb_u8_to_linear(p[2]),
        crate::bcn::srgb_u8_to_linear(p[1]),
        crate::bcn::srgb_u8_to_linear(p[0]),
    )
}
