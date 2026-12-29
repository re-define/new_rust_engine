//! Texture baking for direct GPU images and virtual pages.
mod archive;
mod coverage;
mod encode;
mod mip;

pub use archive::TileBlock;
pub use encode::{
    compress_rgba8_to_bc5, compress_rgba8_to_bc7, encode_bc5_block, encode_bc7_mode6_block,
};
pub use mip::generate_rgba8_mip_chain;

use crate::types::TextureAsset;
use sha2::{Digest, Sha256};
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

#[inline]
pub(crate) fn srgb_u8_to_linear(v: u8) -> f32 {
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    let table = LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let s = (i as f32) * (1.0 / 255.0);
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        })
    });
    table[v as usize]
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

/// Extract a `136×136` bordered RGBA8 tile (`128×128` + `4px` seamless wrap border)
/// directly from an already linear-space filtered mip buffer `(mw, mh)`.
fn extract_bordered_mip_tile(
    mip_rgba: &[u8],
    mw: u32,
    mh: u32,
    tx: u32,
    ty: u32,
    out_rgba: &mut [u8],
) {
    let stride = SVT_TILE_STRIDE as i32;
    let border = SVT_TILE_BORDER as i32;
    let inner = SVT_TILE_INNER as i32;
    let iw = mw.max(1) as i32;
    let ih = mh.max(1) as i32;
    let base_x = (tx as i32) * inner;
    let base_y = (ty as i32) * inner;
    for py in 0..stride {
        let sy = (base_y + py - border).rem_euclid(ih) as usize;
        let src_row = sy * (iw as usize) * 4;
        let dst_row = (py as usize) * (stride as usize) * 4;
        for px in 0..stride {
            let sx = (base_x + px - border).rem_euclid(iw) as usize;
            let s = src_row + sx * 4;
            let d = dst_row + (px as usize) * 4;
            out_rgba[d..d + 4].copy_from_slice(&mip_rgba[s..s + 4]);
        }
    }
}

/// Cook a direct mip chain or a bordered tile pyramid, reusing a validated cache if present.
pub fn load_or_compress_texture(
    tex: &TextureAsset,
    usage: TextureUsage,
    allow_bc: bool,
    cache_dir: Option<&Path>,
) -> anyhow::Result<(CompressedTexture, bool)> {
    let layout = TextureLayout::new(tex, usage, allow_bc);
    let cache = cache_dir.map(|dir| (dir, layout.key(tex)));
    load_texture(tex, layout, cache, false)
}

/// One immutable bake item. The baker deduplicates on the exact archive key
/// before encoding. Keeping the source Arc also pins the keyed pixel revision.
pub struct TextureBake {
    tex: Arc<TextureAsset>,
    layout: TextureLayout,
    key: u128,
}

impl TextureBake {
    pub fn new(tex: Arc<TextureAsset>, usage: TextureUsage, allow_bc: bool) -> Self {
        let layout = TextureLayout::new(&tex, usage, allow_bc);
        let key = layout.key(&tex);
        Self { tex, layout, key }
    }

    pub fn key(&self) -> u128 {
        self.key
    }

    /// Audit all blocks, repair corrupt hits and report persistence errors.
    pub fn bake(&self, dir: &Path) -> anyhow::Result<bool> {
        load_texture(&self.tex, self.layout, Some((dir, self.key)), true).map(|(_, hit)| hit)
    }
}

#[derive(Clone, Copy)]
struct TextureLayout {
    usage: TextureUsage,
    format: CompressedFormat,
    gen_mips: bool,
    use_svt: bool,
}

impl TextureLayout {
    fn new(tex: &TextureAsset, usage: TextureUsage, allow_bc: bool) -> Self {
        let is_lut = usage == TextureUsage::LutPalette;
        let is_normal = usage == TextureUsage::NormalMap;
        let is_srgb = usage.is_color() && tex.srgb;

        let use_svt = !is_lut && (tex.width > SVT_TILE_INNER || tex.height > SVT_TILE_INNER);
        let gen_mips = use_svt || (!is_lut && tex.width >= 8 && tex.height >= 8);
        let use_bc = allow_bc && gen_mips;
        let format = if !use_bc {
            CompressedFormat::Rgba8Unorm
        } else if is_normal {
            CompressedFormat::Bc5Unorm
        } else if is_srgb {
            CompressedFormat::Bc7Srgb
        } else {
            CompressedFormat::Bc7Unorm
        };
        Self {
            usage,
            format,
            gen_mips,
            use_svt,
        }
    }

