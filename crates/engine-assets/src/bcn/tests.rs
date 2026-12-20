use super::encode::BC7_WEIGHTS4;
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
    for (i, pixel) in out.iter_mut().enumerate() {
        let idx = if i == 0 {
            ((bits >> 65) & 0x7) as usize
        } else {
            ((bits >> (68 + (i - 1) * 4)) & 0xF) as usize
        };
        let w = BC7_WEIGHTS4[idx];
        let iw = 64 - w;
        for ch in 0..4 {
            pixel[ch] = ((iw * e0[ch] + w * e1[ch] + 32) >> 6).clamp(0, 255) as u8;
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
            for (i, color) in pal.iter_mut().enumerate().take(8).skip(2) {
                *color = ((8 - i) as i32 * a0 + (i - 1) as i32 * a1 + 3) / 7;
            }
        } else {
            for (i, color) in pal.iter_mut().enumerate().take(6).skip(2) {
                *color = ((6 - i) as i32 * a0 + (i - 1) as i32 * a1 + 2) / 5;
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
    for (i, pixel) in block.iter_mut().enumerate() {
        let t = (15 - i) as f32 / 15.0;
        *pixel = [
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
    assert!(
        psnr > 42.0,
        "expected BC7 Mode-6 PSNR > 42 dB, got {psnr:.2} dB"
    );
}

#[test]
fn bc5_normal_roundtrip_accurate() {
    let mut block = [[0u8; 4]; 16];
    for (i, pixel) in block.iter_mut().enumerate() {
        let fx = (i % 4) as f32 * 0.2 - 0.3;
        let fy = (i / 4) as f32 * 0.2 - 0.3;
        *pixel = [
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
fn odd_mips_cover_the_full_image_in_linear_space() {
    for (w, h) in [(3, 1), (1, 3), (3, 3), (5, 3), (4, 1), (7, 5)] {
        for bright in 0..w * h {
            let mut image = vec![0; 4 * (w * h) as usize];
            image[bright as usize * 4..][..4].fill(255);
            let chain = generate_rgba8_mip_chain(&image, w, h, false, false, true);
            let expected = (255.0 / (w * h) as f32).round() as u8;
            for &c in &chain.last().unwrap().2 {
                assert!(
                    c.abs_diff(expected) <= 1,
                    "{w}x{h} texel {bright}: {c} vs {expected}"
                );
            }
        }
    }
    let line = [0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255];
    let mip = generate_rgba8_mip_chain(&line, 3, 1, true, false, true);
    let y = linear_to_srgb_u8(1.0 / 3.0);
    assert_eq!(mip[1].2, [y, y, y, 85]);
    // Each interval of the 5->2 reduction includes half of the central texel.
    let mut strip = [0; 20];
    strip[8..12].fill(255);
    assert_eq!(
        generate_rgba8_mip_chain(&strip, 5, 1, false, false, true)[1].2,
        [51; 8]
    );
}

#[test]
fn long_strip_has_a_single_svt_root_and_matching_pool_format() {
    for (width, height) in [(4097, 1), (1, 8192)] {
        let t = TextureAsset {
            name: "strip".into(),
            width,
            height,
            srgb: true,
            rgba8: vec![255; (width * height * 4) as usize],
        };
        let (c, _) = load_or_compress_texture(&t, TextureUsage::Color, true, None).unwrap();
        let pages = c.tiled_svt.unwrap();
        let root = pages.mips.last().unwrap();
        assert_eq!((root.tiles_x, root.tiles_y), (1, 1));
        assert_eq!(root.first_tile_index + 1, pages.total_tiles);
        assert_eq!(c.format, CompressedFormat::Bc7Srgb);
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

#[test]
fn svt_tiled_pyramid_and_border_wrap() {
    let mut rgba = vec![0u8; 512 * 256 * 4];
    for y in 0..256 {
        for x in 0..512 {
            let o = (y * 512 + x) * 4;
            rgba[o] = (x & 255) as u8;
            rgba[o + 1] = (y & 255) as u8;
            rgba[o + 2] = 160;
            rgba[o + 3] = 255;
        }
    }
    let tex = TextureAsset {
        name: "test_svt".into(),
        width: 512,
        height: 256,
        srgb: true,
        rgba8: rgba,
    };
    let (comp, hit) = load_or_compress_texture(&tex, TextureUsage::Color, true, None).unwrap();
    assert!(!hit);
    assert_eq!(comp.format, CompressedFormat::Bc7Srgb);
    let svt = comp
        .tiled_svt
        .as_ref()
        .expect("512x256 must build tiled SVT");
    // Mip0: 4x2=8, Mip1: 2x1=2, Mip2 (root): 1x1=1 -> 11 tiles total
    assert_eq!(svt.mips.len(), 3);
    assert_eq!(svt.total_tiles, 11);
    assert_eq!(svt.tile_byte_size as usize, 34 * 34 * 16);
    assert!(svt.tile_bytes(2, 0, 0).is_some());
    assert!(svt.tile_bytes(0, 3, 1).is_some());
    assert!(svt.tile_bytes(0, 4, 0).is_none());
}
