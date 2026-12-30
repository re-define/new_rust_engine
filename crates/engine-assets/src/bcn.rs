//! Texture baking for direct GPU images and virtual pages.
mod archive;
mod cook;
mod coverage;
mod encode;
mod mip;

pub use archive::TileBlock;
pub use cook::{TextureBake, load_or_compress_texture};
pub use encode::{
    compress_rgba8_to_bc5, compress_rgba8_to_bc7, encode_bc5_block, encode_bc7_mode6_block,
};
pub use mip::generate_rgba8_mip_chain;

use std::path::Path;
use std::sync::Arc;

pub const VTEX_MAGIC: [u8; 4] = *b"VTEX";
pub const VTEX_VERSION: u32 = 5;

/// Each 128² logical tile includes four wrap texels on each side. The
/// 136² physical footprint is block aligned for BC5 and BC7.
pub const SVT_TILE_INNER: u32 = 128;
pub const SVT_TILE_BORDER: u32 = 4;
pub const SVT_TILE_STRIDE: u32 = SVT_TILE_INNER + SVT_TILE_BORDER * 2; // 136 px

/// 128 tiles on each axis. The renderer asserts that its feedback fields fit this range.
pub const SVT_MAX_DIMENSION: u32 = SVT_TILE_INNER * 128;

/// Semantic usage of a `TextureAsset` determining its GPU block format & mip filter space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureUsage {
    /// Color texture (honors `TextureAsset::srgb` for linear-space mip filtering & `BC7_SRGB`).
    Color,
    /// First 8-bit opacity sample accepted by the authored coverage rule.
    Cutout(u8),
    /// Tangent-space normal map (re-normalizes mip vectors & encodes 2-channel `BC5_UNORM`).
    NormalMap,
    /// Linear data texture such as ORM / roughness / masks (`BC7_UNORM`).
    LinearData,
    /// Unfiltered discrete lookup palette (`RGBA8_UNORM`, no mip chain, never paged).
    LutPalette,
}

impl TextureUsage {
    pub const fn is_color(self) -> bool {
        matches!(self, Self::Color | Self::Cutout(_))
    }
    pub const fn cutoff(self) -> u8 {
        if let Self::Cutout(v) = self { v } else { 0 }
    }
}

/// Physical GPU block format chosen for a compressed `TextureAsset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CompressedFormat {
    Rgba8Unorm = 0,
    Bc7Srgb = 1,
    Bc7Unorm = 2,
    Bc5Unorm = 3,
}

impl CompressedFormat {
    pub fn is_bc(&self) -> bool {
        !matches!(self, Self::Rgba8Unorm)
    }

