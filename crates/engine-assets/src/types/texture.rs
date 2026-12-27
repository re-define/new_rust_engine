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
}

impl Asset for TextureAsset {
    const TYPE_NAME: &'static str = "TextureAsset";
}
