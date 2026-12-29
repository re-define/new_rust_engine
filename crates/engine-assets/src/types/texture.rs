use crate::registry::Asset;

#[derive(Clone, Debug)]
pub struct TextureAsset {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub srgb: bool,
    pub rgba8: Vec<u8>,
    crc32_cache: std::sync::OnceLock<u32>,
}

impl TextureAsset {
    pub fn new(
        name: impl Into<String>,
        width: u32,
        height: u32,
        srgb: bool,
        rgba8: Vec<u8>,
    ) -> Self {
        Self {
            name: name.into(),
            width,
            height,
            srgb,
            rgba8,
            crc32_cache: std::sync::OnceLock::new(),
        }
    }

    /// Lazily computes and caches the CRC32 fingerprint of `rgba8` so repeated
    /// `BakeSurface` fingerprints sharing the same texture incur O(1) cost.
    #[inline]
    pub fn crc32(&self) -> u32 {
        *self.crc32_cache.get_or_init(|| crate::crc32(&self.rgba8))
    }

    /// Wrap-mode bilinear texel fetch shared by offline material baking (`appearance.rs`)
    /// and the CPU asset previewer (`preview/shading.rs`).
    pub(crate) fn sample_bilinear(&self, uv: glam::Vec2, srgb: bool) -> glam::Vec4 {
        let w = self.width as i32;
        let h = self.height as i32;
        if w <= 0 || h <= 0 {
            return glam::Vec4::ONE;
        }
        let st = uv.rem_euclid(glam::Vec2::ONE) * glam::Vec2::new(w as f32, h as f32)
            - glam::Vec2::splat(0.5);
        let f = st - st.floor();
        let start = st.floor().as_ivec2();
        let read = |dx: i32, dy: i32| {
            let x = (start.x + dx).rem_euclid(w) as usize;
            let y = (start.y + dy).rem_euclid(h) as usize;
            let i = (x + y * w as usize) * 4;
            let Some(p) = self.rgba8.get(i..i + 4) else {
                return glam::Vec4::ONE;
            };
            let decode = |c: u8| {
                if srgb {
                    crate::bcn::srgb_u8_to_linear(c)
                } else {
                    c as f32 / 255.
                }
            };
            glam::Vec4::new(decode(p[0]), decode(p[1]), decode(p[2]), p[3] as f32 / 255.)
        };
        read(0, 0)
            .lerp(read(1, 0), f.x)
            .lerp(read(0, 1).lerp(read(1, 1), f.x), f.y)
    }
}

impl Asset for TextureAsset {
    const TYPE_NAME: &'static str = "TextureAsset";
}