    /// Exact byte size of one `SVT_TILE_STRIDE × SVT_TILE_STRIDE` (`136×136`) bordered SVT tile.
    #[inline]
    pub const fn svt_tile_bytes(self) -> usize {
        match self {
            Self::Rgba8Unorm => (SVT_TILE_STRIDE as usize) * (SVT_TILE_STRIDE as usize) * 4,
            Self::Bc7Srgb | Self::Bc7Unorm | Self::Bc5Unorm => {
                let bx = (SVT_TILE_STRIDE / 4) as usize; // 34 blocks
                bx * bx * 16 // 18,496 bytes
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct CompressedMipLevel {
    pub width: u32,
    pub height: u32,
    pub byte_offset: u64,
    pub byte_len: u64,
}

/// One mip of the tiled pyramid, independent of the backing store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvtMipDesc {
    pub width: u32,
    pub height: u32,
    pub tiles_x: u32,
    pub tiles_y: u32,
    /// Flat tile index of `(tx = 0, ty = 0)` in the logical pyramid.
    pub first_tile_index: u32,
}

impl SvtMipDesc {
    /// Dense mip directory shared by the cooker, file reader and procedural producers.
    pub fn pyramid(mut width: u32, mut height: u32) -> anyhow::Result<Vec<Self>> {
        anyhow::ensure!(
            (1..=SVT_MAX_DIMENSION).contains(&width) && (1..=SVT_MAX_DIMENSION).contains(&height),
            "invalid virtual texture size {width}×{height}, supported range per axis is 1..={SVT_MAX_DIMENSION}"
        );
        let mut mips = Vec::new();
        let mut first_tile_index = 0;
        loop {
            let tiles_x = width.div_ceil(SVT_TILE_INNER);
            let tiles_y = height.div_ceil(SVT_TILE_INNER);
            mips.push(Self {
                width,
                height,
                tiles_x,
                tiles_y,
                first_tile_index,
            });
            if tiles_x == 1 && tiles_y == 1 {
                return Ok(mips);
            }
            first_tile_index += tiles_x * tiles_y;
            width = (width / 2).max(1);
            height = (height / 2).max(1);
        }
    }
}

#[derive(Clone, Debug)]
pub struct SvtTiledData {
    pub mips: Vec<SvtMipDesc>,
    pub tile_byte_size: u32,
    pub total_tiles: u32,
    // Fresh or cacheless cook: all tiles. File-backed: only the pinned root.
    payload: Vec<u8>,
    directory: Option<archive::Directory>,
}

impl SvtTiledData {
    pub fn root_mip(&self) -> u32 {
        self.mips.len().saturating_sub(1) as u32
    }
    fn index(&self, mip: u32, tx: u32, ty: u32) -> Option<usize> {
        let m = self.mips.get(mip as usize)?;
        if tx >= m.tiles_x || ty >= m.tiles_y {
            return None;
        }
        Some((m.first_tile_index + ty * m.tiles_x + tx) as usize)
    }

    /// Never blocks. File-backed detail is accessed through `file_block`.
    pub fn tile_bytes(&self, mip: u32, tx: u32, ty: u32) -> Option<&[u8]> {
        let index = self.index(mip, tx, ty)?;
        if self.directory.is_some() {
            return (mip == self.root_mip()).then_some(&self.payload);
        }
        let stride = self.tile_byte_size as usize;
        let start = index.checked_mul(stride)?;
        self.payload.get(start..start.checked_add(stride)?)
    }

    pub fn file_block(&self, mip: u32, tx: u32, ty: u32) -> Option<(&Arc<Path>, TileBlock)> {
        let d = self.directory.as_ref()?;
        Some((&d.path, *d.blocks.get(self.index(mip, tx, ty)?)?))
    }
    pub fn resident_bytes(&self) -> u64 {
        let directory = self
            .directory
            .as_ref()
            .map_or(0, |d| size_of_val(d.blocks.as_ref()));
        (directory + self.payload.len() + size_of_val(self.mips.as_slice())) as u64
    }
    /// Bytes read from the archive before any asynchronous detail requests.
    pub fn startup_bytes(&self) -> u64 {
        self.directory.as_ref().map_or(0, |d| d.startup_bytes)
    }
}

#[derive(Clone, Debug)]
pub struct CompressedTexture {
    /// Per-mip roughness variance (normal) or coverage calibration (cutout).
    pub response: [u16; 16],
    pub format: CompressedFormat,
    pub width: u32,
    pub height: u32,
    /// Populated for direct small textures (`<= 128×128` or `LutPalette`); empty for tiled SVT.
    pub mips: Vec<CompressedMipLevel>,
    /// Contiguous packed payload for direct mip levels (16-byte aligned per mip).
    pub data: Vec<u8>,
    /// Populated for large streamable textures (`> 128px`) backed by compressed SVT physical pools.
    pub tiled_svt: Option<SvtTiledData>,
}

// =============================================================================
// Accurate sRGB <-> Linear Conversion LUTs
// =============================================================================

fn srgb_u8_to_linear_lut() -> &'static [f32; 256] {
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let s = (i as f32) * (1.0 / 255.0);
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        })
    })
}

#[inline]
pub(crate) fn srgb_u8_to_linear(v: u8) -> f32 {
    srgb_u8_to_linear_lut()[v as usize]
}

#[inline]
pub fn linear_to_srgb_u8(l: f32) -> u8 {
    let c = l.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests;
