//! Area-preserving box reduction. Mip dimensions always round down, as on the GPU.
use super::{linear_to_srgb_u8, srgb_u8_to_linear};
use glam::{Vec3, Vec4};

/// If W = 2w + 1, output column i covers [2i+i/w, 2i+2+(i+1)/w).
/// The three overlaps in units of 1/w are w-i, w and i+1.
fn axis_weights(src: u32, i: u32) -> [f32; 3] {
    if src == 1 {
        [1., 0., 0.]
    } else if src.is_multiple_of(2) {
        [0.5, 0.5, 0.]
    } else {
        let w = src / 2;
        let scale = 1. / src as f32;
        [
            (w - i) as f32 * scale,
            w as f32 * scale,
            (i + 1) as f32 * scale,
        ]
    }
}

struct Filter {
    srgb: Option<[f32; 256]>,
    normal: bool,
}

impl Filter {
    #[inline]
    fn load(&self, data: &[u8], i: usize) -> Vec4 {
        let p = &data[4 * i..][..4];
        let [r, g, b, a] = [p[0], p[1], p[2], p[3]];
        if let Some(lut) = &self.srgb {
            Vec4::new(lut[r as usize], lut[g as usize], lut[b as usize], a as f32)
        } else {
            Vec4::new(r as f32, g as f32, b as f32, a as f32)
        }
    }

    #[inline]
    fn store(&self, v: Vec4) -> [u8; 4] {
        let byte = |c: f32| (c + 0.5) as u8;
        if self.normal {
            let n = (v.truncate() * (2. / 255.) - Vec3::ONE)
                .try_normalize()
                .unwrap_or(Vec3::Z);
            let xyz = (n + Vec3::ONE) * 127.5;
            [byte(xyz.x), byte(xyz.y), byte(xyz.z), 255]
        } else if self.srgb.is_some() {
            [
                linear_to_srgb_u8(v.x),
                linear_to_srgb_u8(v.y),
                linear_to_srgb_u8(v.z),
                byte(v.w),
            ]
        } else {
            v.to_array().map(byte)
        }
    }

    fn downsample(&self, src: &[u8], w: u32, h: u32) -> (u32, u32, Vec<u8>) {
        let dw = (w / 2).max(1);
        let dh = (h / 2).max(1);
        let mut out = Vec::with_capacity(dw as usize * dh as usize * 4);
        let even = w.is_multiple_of(2) && h.is_multiple_of(2);
        let pitch = w as usize;
        for y in 0..dh {
            let wy = axis_weights(h, y);
            for x in 0..dw {
                let i = 2 * (y as usize * pitch + x as usize);
                let mean = if even {
                    (self.load(src, i)
                        + self.load(src, i + 1)
                        + self.load(src, i + pitch)
                        + self.load(src, i + pitch + 1))
                        * 0.25
                } else {
                    let wx = axis_weights(w, x);
                    let mut sum = Vec4::ZERO;
                    for (row, sy) in wy.into_iter().take_while(|v| *v > 0.).enumerate() {
                        for (col, sx) in wx.into_iter().take_while(|v| *v > 0.).enumerate() {
                            sum += self.load(src, i + row * pitch + col) * (sx * sy);
                        }
                    }
                    sum
                };
                out.extend_from_slice(&self.store(mean));
            }
        }
        (dw, dh, out)
    }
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
    let (w, h) = (width.max(1), height.max(1));
    let size = w as usize * h as usize * 4;
    let mut base = rgba[..rgba.len().min(size)].to_vec();
    base.resize(size, 255);
    let mut chain = vec![(w, h, base)];
    if gen_mips {
        let filter = Filter {
            srgb: (is_srgb && !is_normal_map)
                .then(|| std::array::from_fn(|i| srgb_u8_to_linear(i as u8))),
            normal: is_normal_map,
        };
        while let Some((w, h, src)) = chain.last() {
            if *w == 1 && *h == 1 {
                break;
            }
            chain.push(filter.downsample(src, *w, *h));
        }
    }
    chain
}
