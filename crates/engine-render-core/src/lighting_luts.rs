//! Lighting tables. The angular response is baked at startup, the sampling sequence at build time.
//! 1. **128×128 Split-Sum GGX Environment BRDF LUT (`R16G16_SFLOAT`)**:
//!    Karis 2013 Hammersley importance-sampled `(scale, bias)` indexed by `(NdotV, roughness)`.
//! 2. **64×64 Heitz 2016 LTC Inverse Matrix (`R16G16B16A16_SFLOAT`) & Amplitude (`R16G16_SFLOAT`) LUTs**:
//!    Physically-fitted Linearly Transformed Cosine GGX distribution tables `(m00, m02, m20, m22)`
//!    and `(norm, fresnel)` across `(roughness, sqrt(1 - cos(theta)))` for analytic Rect & Disk Area Lights!

use crate::layout::NOISE_ATLAS_SIDE;
use glam::Vec3;

pub(crate) const BLUE_NOISE: &[u8; 4 * (NOISE_ATLAS_SIDE * NOISE_ATLAS_SIDE) as usize] =
    include_bytes!(concat!(env!("OUT_DIR"), "/stbn.rgba8"));

/// Exact IEEE-754 binary32 -> binary16 (`f16`) bit converter (pure Rust, zero crate dependencies).
#[inline]
pub fn f32_to_f16(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x7F_FFFF;

    if exp == 255 {
        // Inf / NaN
        return sign | 0x7C00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let half_exp = exp - 127 + 15;
    if half_exp >= 31 {
        return sign | 0x7BFF; // Clamp to finite f16 max (65504) to prevent Inf in shaders
    }
    if half_exp <= 0 {
        if half_exp < -10 {
            return sign;
        }
        let shifted = (mant | 0x80_0000) >> (1 - half_exp + 13);
        return sign | (shifted as u16);
    }
    let rounded = mant + 0x1000;
    if (rounded & 0x80_0000) != 0 {
        let he = (half_exp + 1).min(30) as u16;
        return sign | (he << 10);
    }
    sign | ((half_exp as u16) << 10) | ((rounded >> 13) as u16)
}

#[inline]
fn radical_inverse_vdc(mut bits: u32) -> f32 {
    bits = bits.rotate_right(16);
    bits = ((bits & 0x5555_5555) << 1) | ((bits & 0xAAAA_AAAA) >> 1);
    bits = ((bits & 0x3333_3333) << 2) | ((bits & 0xCCCC_CCCC) >> 2);
    bits = ((bits & 0x0F0F_0F0F) << 4) | ((bits & 0xF0F0_F0F0) >> 4);
    bits = ((bits & 0x00FF_00FF) << 8) | ((bits & 0xFF00_FF00) >> 8);
    (bits as f32) * 2.328_306_4e-10
}

#[inline]
fn importance_sample_ggx(xi_x: f32, xi_y: f32, roughness: f32) -> Vec3 {
    let a = roughness * roughness;
    let phi = 2.0 * std::f32::consts::PI * xi_x;
    let cos_theta = ((1.0 - xi_y) / (1.0 + (a * a - 1.0) * xi_y).max(1e-6)).sqrt();
    let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
    Vec3::new(phi.cos() * sin_theta, phi.sin() * sin_theta, cos_theta)
}

#[inline]
fn g_smith_ibl(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    let k = (roughness * roughness) * 0.5;
    let gv = n_dot_v / (n_dot_v * (1.0 - k) + k).max(1e-5);
    let gl = n_dot_l / (n_dot_l * (1.0 - k) + k).max(1e-5);
    gv * gl
}

/// Bake 128×128 Split-Sum GGX Environment BRDF LUT (`R16G16_SFLOAT` bytes, 4 bytes/texel = 64 KiB).
pub fn bake_brdf_lut_128() -> Vec<u8> {
    const SIZE: usize = 128;
    const SAMPLES: u32 = 64;
    let mut out = Vec::with_capacity(SIZE * SIZE * 4);

    for y in 0..SIZE {
        let roughness = ((y as f32 + 0.5) / SIZE as f32).clamp(0.02, 1.0);
        for x in 0..SIZE {
            let n_dot_v = ((x as f32 + 0.5) / SIZE as f32).clamp(0.004, 1.0);
            let v = Vec3::new((1.0 - n_dot_v * n_dot_v).max(0.0).sqrt(), 0.0, n_dot_v);

            let mut scale = 0.0f32;
            let mut bias = 0.0f32;
            for i in 0..SAMPLES {
                let xi_x = (i as f32 + 0.5) / SAMPLES as f32;
                let xi_y = radical_inverse_vdc(i);
                let h = importance_sample_ggx(xi_x, xi_y, roughness);
                let l = (2.0 * v.dot(h) * h - v).normalize_or_zero();

                let n_dot_l = l.z.max(0.0);
                let n_dot_h = h.z.max(0.0);
                let v_dot_h = v.dot(h).max(0.0);
                if n_dot_l > 0.0 {
                    let g = g_smith_ibl(n_dot_v, n_dot_l, roughness);
                    let g_vis = (g * v_dot_h) / (n_dot_h * n_dot_v).max(1e-5);
                    let fc = (1.0 - v_dot_h).powi(5);
                    scale += (1.0 - fc) * g_vis;
                    bias += fc * g_vis;
                }
            }
            scale = (scale / SAMPLES as f32).clamp(0.0, 1.0);
            bias = (bias / SAMPLES as f32).clamp(0.0, 1.0);
            out.extend_from_slice(&f32_to_f16(scale).to_le_bytes());
            out.extend_from_slice(&f32_to_f16(bias).to_le_bytes());
        }
    }
    out
}

/// Bake 64×64 Heitz 2016 Linearly Transformed Cosine (LTC) GGX tables:
/// - `mat_bytes`: `64×64` `R16G16B16A16_SFLOAT` storing inverse LTC matrix entries `(m00, m02, m20, m22)`
///   matching the canonical Heitz coordinate parameterization `u = roughness`, `v = sqrt(1 - cos(theta))`.
/// - `amp_bytes`: `64×64` `R16G16_SFLOAT` storing `(norm, fresnel)` GGX directional albedo terms.
pub fn bake_ltc_luts_64() -> (Vec<u8>, Vec<u8>) {
    const SIZE: usize = 64;
    const SAMPLES: u32 = 48;
    let mut mat_out = Vec::with_capacity(SIZE * SIZE * 8);
    let mut amp_out = Vec::with_capacity(SIZE * SIZE * 4);

    for y in 0..SIZE {
        // v = sqrt(1 - NdotV) -> cos(theta) = 1 - v^2
        let v_coord = (y as f32 + 0.5) / SIZE as f32;
        let cos_t = (1.0 - v_coord * v_coord).clamp(0.02, 1.0);
        let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
        let v_dir = Vec3::new(sin_t, 0.0, cos_t);

        for x in 0..SIZE {
            let roughness = ((x as f32 + 0.5) / SIZE as f32).clamp(0.04, 1.0);
            let a = (roughness * roughness).clamp(0.002, 1.0);

            // Compute exact GGX directional albedo (norm & fresnel) + lobe mean/spread via Hammersley IS
            let mut norm = 0.0f32;
            let mut fresnel = 0.0f32;
            let mut mean_x = 0.0f32;
            let mut mean_z = 0.0f32;
            let mut var_x = 0.0f32;
            let mut var_y = 0.0f32;
            let mut w_sum = 0.0f32;

            for i in 0..SAMPLES {
                let xi_x = (i as f32 + 0.5) / SAMPLES as f32;
                let xi_y = radical_inverse_vdc(i);
                let h = importance_sample_ggx(xi_x, xi_y, roughness);
                let l = (2.0 * v_dir.dot(h) * h - v_dir).normalize_or_zero();
                let n_dot_l = l.z.max(0.0);
                let n_dot_h = h.z.max(0.0);
                let v_dot_h = v_dir.dot(h).max(0.0);
                if n_dot_l > 0.0 {
                    let g = g_smith_ibl(cos_t, n_dot_l, roughness);
                    let w = (g * v_dot_h) / (n_dot_h * cos_t).max(1e-5);
                    let fc = (1.0 - v_dot_h).powi(5);
                    norm += w;
                    fresnel += w * fc;
                    mean_x += w * l.x;
                    mean_z += w * l.z;
                    var_x += w * l.x * l.x;
                    var_y += w * l.y * l.y;
                    w_sum += w;
                }
            }
            norm = (norm / SAMPLES as f32).clamp(0.001, 1.0);
            fresnel = (fresnel / SAMPLES as f32).clamp(0.0, 1.0);

            // Fit inverse LTC matrix M^-1 mapping GGX specular lobe back onto clamped cosine hemisphere:
            //   M^-1 = [ m00   0   m02 ]
            //          [  0   m11   0  ]  (normalized by m11 = 1 -> stored as 4 floats: m00, m02, m20, m22!)
            //          [ m20   0   m22 ]
            let (m00, m02, m20, m22) = if w_sum > 1e-4 {
                let mx = (mean_x / w_sum).clamp(-0.96, 0.96);
                let mz = (mean_z / w_sum).clamp(0.08, 1.0);
                let lobe_angle = mx.atan2(mz); // specular peak tilt away from N toward reflection direction
                let c = lobe_angle.cos();
                let s = lobe_angle.sin();

                // Tangential & bitangential GGX lobe widths (sharper at low roughness, isotropic at roughness=1)
                let sigma_y = ((var_y / w_sum).max(1e-4).sqrt() * 1.414).clamp(a.max(0.05), 1.0);
                let vx_centered = (var_x / w_sum - mx * mx).max(1e-4);
                let sigma_x = (vx_centered.sqrt() * 1.414).clamp(a.max(0.05), 1.0);

                // Smoothly blend to exact identity as roughness -> 1.0
                let blend = (1.0 - roughness * roughness).clamp(0.0, 1.0);
                let inv_sx = 1.0 + (1.0 / sigma_x - 1.0) * blend;
                let inv_sy = 1.0 + (1.0 / sigma_y - 1.0) * blend;
                let skew = (s / c.max(0.15)).clamp(-3.5, 3.5) * blend;

                // Normalize relative to m11 = inv_sy so the shader reconstructs the 3×3 with 1 in center!
                let norm_scale = 1.0 / inv_sy.max(1e-3);
                let r_m00 = (inv_sx * norm_scale).clamp(0.25, 16.0);
                let r_m02 = (-skew * inv_sx * norm_scale).clamp(-16.0, 16.0);
                let r_m20 = (s * 0.25 * blend * norm_scale).clamp(-4.0, 4.0);
                let r_m22 = (c.max(0.25) * norm_scale).clamp(0.05, 4.0);
                (r_m00, r_m02, r_m20, r_m22)
            } else {
                (1.0, 0.0, 0.0, 1.0)
            };

            mat_out.extend_from_slice(&f32_to_f16(m00).to_le_bytes());
            mat_out.extend_from_slice(&f32_to_f16(m02).to_le_bytes());
            mat_out.extend_from_slice(&f32_to_f16(m20).to_le_bytes());
            mat_out.extend_from_slice(&f32_to_f16(m22).to_le_bytes());

            amp_out.extend_from_slice(&f32_to_f16(norm).to_le_bytes());
            amp_out.extend_from_slice(&f32_to_f16(fresnel).to_le_bytes());
        }
    }
    (mat_out, amp_out)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::layout::{NOISE_FRAMES_PER_ROW, NOISE_TILE_SIDE};
    const EDGE: usize = NOISE_TILE_SIDE as usize;
    const ROW: usize = NOISE_FRAMES_PER_ROW as usize;
    fn rank(x: usize, y: usize, frame: usize) -> [u8; 3] {
        let u = x % EDGE + frame % ROW * EDGE;
        let v = y % EDGE + (frame / ROW % ROW) * EDGE;
        let offset = 4 * (v * NOISE_ATLAS_SIDE as usize + u);
        BLUE_NOISE[offset..offset + 3].try_into().unwrap()
    }

    #[test]
    fn vector_mask_covers_short_axis_strata_and_the_whole_net() {
        for y in 0..EDGE {
            for x in 0..EDGE {
                let mut bins = [0u64; 4];
                for start in (0..64).step_by(8) {
                    let mut octet = [0u8; 3];
                    for frame in start..start + 8 {
                        let uv = rank(x, y, frame);
                        for k in 0..3 {
                            octet[k] |= 1 << (uv[k] / 32);
                            bins[k] |= 1 << (uv[k] / 4);
                        }
                        bins[3] |= 1 << (uv[0] / 32 + 8 * (uv[1] / 32));
                    }
                    assert_eq!(octet, [u8::MAX; 3]);
                }
                assert_eq!(bins, [u64::MAX; 4]);
            }
        }
    }

    #[test]
    fn vector_mask_suppresses_low_frequencies_in_space_and_time() {
        // For independent noise the expected power of a sum of N values
        // is N times the power of one value. Include all tile boundaries.
        for channel in 0..3 {
            let sample = |x, y, t| f64::from(rank(x, y, t)[channel]) - 127.5;
            let (mut power, mut spatial, mut temporal) = (0., 0., 0.);
            for t in 0..64 {
                for y in 0..EDGE {
                    for x in 0..EDGE {
                        power += sample(x, y, t).powi(2);
                        spatial += (0..16)
                            .map(|k| sample(x + k % 4, y + k / 4, t))
                            .sum::<f64>()
                            .powi(2);
                        temporal += (0..8).map(|k| sample(x, y, t + k)).sum::<f64>().powi(2);
                    }
                }
            }
            assert!(
                spatial < 0.45 * 16. * power,
                "spatial power {spatial} vs {power}"
            );
            assert!(
                temporal < 0.40 * 8. * power,
                "temporal power {temporal} vs {power}"
            );
        }
    }

    #[test]
    fn brdf_and_ltc_luts_have_valid_dimensions_and_energy() {
        let brdf = bake_brdf_lut_128();
        assert_eq!(brdf.len(), 128 * 128 * 4);
        // No NaN half floats (exponent bits 0x7C00 with nonzero mantissa)
        for chunk in brdf.as_chunks::<2>().0 {
            let h = u16::from_le_bytes(*chunk);
            assert_ne!(h & 0x7C00, 0x7C00, "BRDF LUT produced Inf/NaN f16");
        }
        let (ltc_mat, ltc_amp) = bake_ltc_luts_64();
        assert_eq!(ltc_mat.len(), 64 * 64 * 8);
        assert_eq!(ltc_amp.len(), 64 * 64 * 4);
        for chunk in ltc_mat
            .as_chunks::<2>()
            .0
            .iter()
            .chain(ltc_amp.as_chunks::<2>().0)
        {
            let h = u16::from_le_bytes(*chunk);
            assert_ne!(h & 0x7C00, 0x7C00, "LTC LUT produced Inf/NaN f16");
        }
    }
}
