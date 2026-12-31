//! VTEX v5. Directory and pinned root form one sequential prefix. Each detail
//! tile is independently checksummed and optionally LZ4 encoded. Its decoded
//! bytes are already in the upload format. No page depends on another page.
use super::{
    CompressedFormat, CompressedMipLevel, CompressedTexture, SvtMipDesc, SvtTiledData, VTEX_MAGIC,
    VTEX_VERSION,
};
use bytemuck::{Pod, Zeroable};
use std::{
    fs::File,
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Arc,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, PartialEq)]
struct Header {
    magic: [u8; 4],
    version: u32,
    format: u32,
    width: u32,
    height: u32,
    tiles: u32,
    key: [u8; 16],
    response: [u16; 16],
    crc: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Record {
    stored: u32,
    crc: u32,
}

impl Header {
    fn new(key: u128, format: CompressedFormat, width: u32, height: u32, tiles: u32) -> Self {
        Self {
            magic: VTEX_MAGIC,
            version: VTEX_VERSION,
            format: format as u32,
            width,
            height,
            tiles,
            key: key.to_le_bytes(),
            response: [0; 16],
            crc: 0,
        }
    }
    fn checksum(mut self, records: &[Record]) -> u32 {
        self.crc = 0;
        let mut crc = crc32fast::Hasher::new();
        crc.update(bytemuck::bytes_of(&self));
        crc.update(bytemuck::cast_slice(records));
        crc.finalize()
    }
}

/// The address and checksum can travel to an IO worker without borrowing
/// a descriptor, holding a file handle or retaining any of the other tiles.
#[derive(Clone, Copy, Debug)]
pub struct TileBlock {
    offset: u32,
    stored: u32,
    crc: u32,
    expanded: u32,
}

impl TileBlock {
    pub fn offset(self) -> u64 {
        self.offset.into()
    }
    pub fn stored_bytes(self) -> usize {
        self.stored as usize
    }
    pub fn expanded_bytes(self) -> usize {
        self.expanded as usize
    }

    pub fn decode(self, bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
        let mut tile = Vec::new();
        self.verify_and_expand(bytes, &mut tile)?;
        if self.stored == self.expanded {
            return Ok(bytes.to_vec());
        }
        Ok(tile)
    }

