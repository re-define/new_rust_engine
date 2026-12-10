//! Pure-Rust Linear-Space Mipmap Generator + Hardware Block Compressor (BC7 Mode-6 & BC5)
//! + Content-Addressed `.vtex` Offline Disk Cache.
//!
//! Eliminates uncompressed `RGBA8` VRAM bloat (4× VRAM & bandwidth reduction on diffuse/ORM
//! via `VK_FORMAT_BC7_SRGB_BLOCK` / `VK_FORMAT_BC7_UNORM_BLOCK`, and 4× reduction on normal
//! maps via 2-channel `VK_FORMAT_BC5_UNORM_BLOCK` with analytic `z = sqrt(1 - x² - y²)`).
//! Also fixes gamma-incorrect GPU hardware box blits by generating every mip level in true
//! linear radiance space (and re-normalizing normal-map mips!).

use crate::types::TextureAsset;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

pub const VTEX_MAGIC: [u8; 4] = *b"VTEX";
pub const VTEX_VERSION: u32 = 1;

/// Physical GPU block format chosen for a compressed `TextureAsset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum CompressedFormat {
    Rgba8Unorm = 0,
    Bc7Srgb = 1,
    Bc7Unorm = 2,
    Bc5Unorm = 3,
}

impl CompressedFormat {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Rgba8Unorm),
            1 => Some(Self::Bc7Srgb),
            2 => Some(Self::Bc7Unorm),
            3 => Some(Self::Bc5Unorm),
            _ => None,
        }
    }

    pub fn is_bc(&self) -> bool {
        !matches!(self, Self::Rgba8Unorm)
    }
}

#[derive(Clone, Debug)]
pub struct CompressedMipLevel {
    pub width: u32,
    pub height: u32,
    pub byte_offset: u64,
    pub byte_len: u64,
}

#[derive(Clone, Debug)]
pub struct CompressedTexture {
    pub format: CompressedFormat,
    pub width: u32,
    pub height: u32,
    pub mips: Vec<CompressedMipLevel>,
    /// Contiguous packed payload for all mip levels (16-byte aligned per mip).
    pub data: Vec<u8>,
}

// =============================================================================
// Accurate sRGB <-> Linear Conversion LUTs
// =============================================================================

