//! Procedural painterly 2D textures for the stylized Diving Bell Meadow scene:
//! - Rusted modular metal atlas (`T_Metal_BC`-inspired painterly blotches, seams, rivets)
//! - Weathered yellow triangle warning sign (`!`)
//! - Weathered circular red no-pedestrians sign
//! - Alpha-cutout diamond chain-link wire mesh fence
//! - Nine-petal organic scalloped SDF foliage cluster cutout (`Meadow_LeafCluster_SDF`)

use crate::lerp3;
use engine_assets::TextureAsset;

#[inline]
fn hash2(x: i32, y: i32) -> f32 {
    let mut n = (x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263)) as u32;
    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    n ^= n >> 16;
    (n & 0x00FF_FFFF) as f32 / 16_777_216.0
}

fn value_noise(x: f32, y: f32) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let a = hash2(ix, iy);
    let b = hash2(ix + 1, iy);
    let c = hash2(ix, iy + 1);
    let d = hash2(ix + 1, iy + 1);
    (a + (b - a) * ux) + ((c + (d - c) * ux) - (a + (b - a) * ux)) * uy
}

fn fbm(mut x: f32, mut y: f32) -> f32 {
    let mut v = 0.0;
    let mut a = 0.5;
    for _ in 0..4 {
        v += a * value_noise(x, y);
        x = x * 2.03 + 11.7;
        y = y * 2.03 + 23.1;
        a *= 0.5;
    }
    v
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Painterly Substance-Designer-inspired weathered rust metal hull texture (512×512).
/// Broad brushwork rust blotches, riveted hull panel seams, vertical rainwater streaks,
/// and subtle warm-to-cool patina matching the tilted Diving Bell in `BV1FHCczFEpZ`.
pub fn build_rusted_metal_texture() -> TextureAsset {
    let w = 512u32;
    let h = 512u32;
    let mut rgba8 = vec![0u8; (w * h * 4) as usize];

    let c_base_rust = [0.44, 0.27, 0.21];
    let c_warm_rust = [0.60, 0.34, 0.22];
    let c_dark_oxide = [0.24, 0.16, 0.14];
    let c_pale_patina = [0.56, 0.44, 0.39];

    for y in 0..h {
        let v = y as f32 / h as f32;
        for x in 0..w {
            let u = x as f32 / w as f32;
            // Broad painterly brush blotches (low-frequency FBM)
            let blotch = fbm(u * 5.0 + 1.3, v * 5.0 + 2.7);
            let streak = fbm(u * 18.0, v * 3.5 + 8.0);
            let micro = value_noise(u * 38.0, v * 38.0);

            let mut col = lerp3(c_dark_oxide, c_base_rust, (blotch * 1.35).clamp(0.0, 1.0));
            col = lerp3(col, c_warm_rust, ((blotch - 0.42) * 2.2).clamp(0.0, 1.0));
            col = lerp3(col, c_pale_patina, ((streak - 0.56) * 2.1).clamp(0.0, 0.65));

            // Hull panel seams: 4 horizontal rings, 8 vertical plates
            let pu = (u * 8.0).fract();
            let pv = (v * 4.0).fract();
            let seam_u = pu.min(1.0 - pu);
            let seam_v = pv.min(1.0 - pv);
            let seam = (seam_u * 64.0).min(seam_v * 48.0).clamp(0.0, 1.0);
            let edge_wear = ((1.0 - seam) * 0.4 + (micro - 0.5) * 0.12).clamp(0.0, 1.0);
            col = lerp3(c_dark_oxide, col, 0.45 + 0.55 * seam);

            // Rivet rows flanking panel seams
            let r_u = ((u * 64.0).fract() - 0.5).abs();
            let r_v = ((v * 32.0).fract() - 0.5).abs();
            let near_h_seam = (seam_v - 0.045).abs() < 0.022;
            let near_v_seam = (seam_u - 0.05).abs() < 0.025;
            if (near_h_seam && (r_u * r_u + ((seam_v - 0.045) * 26.0).powi(2)) < 0.055)
                || (near_v_seam && (r_v * r_v + ((seam_u - 0.05) * 32.0).powi(2)) < 0.055)
            {
                col = lerp3(col, c_pale_patina, 0.55);
            } else if edge_wear > 0.35 && seam > 0.45 {
                col = lerp3(col, c_warm_rust, 0.25);
            }

            // Subtle vertical darkening near hull skirt base
            let base_ao = 0.72 + 0.28 * (v * 1.4).clamp(0.0, 1.0);
            let idx = ((y * w + x) * 4) as usize;
            rgba8[idx] = to_u8(col[0] * base_ao);
            rgba8[idx + 1] = to_u8(col[1] * base_ao);
            rgba8[idx + 2] = to_u8(col[2] * base_ao);
            rgba8[idx + 3] = 255;
        }
    }

    TextureAsset {
        name: "Meadow_DivingBell_Metal".into(),
        width: w,
        height: h,
        srgb: true,
        rgba8,
    }
}

/// Weathered bright yellow triangle warning sign (`!`) with painted rust chips (256×256).
pub fn build_warning_sign_texture() -> TextureAsset {
    let w = 256u32;
    let h = 256u32;
    let mut rgba8 = vec![0u8; (w * h * 4) as usize];

    for y in 0..h {
        let v = y as f32 / h as f32; // 0 top -> 1 bottom
        for x in 0..w {
            let u = x as f32 / w as f32;
            // Equilateral triangle centered in UV: apex at (0.5, 0.06), base at y = 0.92
            let dy = (v - 0.06) / 0.86;
            let half_w = dy * 0.46;
            let inside = (0.0..=1.0).contains(&dy) && (u - 0.5).abs() <= half_w;
            let idx = ((y * w + x) * 4) as usize;
            if !inside {
                rgba8[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let edge_side = (half_w - (u - 0.5).abs()) * 0.88;
            let edge_bot = 1.0 - dy;
            let border = edge_side.min(edge_bot * 0.52);

            let grime = fbm(u * 10.0 + 3.0, v * 10.0 + 5.0);
            let mut col = [0.95, 0.78, 0.16]; // Warm stylized caution yellow
            if border < 0.048 {
                col = [0.16, 0.13, 0.12]; // Dark painted border
            }
            // Bold exclamation mark `!`
            let cx = (u - 0.5).abs();
            let bar = v > 0.34 && v < 0.67 && cx < 0.046 * (1.0 - (v - 0.34) * 0.55);
            let dot = ((u - 0.5).powi(2) + (v - 0.77).powi(2)).sqrt() < 0.044;
            if bar || dot {
                col = [0.14, 0.11, 0.10];
            }
            // Painterly rust chips along edges
            if border < 0.08 && grime > 0.62 {
                col = lerp3(col, [0.46, 0.24, 0.16], ((grime - 0.62) * 3.2).clamp(0.0, 0.85));
            }
            let patina = 0.88 + 0.18 * (grime - 0.5);
            rgba8[idx] = to_u8(col[0] * patina);
            rgba8[idx + 1] = to_u8(col[1] * patina);
            rgba8[idx + 2] = to_u8(col[2] * patina);
            rgba8[idx + 3] = 255;
        }
    }

    TextureAsset {
        name: "Meadow_WarningSign_Exclaim".into(),
        width: w,
        height: h,
        srgb: true,
        rgba8,
    }
}

/// Weathered circular red "No Pedestrians" sign (256×256) matching the lower right foreground sign.
pub fn build_no_walk_sign_texture() -> TextureAsset {
    let w = 256u32;
    let h = 256u32;
    let mut rgba8 = vec![0u8; (w * h * 4) as usize];

    for y in 0..h {
        let v = y as f32 / h as f32;
        for x in 0..w {
            let u = x as f32 / w as f32;
            let px = u * 2.0 - 1.0;
            let py = v * 2.0 - 1.0;
            let r = (px * px + py * py).sqrt();
            let idx = ((y * w + x) * 4) as usize;
            if r > 0.96 {
                rgba8[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let grime = fbm(u * 9.0 + 7.2, v * 9.0 + 1.5);
            let mut col = [0.92, 0.90, 0.86]; // Off-white painted plate

            // Simple stylized walking pedestrian silhouette inside circle
            let head = ((px - 0.02).powi(2) + (py + 0.42).powi(2)).sqrt() < 0.11;
            let torso = px.abs() < 0.10 && py > -0.30 && py < 0.14;
            let leg_l = ((px + 0.14 * ((py - 0.10) / 0.45)).abs() < 0.065) && (0.08..0.56).contains(&py);
            let leg_r = ((px - 0.18 * ((py - 0.10) / 0.45)).abs() < 0.065) && (0.08..0.56).contains(&py);
            let arm_l = ((py + 0.14) - (px + 0.04) * 0.7).abs() < 0.06 && px > -0.30 && px < 0.02;
            let arm_r = ((py + 0.14) + (px - 0.04) * 0.6).abs() < 0.06 && px > -0.02 && px < 0.30;
            if head || torso || leg_l || leg_r || arm_l || arm_r {
                col = [0.16, 0.15, 0.16];
            }

            // Thick red prohibition ring + diagonal slash
            let red_ring = r > 0.74;
            let red_slash = (px - py).abs() < 0.105 && r < 0.80;
            if red_ring || red_slash {
                col = [0.76, 0.18, 0.16];
            }

            // Weathering rust specks around rim
            if r > 0.72 && grime > 0.60 {
                col = lerp3(col, [0.42, 0.24, 0.18], ((grime - 0.60) * 2.8).clamp(0.0, 0.8));
            }
            let shade = 0.88 + 0.18 * (grime - 0.5);
            rgba8[idx] = to_u8(col[0] * shade);
            rgba8[idx + 1] = to_u8(col[1] * shade);
            rgba8[idx + 2] = to_u8(col[2] * shade);
            rgba8[idx + 3] = 255;
        }
    }

    TextureAsset {
        name: "Meadow_WarningSign_NoWalk".into(),
        width: w,
        height: h,
        srgb: true,
        rgba8,
    }
}

/// Crisp alpha-cutout diamond chain-link wire fence texture (256×256).
pub fn build_chainlink_fence_texture() -> TextureAsset {
    let w = 256u32;
    let h = 256u32;
    let mut rgba8 = vec![0u8; (w * h * 4) as usize];

    for y in 0..h {
        let v = y as f32 / h as f32;
        for x in 0..w {
            let u = x as f32 / w as f32;
            // Tiled 45-degree diamond lattice
            let s = 10.0;
            let d1 = ((u + v) * s).fract();
            let d2 = ((u - v + 10.0) * s).fract();
            let w1 = d1.min(1.0 - d1);
            let w2 = d2.min(1.0 - d2);
            let wire = w1.min(w2);
            let idx = ((y * w + x) * 4) as usize;
            if wire < 0.115 {
                let rust = value_noise(u * 14.0, v * 14.0);
                let col = lerp3([0.34, 0.36, 0.39], [0.48, 0.30, 0.22], (rust - 0.45).clamp(0.0, 1.0));
                rgba8[idx] = to_u8(col[0]);
                rgba8[idx + 1] = to_u8(col[1]);
                rgba8[idx + 2] = to_u8(col[2]);
                rgba8[idx + 3] = 255;
            } else {
                rgba8[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    TextureAsset {
        name: "Meadow_Chainlink_Fence".into(),
        width: w,
        height: h,
        srgb: true,
        rgba8,
    }
}

/// Painterly scalloped multi-leaf foliage cluster SDF cutout texture (256×256 RGBA8)
/// directly mirroring UE5 `MI_TreeB_Leaf`'s `SDF Mask` (`Edge Threshold ~0.48`)!
/// RGB carries soft painterly inner-cluster tonal variation (`0.68..1.0`) so `MaterialAsset::base_color`
/// drives smooth Summer -> Autumn hues while Alpha carves fluffy organic leaf rosettes!
pub fn build_leaf_cluster_alpha_texture() -> TextureAsset {
    let w = 256u32;
    let h = 256u32;
    let mut rgba8 = vec![0u8; (w * h * 4) as usize];

    // 9 overlapping painterly foliage petals arranged as a lush scalloped Ghibli bush cluster
    let petals: &[(f32, f32, f32, f32, f32)] = &[
        (0.00, 0.02, 0.42, 0.38, 0.0),
        (-0.34, 0.16, 0.34, 0.28, 0.4),
        (0.35, 0.14, 0.34, 0.28, -0.4),
        (-0.24, -0.28, 0.32, 0.26, -0.5),
        (0.28, -0.26, 0.33, 0.26, 0.5),
        (0.02, 0.38, 0.31, 0.25, 0.1),
        (-0.44, -0.10, 0.26, 0.22, 0.2),
        (0.45, -0.06, 0.27, 0.22, -0.2),
        (-0.04, -0.40, 0.28, 0.22, 0.0),
    ];

    for y in 0..h {
        let py = (y as f32 / h as f32) * 2.0 - 1.0;
        for x in 0..w {
            let px = (x as f32 / w as f32) * 2.0 - 1.0;
            let mut sdf = -1.0_f32;
            let mut best_petal = 0usize;
            for (pi, &(cx, cy, rx, ry, ang)) in petals.iter().enumerate() {
                let dx = px - cx;
                let dy = py - cy;
                let (s, c) = ang.sin_cos();
                let lx = (dx * c - dy * s) / rx;
                let ly = (dx * s + dy * c) / ry;
                let d = 1.0 - (lx * lx + ly * ly).sqrt();
                if d > sdf {
                    sdf = d;
                    best_petal = pi;
                }
            }
            // Organic hand-painted brush scallop along petal silhouettes
            let brush = fbm(px * 4.5 + 3.2, py * 4.5 + 7.8) - 0.5;
            let val = sdf + brush * 0.22;
            let alpha = ((val + 0.08) / 0.16).clamp(0.0, 1.0);
            // Soft painterly petal tonal variation (outer sunlit petals brighter, core slightly deeper)
            let radial_hi = (0.72 + 0.28 * ((px * px + py * py).sqrt().min(1.0))).clamp(0.70, 1.0);
            let petal_var = 0.86 + 0.14 * ((best_petal as f32 * 1.618).fract());
            let top_lit = (0.85 + 0.18 * (-py * 0.5 + 0.5)).clamp(0.74, 1.0);
            let shade = (radial_hi * petal_var * top_lit + brush * 0.10).clamp(0.55, 1.0);

            let idx = ((y * w + x) * 4) as usize;
            rgba8[idx] = to_u8(shade);
            rgba8[idx + 1] = to_u8(shade);
            rgba8[idx + 2] = to_u8(shade);
            rgba8[idx + 3] = to_u8(alpha);
        }
    }

    TextureAsset {
        name: "Meadow_LeafCluster_SDF".into(),
        width: w,
        height: h,
        srgb: true,
        rgba8,
    }
}

/// Periodic value noise seamlessly tileable across `[0, period)` in both axes.
fn periodic_noise(x: f32, y: f32, period: i32) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let wrap = |i: i32| i.rem_euclid(period);
    let a = hash2(wrap(ix), wrap(iy));
    let b = hash2(wrap(ix + 1), wrap(iy));
    let c = hash2(wrap(ix), wrap(iy + 1));
    let d = hash2(wrap(ix + 1), wrap(iy + 1));
    (a + (b - a) * ux) + ((c + (d - c) * ux) - (a + (b - a) * ux)) * uy
}

/// Seamless tileable linear 256×256 stylized boulder heightmap (`srgb: false`) for UE6 Nanite
/// Tessellation texture displacement (`MaterialFlags::TESSELLATE_HEIGHT_MAP`).
/// Fades smoothly toward neutral `0.5` near poles (`v -> 0, 1`) so spherical UV poles remain watertight.
pub fn build_rock_displacement_texture() -> TextureAsset {
    let w = 256u32;
    let h = 256u32;
    let mut rgba8 = vec![0u8; (w * h * 4) as usize];

    for y in 0..h {
        let v = y as f32 / h as f32;
        let pole_d = v.min(1.0 - v);
        let pole_t = (pole_d / 0.12).clamp(0.0, 1.0);
        let pole_fade = pole_t * pole_t * (3.0 - 2.0 * pole_t);
        for x in 0..w {
            let u = x as f32 / w as f32;
            // Multi-octave tileable ridged stone strata + broad rock chunks
            let r1 = 1.0 - (periodic_noise(u * 4.0, v * 4.0, 4) * 2.0 - 1.0).abs();
            let r2 = 1.0 - (periodic_noise(u * 8.0, v * 8.0, 8) * 2.0 - 1.0).abs();
            let r3 = periodic_noise(u * 16.0, v * 16.0, 16);
            let raw = (r1 * r1 * 0.58 + r2 * r2 * 0.28 + r3 * 0.14).clamp(0.0, 1.0);
            let height = 0.5 + (raw - 0.5) * pole_fade;
            let q = to_u8(height);
            let idx = ((y * w + x) * 4) as usize;
            rgba8[idx] = q;
            rgba8[idx + 1] = q;
            rgba8[idx + 2] = q;
            rgba8[idx + 3] = 255;
        }
    }

    TextureAsset {
        name: "Meadow_Boulder_HeightDisp".into(),
        width: w,
        height: h,
        srgb: false,
        rgba8,
    }
}