    fn key(self, tex: &TextureAsset) -> u128 {
        compute_texture_hash(tex, self.format, self.gen_mips, self.use_svt, self.usage)
    }
}

fn load_texture(
    tex: &TextureAsset,
    layout: TextureLayout,
    cache: Option<(&Path, u128)>,
    audit: bool,
) -> anyhow::Result<(CompressedTexture, bool)> {
    let pixels = u64::from(tex.width) * u64::from(tex.height);
    anyhow::ensure!(
        pixels > 0 && pixels.checked_mul(4) == Some(tex.rgba8.len() as u64),
        "texture {} expected {}x{} RGBA8, received {} bytes",
        tex.name,
        tex.width,
        tex.height,
        tex.rgba8.len()
    );
    let TextureLayout {
        usage,
        format,
        gen_mips,
        use_svt,
    } = layout;
    let is_srgb = usage.is_color() && tex.srgb;
    // Even a one-pixel strip occupies full bordered tiles in a format-specific pool.
    let tiled_layout = use_svt
        .then(|| SvtMipDesc::pyramid(tex.width, tex.height))
        .transpose()?;
    let cache = cache.map(|(dir, key)| (dir.join(format!("vtex_{key:032x}.vtex")), key));
    let open = |path: &Path, key| {
        archive::open(
            path,
            key,
            format,
            [tex.width, tex.height],
            tiled_layout.as_deref(),
            gen_mips,
            audit,
        )
    };
    if let Some((path, key)) = &cache
        && let Some(cached) = open(path, *key)
    {
        return Ok((cached, true));
    }
    let (rgba_mips, response) =
        mip::build(&tex.rgba8, tex.width, tex.height, is_srgb, usage, gen_mips);

    let mut compressed = if let Some(svt_mips) = &tiled_layout {
        CompressedTexture {
            response,
            format,
            width: tex.width,
            height: tex.height,
            mips: Vec::new(),
            data: Vec::new(),
            tiled_svt: Some(encode_tiles(svt_mips, &rgba_mips, format, audit)),
        }
    } else {
        let mut data = Vec::new();
        let mips = archive::direct_mips(tex.width, tex.height, format, gen_mips);
        debug_assert_eq!(mips.len(), rgba_mips.len());
        for (m, (mw, mh, rgba)) in mips.iter().zip(rgba_mips) {
            data.resize(m.byte_offset as usize, 0);
            let encoded = match format {
                CompressedFormat::Rgba8Unorm => rgba,
                CompressedFormat::Bc7Srgb | CompressedFormat::Bc7Unorm => {
                    compress_rgba8_to_bc7(&rgba, mw, mh)
                }
                CompressedFormat::Bc5Unorm => compress_rgba8_to_bc5(&rgba, mw, mh),
            };
            debug_assert_eq!(encoded.len() as u64, m.byte_len);
            data.extend_from_slice(&encoded);
        }
        CompressedTexture {
            response,
            format,
            width: tex.width,
            height: tex.height,
            mips,
            data,
            tiled_svt: None,
        }
    };

    if let TextureUsage::Cutout(threshold) = usage {
        coverage::calibrate(&mut compressed, &tex.rgba8, threshold);
    }
    if let Some((path, key)) = cache {
        match archive::save(&path, key, &compressed) {
            Ok(()) => {
                if let Some(saved) = open(&path, key) {
                    return Ok((saved, false));
                }
                anyhow::ensure!(
                    !audit,
                    "VTEX verification failed after writing {}",
                    path.display()
                );
            }
            Err(e) if audit => return Err(e.into()),
            Err(_) => {}
        }
    }
    Ok((compressed, false))
}

