//! Calibrate against the *decoded* mask. BC7 mode 6 shares a parity bit
//! between RGB and alpha. A one-code shift is significant on flat mips.
use super::encode::BC7_WEIGHTS4;
use super::{
    CompressedFormat, CompressedTexture, SVT_TILE_BORDER, SVT_TILE_INNER, SVT_TILE_STRIDE,
};

struct Histogram([u32; 256]);

impl Histogram {
    fn add(&mut self, bytes: &[u8], width: u32, height: u32, border: u32, bc: bool) {
        let pitch = if border == 0 { width } else { SVT_TILE_STRIDE };
        if !bc {
            for y in border..height + border {
                let i = ((y * pitch + border) * 4) as usize;
                for p in bytes[i..i + width as usize * 4].chunks_exact(4) {
                    self.0[p[3] as usize] += 1;
                }
            }
            return;
        }
        for y in 0..height.div_ceil(4) {
            for x in 0..width.div_ceil(4) {
                let i = (((y + border / 4) * pitch.div_ceil(4) + x + border / 4) * 16) as usize;
                let bits = u128::from_le_bytes(bytes[i..i + 16].try_into().unwrap());
                debug_assert_eq!(bits & 127, 64);
                let a = (((bits >> 49) & 127) * 2 + ((bits >> 63) & 1)) as i32;
                let b = (((bits >> 56) & 127) * 2 + ((bits >> 64) & 1)) as i32;
                for row in 0..(height - 4 * y).min(4) {
                    for col in 0..(width - 4 * x).min(4) {
                        let pixel = row * 4 + col;
                        let idx = if pixel == 0 {
                            (bits >> 65) & 7
                        } else {
                            (bits >> (64 + 4 * pixel)) & 15
                        };
                        let w = BC7_WEIGHTS4[idx as usize];
                        self.0[((a * (64 - w) + b * w + 32) >> 6) as usize] += 1;
                    }
                }
            }
        }
    }

    // The same eight-code transition in the shader splits ties with a
    // stable UV-space rank. Even a uniform mip can retain partial coverage.
    fn solve(&self, threshold: u8, fraction: f64) -> u16 {
        let hist = &self.0;
        let mut lo = -4.;
        let mut hi = 259.;
        let target = fraction * hist.iter().sum::<u32>() as f64;
        let expected = |center: f64| {
            hist.iter()
                .enumerate()
                .map(|(i, n)| f64::from(*n) * (0.5 + (i as f64 - center) * 0.125).clamp(0., 1.))
                .sum::<f64>()
        };
        // Prefer the requested threshold when there is already a gap in
        // the distribution. Do not slide to an arbitrary end of a plateau.
        let mut center = threshold as f64 - 0.5;
        for _ in 0..20 {
            let actual = expected(center);
            if (actual - target).abs() < 1e-9 {
                break;
            }
            if actual > target {
                lo = center;
            } else {
                hi = center;
            }
            center = (lo + hi) * 0.5;
        }

        ((center + 5.) * 128.).round() as u16
    }
}

pub(super) fn calibrate(tex: &mut CompressedTexture, src: &[u8], threshold: u8) {
    let n = tex.width as usize * tex.height as usize;
    let covered = src
        .chunks_exact(4)
        .take(n)
        .filter(|p| p[3] >= threshold)
        .count();
    let fraction = covered as f64 / n as f64;
    if fraction == 0. || fraction == 1. {
        return;
    }
    let bc = tex.format != CompressedFormat::Rgba8Unorm;
    if let Some(svt) = &tex.tiled_svt {
        for (level, m) in svt.mips.iter().enumerate().skip(1) {
            let mut hist = Histogram([0; 256]);
            for y in 0..m.tiles_y {
                for x in 0..m.tiles_x {
                    let bytes = svt
                        .tile_bytes(level as u32, x, y)
                        .expect("freshly cooked mask");
                    hist.add(
                        bytes,
                        (m.width - x * SVT_TILE_INNER).min(SVT_TILE_INNER),
                        (m.height - y * SVT_TILE_INNER).min(SVT_TILE_INNER),
                        SVT_TILE_BORDER,
                        bc,
                    );
                }
            }
            tex.response[level] = hist.solve(threshold, fraction);
        }
    } else {
        for (level, m) in tex.mips.iter().enumerate().skip(1) {
            let mut hist = Histogram([0; 256]);
            hist.add(
                &tex.data[m.byte_offset as usize..],
                m.width,
                m.height,
                0,
                bc,
            );
            tex.response[level] = hist.solve(threshold, fraction);
        }
    }
}

#[test]
fn uniform_mip_preserves_coverage_after_quantization() {
    use super::{TextureAsset, TextureUsage, load_or_compress_texture};
    for size in [64u32, 512] {
        let mut pixels = vec![255; 4 * (size * size) as usize];
        for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
            p[3] = if i.is_multiple_of(2) && (i / size as usize).is_multiple_of(2) {
                255
            } else {
                0
            };
        }
        let t = TextureAsset {
            name: "quarter".into(),
            width: size,
            height: size,
            srgb: true,
            rgba8: pixels,
        };
        for bc in [true, false] {
            let (tex, _) =
                load_or_compress_texture(&t, TextureUsage::Cutout(128), bc, None).unwrap();
            let mips = tex
                .tiled_svt
                .as_ref()
                .map_or(tex.mips.len(), |v| v.mips.len());
            assert_eq!(tex.response[0], 0);
            let code = if bc { 65 } else { 64 };
            for &v in &tex.response[1..mips] {
                let center = v as f32 / 128. - 5.;
                let survival = (0.5 + (code as f32 - center) / 8.).clamp(0., 1.);
                assert!((survival - 0.25).abs() < 0.001);
            }
        }
    }
}