    /// Raw tiles only need a CRC check. Offline audits can discard expanded
    /// bytes immediately and reuse this scratch for all compressed tiles.
    fn verify_and_expand(self, bytes: &[u8], scratch: &mut Vec<u8>) -> anyhow::Result<()> {
        anyhow::ensure!(
            bytes.len() == self.stored_bytes() && crate::crc32(bytes) == self.crc,
            "VTEX tile CRC32 or size mismatch at {}",
            self.offset
        );
        if self.stored == self.expanded {
            return Ok(());
        }
        scratch.resize(self.expanded_bytes(), 0);
        let n = lz4_flex::block::decompress_into(bytes, scratch)?;
        anyhow::ensure!(
            n == scratch.len(),
            "VTEX decoded length mismatch at {}",
            self.offset
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(super) struct Directory {
    pub path: Arc<Path>,
    pub blocks: Box<[TileBlock]>,
    pub startup_bytes: u64,
}

/// Direct images have a deterministic upload layout, including the Vulkan
/// transfer alignment between mips. No offsets from disk reach the driver.
pub(super) fn direct_mips(
    mut w: u32,
    mut h: u32,
    format: CompressedFormat,
    mipmapped: bool,
) -> Vec<CompressedMipLevel> {
    let mut out = Vec::new();
    let mut cursor = 0u64;
    loop {
        let len = if format.is_bc() {
            u64::from(w.div_ceil(4)) * u64::from(h.div_ceil(4)) * 16
        } else {
            u64::from(w) * u64::from(h) * 4
        };
        out.push(CompressedMipLevel {
            width: w,
            height: h,
            byte_offset: cursor,
            byte_len: len,
        });
        if !mipmapped || (w == 1 && h == 1) {
            break;
        }
        cursor = (cursor + len).next_multiple_of(16);
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    out
}

pub(super) fn save(path: &Path, key: u128, tex: &CompressedTexture) -> io::Result<()> {
    let tiled = tex.tiled_svt.as_ref();
    let count = tiled.map_or(0, |s| s.total_tiles);
    let mut h = Header::new(key, tex.format, tex.width, tex.height, count);
    h.response = tex.response;
    crate::cache::publish(path, |f| {
        let mut index = Vec::with_capacity(count.max(1) as usize);
        let start = size_of::<Header>() + count.max(1) as usize * size_of::<Record>();
        f.seek(SeekFrom::Start(start as u64))?;
        let mut file = BufWriter::new(f);
        let mut append = |block: &[u8]| -> io::Result<()> {
            index.push(Record {
                stored: u32::try_from(block.len()).map_err(io::Error::other)?,
                crc: crate::crc32(block),
            });
            file.write_all(block)
        };
        if let Some(t) = tiled {
            let stride = t.tile_byte_size as usize;
            let mut tiles = t.payload.chunks_exact(stride);
            let root = tiles.next_back().expect("a cooked texture has a root");
            let mut buf = vec![0; lz4_flex::block::get_maximum_output_size(stride)];
            for tile in std::iter::once(root).chain(tiles) {
                let n = lz4_flex::block::compress_into(tile, &mut buf).map_err(io::Error::other)?;
                append(if n < stride { &buf[..n] } else { tile })?;
            }
        } else {
            append(&tex.data)?;
        }
        h.crc = h.checksum(&index);
        file.rewind()?;
        file.write_all(bytemuck::bytes_of(&h))?;
        file.write_all(bytemuck::cast_slice(&index))?;
        file.flush()
    })
}

/// Both allocation bounds and the expected number of tiles come from the
/// source asset, never from untrusted archive lengths. Only an offline audit
/// checks the optional detail stream eagerly.
pub(super) fn open(
    path: &Path,
    key: u128,
    format: CompressedFormat,
    extent: [u32; 2],
    layout: Option<&[SvtMipDesc]>,
    mipmapped: bool,
    audit: bool,
) -> Option<CompressedTexture> {
    let [width, height] = extent;
    let tiles = layout.map_or(0, |m| m.last().unwrap().first_tile_index + 1);
    let mut f = File::open(path).ok()?;
    let mut h = Header::zeroed();
    f.read_exact(bytemuck::bytes_of_mut(&mut h)).ok()?;
    let mut expected = Header::new(key, format, width, height, tiles);
    expected.response = h.response;
    expected.crc = h.crc;
    if h != expected {
        return None;
    }
    let mut index = vec![Record::zeroed(); tiles.max(1) as usize];
    f.read_exact(bytemuck::cast_slice_mut(&mut index)).ok()?;
    if h.checksum(&index) != h.crc {
        return None;
    }
    let start = (size_of::<Header>() + size_of_val(index.as_slice())) as u64;
    let file_len = f.metadata().ok()?.len();
    let mut tex = CompressedTexture {
        width,
        height,
        format,
        response: h.response,
        mips: Vec::new(),
        data: Vec::new(),
        tiled_svt: None,
    };
    if let Some(mips) = layout {
        let expanded = format.svt_tile_bytes() as u32;
        let mut offset = u32::try_from(start).ok()?;
        let mut blocks = Vec::with_capacity(index.len());
        for Record { stored, crc } in index {
            if stored == 0 || stored > expanded {
                return None;
            }
            blocks.push(TileBlock {
                offset,
                stored,
                crc,
                expanded,
            });
            offset = offset.checked_add(stored)?;
        }
        if u64::from(offset) != file_len {
            return None;
        }
        let root = blocks.remove(0);
        let mut bytes = vec![0; root.stored_bytes()];
        f.read_exact(&mut bytes).ok()?;
        let payload = root.decode(&bytes).ok()?;
        if audit {
            let mut scratch = Vec::new();
            for block in &blocks {
                bytes.resize(block.stored_bytes(), 0);
                f.read_exact(&mut bytes).ok()?;
                block.verify_and_expand(&bytes, &mut scratch).ok()?;
            }
        }
        tex.tiled_svt = Some(SvtTiledData {
            mips: mips.to_vec(),
            tile_byte_size: expanded,
            total_tiles: tiles,
            payload,
            directory: Some(Directory {
                path: Arc::from(path),
                blocks: blocks.into_boxed_slice(),
                startup_bytes: start + u64::from(root.stored),
            }),
        });
    } else {
        let mips = direct_mips(width, height, format, mipmapped);
        let last = mips.last()?;
        let size = last.byte_offset.checked_add(last.byte_len)?;
        if u64::from(index[0].stored) != size || start.checked_add(size)? != file_len {
            return None;
        }
        let mut data = vec![0; usize::try_from(size).ok()?];
        f.read_exact(&mut data).ok()?;
        if crate::crc32(&data) != index[0].crc {
            return None;
        }
        tex.mips = mips;
        tex.data = data;
    }
    Some(tex)
}

#[cfg(test)]
mod tests;