fn encode_tiles(
    svt_mips: &[SvtMipDesc],
    rgba_mips: &[(u32, u32, Vec<u8>)],
    format: CompressedFormat,
    audit: bool,
) -> SvtTiledData {
    let mut tile_jobs = Vec::new();
    for (mip, m) in svt_mips.iter().enumerate() {
        for y in 0..m.tiles_y {
            for x in 0..m.tiles_x {
                tile_jobs.push((mip, x, y));
            }
        }
    }
    let total_tiles = tile_jobs.len();
    let tile_byte_size = format.svt_tile_bytes();
    let mut tile_data = vec![0u8; total_tiles * tile_byte_size];

    // Parallelize BC7/BC5 tile encoding across available CPU threads when invoked directly;
    // when `audit == true` (offline `engine-baker`), the caller already saturates `WorkerPool`
    // across textures so run single-threaded per texture to avoid N×N thread oversubscription!
    let threads = if audit {
        1
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(total_tiles.max(1))
    };
    let encode_range = |start_tile: usize, out_chunk: &mut [u8]| {
        let count = out_chunk.len() / tile_byte_size;
        let mut scratch = vec![0u8; (SVT_TILE_STRIDE as usize) * (SVT_TILE_STRIDE as usize) * 4];
        for local_i in 0..count {
            let (mip_idx, tx, ty) = tile_jobs[start_tile + local_i];
            let (mw, mh, ref mip_buf) = rgba_mips[mip_idx];
            extract_bordered_mip_tile(mip_buf, mw, mh, tx, ty, &mut scratch);
            let dst = &mut out_chunk[local_i * tile_byte_size..(local_i + 1) * tile_byte_size];
            match format {
                CompressedFormat::Rgba8Unorm => dst.copy_from_slice(&scratch),
                CompressedFormat::Bc7Srgb | CompressedFormat::Bc7Unorm => {
                    let enc = compress_rgba8_to_bc7(&scratch, SVT_TILE_STRIDE, SVT_TILE_STRIDE);
                    dst.copy_from_slice(&enc);
                }
                CompressedFormat::Bc5Unorm => {
                    let enc = compress_rgba8_to_bc5(&scratch, SVT_TILE_STRIDE, SVT_TILE_STRIDE);
                    dst.copy_from_slice(&enc);
                }
            }
        }
    };
    if threads <= 1 {
        encode_range(0, &mut tile_data);
    } else {
        let chunk_tiles = total_tiles.div_ceil(threads).max(1);
        std::thread::scope(|s| {
            for (chunk_idx, out_chunk) in tile_data
                .chunks_mut(chunk_tiles * tile_byte_size)
                .enumerate()
            {
                let start_tile = chunk_idx * chunk_tiles;
                s.spawn(move || encode_range(start_tile, out_chunk));
            }
        });
    }

    SvtTiledData {
        mips: svt_mips.to_vec(),
        tile_byte_size: tile_byte_size as u32,
        total_tiles: total_tiles as u32,
        payload: tile_data,
        directory: None,
    }
}

fn compute_texture_hash(
    tex: &TextureAsset,
    format: CompressedFormat,
    gen_mips: bool,
    use_svt: bool,
    usage: TextureUsage,
) -> u128 {
    let mut h = Sha256::new();
    h.update(VTEX_MAGIC);
    h.update(VTEX_VERSION.to_le_bytes());
    h.update((format as u32).to_le_bytes());
    h.update([
        u8::from(gen_mips),
        u8::from(use_svt),
        match usage {
            TextureUsage::Color => 0,
            TextureUsage::NormalMap => 1,
            TextureUsage::LinearData => 2,
            TextureUsage::LutPalette => 3,
            TextureUsage::Cutout(_) => 4,
        },
        usage.cutoff(),
        u8::from(tex.srgb),
    ]);
    if usage.cutoff() != 0 {
        h.update(b"decoded-coverage-v1");
    }
    h.update(SVT_TILE_INNER.to_le_bytes());
    h.update(SVT_TILE_BORDER.to_le_bytes());
    h.update(tex.width.to_le_bytes());
    h.update(tex.height.to_le_bytes());
    h.update(&tex.rgba8);
    u128::from_le_bytes(h.finalize()[..16].try_into().unwrap())
}

#[cfg(test)]
mod tests;
