//! Area-preserving box reduction. Mip dimensions always round down, as on the GPU.
use super::{TextureUsage, linear_to_srgb_u8, srgb_u8_to_linear};
use crate::{MaterialAsset, material_graph::Input};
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

pub(super) type Chain = Vec<(u32, u32, Vec<u8>)>;

struct Filter {
    srgb: Option<[f32; 256]>,
    normal: bool,
    // Length of each previous mean, retained until the next reduction.
    lengths: Vec<f32>,
}

impl Filter {
    #[inline]
    fn load(&self, data: &[u8], i: usize) -> Vec4 {
        let p = &data[4 * i..][..4];
        let [r, g, b, a] = [p[0], p[1], p[2], p[3]];
        if self.normal {
            let v = (Vec3::new(r as f32, g as f32, b as f32) * (2. / 255.) - Vec3::ONE)
                .normalize_or(Vec3::Z);
            return (v * self.lengths.get(i).copied().unwrap_or(1.)).extend(0.);
        }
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
            let n = v.truncate().normalize_or(Vec3::Z);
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

    fn downsample(&mut self, src: &[u8], w: u32, h: u32) -> (u32, u32, Vec<u8>) {
        let dw = (w / 2).max(1);
        let dh = (h / 2).max(1);
        let mut out = Vec::with_capacity(dw as usize * dh as usize * 4);
        let mut lengths = if self.normal {
            Vec::with_capacity(dw as usize * dh as usize)
        } else {
            Vec::new()
        };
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
                if self.normal {
                    lengths.push(mean.truncate().length().min(1.));
                }
                out.extend_from_slice(&self.store(mean));
            }
        }
        self.lengths = lengths;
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
    build(
        rgba,
        width,
        height,
        is_srgb,
        if is_normal_map {
            TextureUsage::NormalMap
        } else {
            TextureUsage::Color
        },
        gen_mips,
    )
    .0
}

pub(super) fn build(
    rgba: &[u8],
    width: u32,
    height: u32,
    is_srgb: bool,
    usage: TextureUsage,
    gen_mips: bool,
) -> (Chain, [u16; 16]) {
    let is_normal_map = usage == TextureUsage::NormalMap;
    let (w, h) = (width.max(1), height.max(1));
    let size = w as usize * h as usize * 4;
    let mut base = rgba[..rgba.len().min(size)].to_vec();
    base.resize(size, 255);
    let mut response = [0; 16];
    let mut chain = vec![(w, h, base)];
    if gen_mips {
        let mut filter = Filter {
            lengths: Vec::new(),
            srgb: (is_srgb && !is_normal_map)
                .then(|| std::array::from_fn(|i| srgb_u8_to_linear(i as u8))),
            normal: is_normal_map,
        };
        while let Some((w, h, src)) = chain.last() {
            if *w == 1 && *h == 1 {
                break;
            }
            let next = filter.downsample(src, *w, *h);
            if is_normal_map && chain.len() < response.len() {
                // The mip describes directions. The removed dispersion is
                // carried separately as a contribution to roughness squared.
                let r = (filter.lengths.iter().map(|n| *n as f64).sum::<f64>()
                    / filter.lengths.len() as f64) as f32;
                let variance = ((1. - r) / r.max(1e-6)).clamp(0., 1.);
                response[chain.len()] = (variance * 65535.).round() as u16;
            }
            chain.push(next);
        }
    }
    (chain, response)
}

impl MaterialAsset {
    /// The same image can be a color map or serve several different
    /// cutoffs. Find the first passing input before naming a mask family.
    pub fn albedo_usage(&self) -> TextureUsage {
        if self.alpha_cutoff <= 0. || self.albedo_tex.is_none() {
            return TextureUsage::Color;
        }
        let base = self.base_color[3];
        if self
            .program
            .as_ref()
            .is_none_or(|p| p.visibility_offset() == 0)
        {
            let cutoff = (self.alpha_cutoff / base * 255.).ceil();
            return if (1.0..=255.0).contains(&cutoff) {
                TextureUsage::Cutout(cutoff as u8)
            } else {
                TextureUsage::Color
            };
        }
        let mut first = None;
        let uv_dependent = std::cell::Cell::new(false);
        let graph = self.program.as_ref().filter(|p| p.visibility_offset() != 0);
        for byte in 0..=255u8 {
            let a = base * (byte as f32 / 255.);
            let value = graph
                .and_then(|g| {
                    g.evaluate(true, |input| match input {
                        Input::Coverage => [a; 4],
                        Input::Parameter => self.parameter,
                        _ => {
                            uv_dependent.set(true);
                            [0.; 4]
                        }
                    })[3]
                })
                .map_or(a, |v| v[0]);
            if uv_dependent.get() {
                return TextureUsage::Color;
            }
            if value >= self.alpha_cutoff {
                first.get_or_insert(byte);
            } else if first.is_some() {
                return TextureUsage::Color;
            }
        }
        match first {
            Some(v) if v > 0 => TextureUsage::Cutout(v),
            _ => TextureUsage::Color,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AssetRegistry, MaterialGraph, TextureAsset, material_graph::Node};

    #[test]
    fn variance_precedes_normalization_and_survives_later_levels() {
        let flat = [128, 128, 255, 255].repeat(7 * 3);
        let (_, v) = build(&flat, 7, 3, false, TextureUsage::NormalMap, true);
        assert_eq!(v, [0; 16]);
        let crossed = [51, 128, 230, 255, 204, 128, 230, 255].repeat(32);
        let (chain, v) = build(&crossed, 8, 8, false, TextureUsage::NormalMap, true);
        assert_eq!(v[0], 0);
        for i in 1..4 {
            assert!((v[i] as f32 / 65535. - 0.25).abs() < 0.01);
            assert_eq!(chain[i].2[2], 255);
        }
    }

    #[test]
    fn cutoff_family_tracks_alpha_multiplier_and_visibility_program() {
        let mut m = MaterialAsset {
            albedo_tex: Some(AssetRegistry::new().insert_named(
                "leaf",
                TextureAsset {
                    name: "leaf".into(),
                    width: 1,
                    height: 1,
                    srgb: true,
                    rgba8: vec![255; 4],
                },
            )),
            alpha_cutoff: 0.25,
            base_color: [1., 1., 1., 0.5],
            ..Default::default()
        };
        assert_eq!(m.albedo_usage(), TextureUsage::Cutout(128));
        m.base_color[3] = 1.;
        assert_eq!(m.albedo_usage(), TextureUsage::Cutout(64));
        m.program = Some(
            MaterialGraph {
                nodes: vec![
                    Node::Input(Input::Coverage),
                    Node::Constant([0.5; 4]),
                    Node::Mul(0, 1),
                ],
                opacity: Some(2),
                ..Default::default()
            }
            .compile()
            .unwrap(),
        );
        assert_eq!(m.albedo_usage(), TextureUsage::Cutout(128));
        m.program = Some(
            MaterialGraph {
                nodes: vec![Node::Input(Input::Uv)],
                opacity: Some(0),
                ..Default::default()
            }
            .compile()
            .unwrap(),
        );
        assert_eq!(m.albedo_usage(), TextureUsage::Color);
    }
}
