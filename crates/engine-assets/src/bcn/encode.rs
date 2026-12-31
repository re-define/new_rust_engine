//! Khronos spec-compliant BC5 (RGTC2) and BC7 Mode-6 block encoders.

use super::CompressedFormat;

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
    for (i, color) in palette.iter_mut().enumerate().take(8).skip(2) {
        *color = ((8 - i) as i32 * (a0 as i32) + (i - 1) as i32 * (a1 as i32) + 3) / 7;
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

// =============================================================================
// Khronos Spec-Compliant BC7 Mode-6 RGBA Block Compressor (16 B / 4×4)
// Mode 6: 1 subset, 7-bit RGBA endpoints + unique p-bits (effective full 8-bit!),
// 4-bit interpolation indices (anchor pixel 0 uses 3 bits).
// =============================================================================

pub(super) const BC7_WEIGHTS4: [i32; 16] =
    [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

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

#[inline]
fn bc7_principal_axis(
    block: &[[u8; 4]; 16],
    mean: [f32; 4],
    bmin: [f32; 4],
    bmax: [f32; 4],
) -> [f32; 4] {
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
    let upper = cov;
    for (r, row) in cov.iter_mut().enumerate().skip(1) {
        for (value, column) in row[..r].iter_mut().zip(&upper) {
            *value = column[r];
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
        let len =
            (next[0] * next[0] + next[1] * next[1] + next[2] * next[2] + next[3] * next[3]).sqrt();
        if len > 1e-6 {
            for c in 0..4 {
                axis[c] = next[c] / len;
            }
        }
    }
    let alen = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2] + axis[3] * axis[3])
        .sqrt()
        .max(1e-6);
    for component in &mut axis {
        *component /= alen;
    }
    axis
}

#[inline]
fn bc7_refine_endpoints(
    block: &[[u8; 4]; 16],
    mut ep0: [f32; 4],
    mut ep1: [f32; 4],
) -> ([f32; 4], [f32; 4]) {
    let dir = [
        ep1[0] - ep0[0],
        ep1[1] - ep0[1],
        ep1[2] - ep0[2],
        ep1[3] - ep0[3],
    ];
    let d2 = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2] + dir[3] * dir[3];
    let inv_d2 = if d2 > 1e-6 { 1.0 / d2 } else { 0.0 };

    let mut a2 = 0.0f32;
    let mut b2 = 0.0f32;
    let mut ab = 0.0f32;
    let mut ax = [0.0f32; 4];
    let mut bx = [0.0f32; 4];
    for p in block {
        let t = ((p[0] as f32 - ep0[0]) * dir[0]
            + (p[1] as f32 - ep0[1]) * dir[1]
            + (p[2] as f32 - ep0[2]) * dir[2]
            + (p[3] as f32 - ep0[3]) * dir[3])
            * inv_d2;
        let idx = (t.clamp(0.0, 1.0) * 15.0 + 0.5) as usize;
        let w = (BC7_WEIGHTS4[idx] as f32) * (1.0 / 64.0);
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
    (ep0, ep1)
}

#[inline]
fn bc7_best_indices(block: &[[u8; 4]; 16], r0: [i32; 4], r1: [i32; 4]) -> [u8; 16] {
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
    idx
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
    for component in &mut mean {
        *component *= 1.0 / 16.0;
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
    let axis = bc7_principal_axis(block, mean, bmin, bmax);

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
    let init_ep0 = block[imin].map(f32::from);
    let init_ep1 = block[imax].map(f32::from);

    // 4. 1-pass closed-form least-squares endpoint refinement
    let (ep0, ep1) = bc7_refine_endpoints(block, init_ep0, init_ep1);

    // 5. Quantize endpoints to 7-bit + unique p-bit, then pick exact minimum-error 4-bit indices
    let (mut c0, mut p0) = bc7_quantize_endpoint(ep0);
    let (mut c1, mut p1) = bc7_quantize_endpoint(ep1);
    let r0 = c0.map(|c| ((c << 1) | p0) as i32);
    let r1 = c1.map(|c| ((c << 1) | p1) as i32);
    let mut idx = bc7_best_indices(block, r0, r1);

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

/// Write into the final mip or tile range. All BC variants occupy 16 bytes
/// per 4x4 block, including partial blocks at the right and bottom edges.
pub(super) fn encode_into(
    rgba: &[u8],
    width: u32,
    height: u32,
    format: CompressedFormat,
    out: &mut [u8],
) {
    let encode = match format {
        CompressedFormat::Rgba8Unorm => return out.copy_from_slice(rgba),
        CompressedFormat::Bc5Unorm => encode_bc5_block,
        CompressedFormat::Bc7Srgb | CompressedFormat::Bc7Unorm => encode_bc7_mode6_block,
    };
    let bx_cnt = width.div_ceil(4);
    let by_cnt = height.div_ceil(4);
    let (blocks, tail) = out.as_chunks_mut::<16>();
    debug_assert!(tail.is_empty() && blocks.len() == bx_cnt as usize * by_cnt as usize);
    for by in 0..by_cnt {
        for bx in 0..bx_cnt {
            let mut block = [[0u8; 4]; 16];
            for py in 0..4u32 {
                let sy = (by * 4 + py).min(height - 1);
                for px in 0..4u32 {
                    let sx = (bx * 4 + px).min(width - 1);
                    let off = (sy as usize * width as usize + sx as usize) * 4;
                    block[(py * 4 + px) as usize] =
                        [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]];
                }
            }
            blocks[by as usize * bx_cnt as usize + bx as usize] = encode(&block);
        }
    }
}

fn compress_rgba8_blocks(
    rgba: &[u8],
    width: u32,
    height: u32,
    format: CompressedFormat,
) -> Vec<u8> {
    let mut out = vec![0; width.div_ceil(4) as usize * height.div_ceil(4) as usize * 16];
    encode_into(rgba, width, height, format, &mut out);
    out
}

pub fn compress_rgba8_to_bc5(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    compress_rgba8_blocks(rgba, width, height, CompressedFormat::Bc5Unorm)
}

pub fn compress_rgba8_to_bc7(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    compress_rgba8_blocks(rgba, width, height, CompressedFormat::Bc7Unorm)
}