#[inline]
fn srgb_u8_to_linear(v: u8) -> f32 {
    let s = (v as f32) * (1.0 / 255.0);
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb_u8(l: f32) -> u8 {
    let c = l.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Generate a full linear-space (or re-normalized normal-map) RGBA8 mip chain.
pub fn generate_rgba8_mip_chain(
    rgba: &[u8],
    width: u32,
    height: u32,
    is_srgb: bool,
    is_normal_map: bool,
    gen_mips: bool,
) -> Vec<(u32, u32, Vec<u8>)> {
    let mut chain = Vec::new();
    let expected = (width as usize) * (height as usize) * 4;
    let mut cur_w = width.max(1);
    let mut cur_h = height.max(1);
    let mut cur_buf = if rgba.len() >= expected {
        rgba[..expected].to_vec()
    } else {
        let mut padded = vec![255u8; expected];
        padded[..rgba.len()].copy_from_slice(rgba);
        padded
    };
    chain.push((cur_w, cur_h, cur_buf.clone()));
    if !gen_mips {
        return chain;
    }

    // Build sRGB -> linear LUT once for O(1) downsample
    let mut srgb_lut = [0.0f32; 256];
    if is_srgb {
        for (i, slot) in srgb_lut.iter_mut().enumerate() {
            *slot = srgb_u8_to_linear(i as u8);
        }
    }

    while cur_w > 1 || cur_h > 1 {
        let next_w = (cur_w / 2).max(1);
        let next_h = (cur_h / 2).max(1);
        let mut next_buf = vec![0u8; (next_w as usize) * (next_h as usize) * 4];
        for y in 0..next_h {
            let sy0 = (y * 2).min(cur_h - 1);
            let sy1 = (y * 2 + 1).min(cur_h - 1);
            for x in 0..next_w {
                let sx0 = (x * 2).min(cur_w - 1);
                let sx1 = (x * 2 + 1).min(cur_w - 1);
                let idx = [
                    ((sy0 * cur_w + sx0) * 4) as usize,
                    ((sy0 * cur_w + sx1) * 4) as usize,
                    ((sy1 * cur_w + sx0) * 4) as usize,
                    ((sy1 * cur_w + sx1) * 4) as usize,
                ];
                let dst = ((y * next_w + x) * 4) as usize;
                if is_normal_map {
                    let mut nx = 0.0f32;
                    let mut ny = 0.0f32;
                    let mut nz = 0.0f32;
                    for &o in &idx {
                        nx += (cur_buf[o] as f32) * (2.0 / 255.0) - 1.0;
                        ny += (cur_buf[o + 1] as f32) * (2.0 / 255.0) - 1.0;
                        nz += (cur_buf[o + 2] as f32) * (2.0 / 255.0) - 1.0;
                    }
                    let len = (nx * nx + ny * ny + nz * nz).sqrt();
                    if len > 1e-5 {
                        nx /= len;
                        ny /= len;
                        nz /= len;
                    } else {
                        nx = 0.0;
                        ny = 0.0;
                        nz = 1.0;
                    }
                    next_buf[dst] = ((nx * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    next_buf[dst + 1] = ((ny * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    next_buf[dst + 2] = ((nz * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    next_buf[dst + 3] = 255;
                } else if is_srgb {
                    let mut r = 0.0f32;
                    let mut g = 0.0f32;
                    let mut b = 0.0f32;
                    let mut a = 0u32;
                    for &o in &idx {
                        r += srgb_lut[cur_buf[o] as usize];
                        g += srgb_lut[cur_buf[o + 1] as usize];
                        b += srgb_lut[cur_buf[o + 2] as usize];
                        a += cur_buf[o + 3] as u32;
                    }
                    next_buf[dst] = linear_to_srgb_u8(r * 0.25);
                    next_buf[dst + 1] = linear_to_srgb_u8(g * 0.25);
                    next_buf[dst + 2] = linear_to_srgb_u8(b * 0.25);
                    next_buf[dst + 3] = ((a + 2) >> 2) as u8;
                } else {
                    let mut sum = [0u32; 4];
                    for &o in &idx {
                        for c in 0..4 {
                            sum[c] += cur_buf[o + c] as u32;
                        }
                    }
                    for c in 0..4 {
                        next_buf[dst + c] = ((sum[c] + 2) >> 2) as u8;
                    }
                }
            }
        }
        cur_w = next_w;
        cur_h = next_h;
        cur_buf = next_buf;
        chain.push((cur_w, cur_h, cur_buf.clone()));
    }
    chain
}

// =============================================================================
// Khronos Spec-Compliant BC5 (RGTC2) Normal Map Block Compressor (16 B / 4×4)
// =============================================================================

#[inline]
fn encode_bc4_channel(vals: &[u8; 16]) -> [u8; 8] {
    let mut vmin = 255u8;
    let mut vmax = 0u8;
    for &v in vals {
        vmin = vmin.min(v);
        vmax = vmax.max(v);
    }
    if vmin == vmax {
        return [vmax, vmin, 0, 0, 0, 0, 0, 0];
    }
    // Guarantee `a0 > a1` to select the 8-entry full linear ramp (`0..7`).
    let a0 = vmax;
    let a1 = vmin;
    let mut palette = [0i32; 8];
    palette[0] = a0 as i32;
    palette[1] = a1 as i32;
    for i in 2..8 {
        palette[i] = ((8 - i) as i32 * (a0 as i32) + (i - 1) as i32 * (a1 as i32) + 3) / 7;
    }

    let mut bits: u64 = 0;
    for (p, &v) in vals.iter().enumerate() {
        let vi = v as i32;
        let mut best_i = 0u64;
        let mut best_err = i32::MAX;
        for (idx, &cand) in palette.iter().enumerate() {
            let e = (vi - cand).abs();
            if e < best_err {
                best_err = e;
                best_i = idx as u64;
                if e == 0 {
                    break;
                }
            }
        }
        bits |= best_i << (p * 3);
    }
    let b = bits.to_le_bytes();
    [a0, a1, b[0], b[1], b[2], b[3], b[4], b[5]]
}

#[inline]
pub fn encode_bc5_block(block: &[[u8; 4]; 16]) -> [u8; 16] {
    let mut r = [0u8; 16];
    let mut g = [0u8; 16];
    for i in 0..16 {
        r[i] = block[i][0];
        g[i] = block[i][1];
    }
    let br = encode_bc4_channel(&r);
    let bg = encode_bc4_channel(&g);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&br);
    out[8..].copy_from_slice(&bg);
    out
}

pub fn compress_rgba8_to_bc5(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let bx_cnt = width.div_ceil(4);
    let by_cnt = height.div_ceil(4);
    let mut out = Vec::with_capacity((bx_cnt * by_cnt * 16) as usize);
    for by in 0..by_cnt {
        for bx in 0..bx_cnt {
            let mut block = [[128u8, 128, 255, 255]; 16];
            for py in 0..4u32 {
                let sy = (by * 4 + py).min(height - 1);
                for px in 0..4u32 {
                    let sx = (bx * 4 + px).min(width - 1);
                    let off = ((sy * width + sx) * 4) as usize;
                    block[(py * 4 + px) as usize] = [
                        rgba[off],
                        rgba[off + 1],
                        rgba[off + 2],
                        rgba[off + 3],
                    ];
                }
            }
            out.extend_from_slice(&encode_bc5_block(&block));
        }
    }
    out
}

// =============================================================================
// Khronos Spec-Compliant BC7 Mode-6 RGBA Block Compressor (16 B / 4×4)
// Mode 6: 1 subset, 7-bit RGBA endpoints + unique p-bits (effective full 8-bit!),
// 4-bit interpolation indices (anchor pixel 0 uses 3 bits).
// =============================================================================

const BC7_WEIGHTS4: [i32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

#[inline]
fn bc7_quantize_endpoint(ep: [f32; 4]) -> ([u8; 4], u8) {
    // Choose p-bit (0 or 1) that minimizes squared error across all 4 RGBA channels!
    let mut best_p = 0u8;
    let mut best_c = [0u8; 4];
    let mut best_err = f32::INFINITY;
    for p in 0u8..=1u8 {
        let mut c7 = [0u8; 4];
        let mut err = 0.0f32;
        for ch in 0..4 {
            let target = ep[ch].clamp(0.0, 255.0);
            let q = (((target - p as f32) * 0.5).round() as i32).clamp(0, 127) as u8;
            let recon = ((q << 1) | p) as f32;
            let d = target - recon;
            err += d * d;
            c7[ch] = q;
        }
        if err < best_err {
            best_err = err;
            best_p = p;
            best_c = c7;
        }
    }
    (best_c, best_p)
}

#[inline]
fn bc7_pack_mode6(c0: [u8; 4], p0: u8, c1: [u8; 4], p1: u8, idx: [u8; 16]) -> [u8; 16] {
    let mut bits: u128 = 1u128 << 6; // Mode 6: 0b1000000 in bits 0..6
    let mut pos = 7u32;
    for ch in 0..4 {
        bits |= ((c0[ch] & 0x7F) as u128) << pos;
        pos += 7;
        bits |= ((c1[ch] & 0x7F) as u128) << pos;
        pos += 7;
    }
    // pos == 63
    bits |= ((p0 & 1) as u128) << 63;
    bits |= ((p1 & 1) as u128) << 64;
    // Anchor pixel 0: 3 bits (bits 65..67)
    bits |= ((idx[0] & 0x7) as u128) << 65;
    pos = 68;
    for &ix in &idx[1..16] {
        bits |= ((ix & 0xF) as u128) << pos;
        pos += 4;
    }
    bits.to_le_bytes()
}

/// Encode a single 4×4 RGBA8 block into Khronos BC7 Mode 6 (16 bytes) using principal-axis
/// endpoint initialization + 1-pass least-squares endpoint refinement!
pub fn encode_bc7_mode6_block(block: &[[u8; 4]; 16]) -> [u8; 16] {
    // 1. Compute mean & bounding box in 4D RGBA space
    let mut mean = [0.0f32; 4];
    let mut bmin = [255.0f32; 4];
    let mut bmax = [0.0f32; 4];
    for p in block {
        for c in 0..4 {
            let v = p[c] as f32;
            mean[c] += v;
            bmin[c] = bmin[c].min(v);
            bmax[c] = bmax[c].max(v);
        }
    }
    for c in 0..4 {
        mean[c] *= 1.0 / 16.0;
    }

    // Fast path for flat constant block (lossless!)
    if (bmax[0] - bmin[0]) < 0.5
        && (bmax[1] - bmin[1]) < 0.5
        && (bmax[2] - bmin[2]) < 0.5
        && (bmax[3] - bmin[3]) < 0.5
    {
        let (c0, p0) = bc7_quantize_endpoint(mean);
        return bc7_pack_mode6(c0, p0, c0, p0, [0u8; 16]);
    }

    // 2. Principal axis via 3 power iterations on 4×4 covariance matrix
    let mut cov = [[0.0f32; 4]; 4];
    for p in block {
        let d = [
            p[0] as f32 - mean[0],
            p[1] as f32 - mean[1],
            p[2] as f32 - mean[2],
            p[3] as f32 - mean[3],
        ];
        for r in 0..4 {
            for c in r..4 {
                cov[r][c] += d[r] * d[c];
            }
        }
    }
    for r in 0..4 {
        for c in 0..r {
            cov[r][c] = cov[c][r];
        }
    }
    let mut axis = [
        bmax[0] - bmin[0],
        bmax[1] - bmin[1],
        bmax[2] - bmin[2],
        bmax[3] - bmin[3],
    ];
    for _ in 0..3 {
        let mut next = [0.0f32; 4];
        for r in 0..4 {
            next[r] = cov[r][0] * axis[0]
                + cov[r][1] * axis[1]
                + cov[r][2] * axis[2]
                + cov[r][3] * axis[3];
        }
        let len = (next[0] * next[0]
            + next[1] * next[1]
            + next[2] * next[2]
            + next[3] * next[3])
            .sqrt();
        if len > 1e-6 {
            for c in 0..4 {
                axis[c] = next[c] / len;
            }
        }
    }
    let alen = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2] + axis[3] * axis[3])
        .sqrt()
        .max(1e-6);
    for c in 0..4 {
        axis[c] /= alen;
    }

    // 3. Project pixels onto principal axis to pick initial endpoints e0, e1
    let mut tmin = f32::INFINITY;
    let mut tmax = f32::NEG_INFINITY;
    let mut imin = 0usize;
    let mut imax = 0usize;
    for (i, p) in block.iter().enumerate() {
        let t = (p[0] as f32 - mean[0]) * axis[0]
            + (p[1] as f32 - mean[1]) * axis[1]
            + (p[2] as f32 - mean[2]) * axis[2]
            + (p[3] as f32 - mean[3]) * axis[3];
        if t < tmin {
            tmin = t;
            imin = i;
        }
        if t > tmax {
            tmax = t;
            imax = i;
        }
    }
    let mut ep0 = [
        block[imin][0] as f32,
        block[imin][1] as f32,
        block[imin][2] as f32,
        block[imin][3] as f32,
    ];
    let mut ep1 = [
        block[imax][0] as f32,
        block[imax][1] as f32,
        block[imax][2] as f32,
        block[imax][3] as f32,
    ];

    // 4. Assign 4-bit indices & perform 1-pass closed-form least-squares endpoint refinement
    let assign_indices = |e0: [f32; 4], e1: [f32; 4]| -> [u8; 16] {
        let dir = [e1[0] - e0[0], e1[1] - e0[1], e1[2] - e0[2], e1[3] - e0[3]];
        let d2 = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2] + dir[3] * dir[3];
        let inv_d2 = if d2 > 1e-6 { 1.0 / d2 } else { 0.0 };
        let mut idx = [0u8; 16];
        for (i, p) in block.iter().enumerate() {
            let t = ((p[0] as f32 - e0[0]) * dir[0]
                + (p[1] as f32 - e0[1]) * dir[1]
                + (p[2] as f32 - e0[2]) * dir[2]
                + (p[3] as f32 - e0[3]) * dir[3])
                * inv_d2;
            idx[i] = (t.clamp(0.0, 1.0) * 15.0 + 0.5) as u8;
        }
        idx
    };

    let init_idx = assign_indices(ep0, ep1);
    let mut a2 = 0.0f32;
    let mut b2 = 0.0f32;
    let mut ab = 0.0f32;
    let mut ax = [0.0f32; 4];
    let mut bx = [0.0f32; 4];
    for (i, p) in block.iter().enumerate() {
        let w = (BC7_WEIGHTS4[init_idx[i] as usize] as f32) * (1.0 / 64.0);
        let a = 1.0 - w;
        a2 += a * a;
        b2 += w * w;
        ab += a * w;
        for c in 0..4 {
            let v = p[c] as f32;
            ax[c] += a * v;
            bx[c] += w * v;
        }
    }
    let det = a2 * b2 - ab * ab;
    if det.abs() > 1e-5 {
        let inv_det = 1.0 / det;
        for c in 0..4 {
            ep0[c] = ((b2 * ax[c] - ab * bx[c]) * inv_det).clamp(0.0, 255.0);
            ep1[c] = ((a2 * bx[c] - ab * ax[c]) * inv_det).clamp(0.0, 255.0);
        }
    }

    // 5. Quantize endpoints to 7-bit + unique p-bit, then pick exact minimum-error 4-bit indices
    let (mut c0, mut p0) = bc7_quantize_endpoint(ep0);
    let (mut c1, mut p1) = bc7_quantize_endpoint(ep1);

    let r0 = [
        ((c0[0] << 1) | p0) as i32,
        ((c0[1] << 1) | p0) as i32,
        ((c0[2] << 1) | p0) as i32,
        ((c0[3] << 1) | p0) as i32,
    ];
    let r1 = [
        ((c1[0] << 1) | p1) as i32,
        ((c1[1] << 1) | p1) as i32,
        ((c1[2] << 1) | p1) as i32,
        ((c1[3] << 1) | p1) as i32,
    ];

    let mut palette = [[0i32; 4]; 16];
    for k in 0..16 {
        let w = BC7_WEIGHTS4[k];
        let iw = 64 - w;
        for ch in 0..4 {
            palette[k][ch] = (iw * r0[ch] + w * r1[ch] + 32) >> 6;
        }
    }

    let mut idx = [0u8; 16];
    for (i, p) in block.iter().enumerate() {
        let mut best_k = 0u8;
        let mut best_err = i32::MAX;
        for (k, pal) in palette.iter().enumerate() {
            let dr = p[0] as i32 - pal[0];
            let dg = p[1] as i32 - pal[1];
            let db = p[2] as i32 - pal[2];
            let da = p[3] as i32 - pal[3];
            let e = dr * dr + dg * dg + db * db + da * da;
            if e < best_err {
                best_err = e;
                best_k = k as u8;
                if e == 0 {
                    break;
                }
            }
        }
        idx[i] = best_k;
    }

    // 6. Enforce BC7 Mode-6 Anchor Index rule (`idx[0]` MSB MUST be 0 -> `idx[0] < 8`)!
    if idx[0] >= 8 {
        std::mem::swap(&mut c0, &mut c1);
        std::mem::swap(&mut p0, &mut p1);
        for ix in &mut idx {
            *ix = 15 - *ix;
        }
    }

    bc7_pack_mode6(c0, p0, c1, p1, idx)
}

pub fn compress_rgba8_to_bc7(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let bx_cnt = width.div_ceil(4);
    let by_cnt = height.div_ceil(4);
    let mut out = Vec::with_capacity((bx_cnt * by_cnt * 16) as usize);
    for by in 0..by_cnt {
        for bx in 0..bx_cnt {
            let mut block = [[0u8; 4]; 16];
            for py in 0..4u32 {
                let sy = (by * 4 + py).min(height - 1);
                for px in 0..4u32 {
                    let sx = (bx * 4 + px).min(width - 1);
                    let off = ((sy * width + sx) * 4) as usize;
                    block[(py * 4 + px) as usize] = [
                        rgba[off],
                        rgba[off + 1],
                        rgba[off + 2],
                        rgba[off + 3],
                    ];
                }
            }
            out.extend_from_slice(&encode_bc7_mode6_block(&block));
        }
    }
    out
}

/// Compress a `TextureAsset` into a hardware-ready mip chain (`BC7_SRGB`, `BC7_UNORM`, `BC5_UNORM`,
/// or `RGBA8_UNORM` for tiny palettes/textures `< 8×8`), using `.vtex` disk caching when `cache_dir`
/// is supplied.
pub fn load_or_compress_texture(
    tex: &TextureAsset,
    is_srgb: bool,
    is_normal_map: bool,
    is_surface_palette: bool,
    cache_dir: Option<&Path>,
) -> (CompressedTexture, bool) {
    let use_bc = !is_surface_palette && tex.width >= 8 && tex.height >= 8;
    let format = if !use_bc {
        CompressedFormat::Rgba8Unorm
    } else if is_normal_map {
        CompressedFormat::Bc5Unorm
    } else if is_srgb {
        CompressedFormat::Bc7Srgb
    } else {
        CompressedFormat::Bc7Unorm
    };
    let gen_mips = !is_surface_palette && tex.width > 8 && tex.height > 8;

    let hash_hex = compute_texture_hash(tex, format, gen_mips);
    if let Some(dir) = cache_dir {
        let path = dir.join(format!("vtex_{hash_hex}.vtex"));
        if let Some(cached) = try_load_vtex(&path)
            && cached.format == format
            && cached.width == tex.width
            && cached.height == tex.height
        {
            return (cached, true);
        }
    }

    let rgba_mips = generate_rgba8_mip_chain(
        &tex.rgba8,
        tex.width,
        tex.height,
        is_srgb && !is_normal_map,
        is_normal_map,
        gen_mips,
    );

    let mut data = Vec::new();
    let mut mips = Vec::with_capacity(rgba_mips.len());
    for (mw, mh, rgba) in rgba_mips {
        // Align each mip payload to 16 bytes for Vulkan `vkCmdCopyBufferToImage` BC block rules
        while !data.len().is_multiple_of(16) {
            data.push(0);
        }
        let byte_offset = data.len() as u64;
        let encoded = match format {
            CompressedFormat::Rgba8Unorm => rgba,
            CompressedFormat::Bc7Srgb | CompressedFormat::Bc7Unorm => {
                compress_rgba8_to_bc7(&rgba, mw, mh)
            }
            CompressedFormat::Bc5Unorm => compress_rgba8_to_bc5(&rgba, mw, mh),
        };
        let byte_len = encoded.len() as u64;
        data.extend_from_slice(&encoded);
        mips.push(CompressedMipLevel {
            width: mw,
            height: mh,
            byte_offset,
            byte_len,
        });
    }

    let compressed = CompressedTexture {
        format,
        width: tex.width,
        height: tex.height,
        mips,
        data,
    };

    if let Some(dir) = cache_dir {
        let _ = fs::create_dir_all(dir);
        let path = dir.join(format!("vtex_{hash_hex}.vtex"));
        let _ = save_vtex(&path, &compressed);
    }

    (compressed, false)
}

fn compute_texture_hash(tex: &TextureAsset, format: CompressedFormat, gen_mips: bool) -> String {
    let mut h = Sha256::new();
    h.update(VTEX_MAGIC);
    h.update(VTEX_VERSION.to_le_bytes());
    h.update((format as u32).to_le_bytes());
    h.update([u8::from(gen_mips)]);
    h.update(tex.width.to_le_bytes());
    h.update(tex.height.to_le_bytes());
    h.update(&tex.rgba8);
    let dig = h.finalize();
    let mut hex = String::with_capacity(16);
    for b in &dig[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn save_vtex(path: &Path, tex: &CompressedTexture) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(32 + tex.mips.len() * 24 + tex.data.len());
    buf.extend_from_slice(&VTEX_MAGIC);
    buf.extend_from_slice(&VTEX_VERSION.to_le_bytes());
    buf.extend_from_slice(&(tex.format as u32).to_le_bytes());
    buf.extend_from_slice(&tex.width.to_le_bytes());
    buf.extend_from_slice(&tex.height.to_le_bytes());
    buf.extend_from_slice(&(tex.mips.len() as u32).to_le_bytes());
    for m in &tex.mips {
        buf.extend_from_slice(&m.width.to_le_bytes());
        buf.extend_from_slice(&m.height.to_le_bytes());
        buf.extend_from_slice(&m.byte_offset.to_le_bytes());
        buf.extend_from_slice(&m.byte_len.to_le_bytes());
    }
    buf.extend_from_slice(&(tex.data.len() as u64).to_le_bytes());
    buf.extend_from_slice(&tex.data);
    fs::write(path, buf)
}

fn try_load_vtex(path: &Path) -> Option<CompressedTexture> {
    let raw = fs::read(path).ok()?;
    if raw.len() < 24 || raw[0..4] != VTEX_MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes(raw[4..8].try_into().ok()?);
    if ver != VTEX_VERSION {
        return None;
    }
    let fmt = CompressedFormat::from_u32(u32::from_le_bytes(raw[8..12].try_into().ok()?))?;
    let width = u32::from_le_bytes(raw[12..16].try_into().ok()?);
    let height = u32::from_le_bytes(raw[16..20].try_into().ok()?);
    let mip_count = u32::from_le_bytes(raw[20..24].try_into().ok()?) as usize;
    let mut off = 24usize;
    if raw.len() < off + mip_count * 24 + 8 {
        return None;
    }
    let mut mips = Vec::with_capacity(mip_count);
    for _ in 0..mip_count {
        let mw = u32::from_le_bytes(raw[off..off + 4].try_into().ok()?);
        let mh = u32::from_le_bytes(raw[off + 4..off + 8].try_into().ok()?);
        let bo = u64::from_le_bytes(raw[off + 8..off + 16].try_into().ok()?);
        let bl = u64::from_le_bytes(raw[off + 16..off + 24].try_into().ok()?);
        off += 24;
        mips.push(CompressedMipLevel {
            width: mw,
            height: mh,
            byte_offset: bo,
            byte_len: bl,
        });
    }
    let data_len = u64::from_le_bytes(raw[off..off + 8].try_into().ok()?) as usize;
    off += 8;
    if raw.len() != off + data_len {
        return None;
    }
    Some(CompressedTexture {
        format: fmt,
        width,
        height,
        mips,
        data: raw[off..].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Independent Khronos-spec BC7 Mode-6 software decoder verifying bit-exact layout!
    fn decode_bc7_mode6_block(bytes: &[u8; 16]) -> [[u8; 4]; 16] {
        let bits = u128::from_le_bytes(*bytes);
        assert_eq!(bits & 0x7F, 1u128 << 6, "must be BC7 Mode 6");
        let mut c0 = [0u8; 4];
        let mut c1 = [0u8; 4];
        let mut pos = 7u32;
        for ch in 0..4 {
            c0[ch] = ((bits >> pos) & 0x7F) as u8;
            pos += 7;
            c1[ch] = ((bits >> pos) & 0x7F) as u8;
            pos += 7;
        }
        let p0 = ((bits >> 63) & 1) as u8;
        let p1 = ((bits >> 64) & 1) as u8;
        let e0 = [
            ((c0[0] << 1) | p0) as i32,
            ((c0[1] << 1) | p0) as i32,
            ((c0[2] << 1) | p0) as i32,
            ((c0[3] << 1) | p0) as i32,
        ];
        let e1 = [
            ((c1[0] << 1) | p1) as i32,
            ((c1[1] << 1) | p1) as i32,
            ((c1[2] << 1) | p1) as i32,
            ((c1[3] << 1) | p1) as i32,
        ];
        let mut out = [[0u8; 4]; 16];
        for i in 0..16 {
            let idx = if i == 0 {
                ((bits >> 65) & 0x7) as usize
            } else {
                ((bits >> (68 + (i - 1) * 4)) & 0xF) as usize
            };
            let w = BC7_WEIGHTS4[idx];
            let iw = 64 - w;
            for ch in 0..4 {
                out[i][ch] = ((iw * e0[ch] + w * e1[ch] + 32) >> 6).clamp(0, 255) as u8;
            }
        }
        out
    }

    fn decode_bc5_block(bytes: &[u8; 16]) -> [[u8; 2]; 16] {
        let decode_ch = |src: &[u8]| -> [u8; 16] {
            let a0 = src[0] as i32;
            let a1 = src[1] as i32;
            let mut pal = [0i32; 8];
            pal[0] = a0;
            pal[1] = a1;
            if a0 > a1 {
                for i in 2..8 {
                    pal[i] = ((8 - i) as i32 * a0 + (i - 1) as i32 * a1 + 3) / 7;
                }
            } else {
                for i in 2..6 {
                    pal[i] = ((6 - i) as i32 * a0 + (i - 1) as i32 * a1 + 2) / 5;
                }
                pal[6] = 0;
                pal[7] = 255;
            }
            let mut bits = 0u64;
            for (k, &b) in src[2..8].iter().enumerate() {
                bits |= (b as u64) << (k * 8);
            }
            let mut res = [0u8; 16];
            for (i, slot) in res.iter_mut().enumerate() {
                let idx = ((bits >> (i * 3)) & 7) as usize;
                *slot = pal[idx] as u8;
            }
            res
        };
        let r = decode_ch(&bytes[..8]);
        let g = decode_ch(&bytes[8..16]);
        let mut out = [[0u8; 2]; 16];
        for i in 0..16 {
            out[i] = [r[i], g[i]];
        }
        out
    }

    #[test]
    fn bc7_mode6_roundtrip_high_psnr_and_anchor_swap() {
        // Test smooth RGBA gradient with reverse direction (forces anchor index >= 8 swap!)
        let mut block = [[0u8; 4]; 16];
        for i in 0..16 {
            let t = (15 - i) as f32 / 15.0;
            block[i] = [
                (20.0 + 215.0 * t) as u8,
                (180.0 - 120.0 * t) as u8,
                (40.0 + 160.0 * t) as u8,
                (64.0 + 190.0 * t) as u8,
            ];
        }
        let encoded = encode_bc7_mode6_block(&block);
        let decoded = decode_bc7_mode6_block(&encoded);
        let mut mse = 0.0f64;
        for i in 0..16 {
            for c in 0..4 {
                let d = block[i][c] as f64 - decoded[i][c] as f64;
                mse += d * d;
            }
        }
        mse /= 64.0;
        let psnr = if mse < 1e-6 {
            99.0
        } else {
            10.0 * (255.0f64 * 255.0 / mse).log10()
        };
        assert!(psnr > 42.0, "expected BC7 Mode-6 PSNR > 42 dB, got {psnr:.2} dB");
    }

    #[test]
    fn bc5_normal_roundtrip_accurate() {
        let mut block = [[0u8; 4]; 16];
        for i in 0..16 {
            let fx = (i % 4) as f32 * 0.2 - 0.3;
            let fy = (i / 4) as f32 * 0.2 - 0.3;
            block[i] = [
                ((fx * 0.5 + 0.5) * 255.0) as u8,
                ((fy * 0.5 + 0.5) * 255.0) as u8,
                255,
                255,
            ];
        }
        let encoded = encode_bc5_block(&block);
        let decoded = decode_bc5_block(&encoded);
        for i in 0..16 {
            assert!((block[i][0] as i32 - decoded[i][0] as i32).abs() <= 10);
            assert!((block[i][1] as i32 - decoded[i][1] as i32).abs() <= 10);
        }
    }

    #[test]
    fn linear_mip_chain_preserves_energy() {
        // Checkerboard of 0 and 255 sRGB: linear average is 0.5 -> sRGB ~188 (NOT naive 128!)
        let mut rgba = vec![0u8; 16 * 16 * 4];
        for y in 0..16 {
            for x in 0..16 {
                let v = if (x + y) % 2 == 0 { 255 } else { 0 };
                let o = (y * 16 + x) * 4;
                rgba[o..o + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let mips = generate_rgba8_mip_chain(&rgba, 16, 16, true, false, true);
        assert_eq!(mips.len(), 5); // 16, 8, 4, 2, 1
        let avg_r = mips[1].2[0];
        assert!(
            (184..=192).contains(&avg_r),
            "expected linear-space mip avg ~188, got {avg_r}"
        );
    }
}
