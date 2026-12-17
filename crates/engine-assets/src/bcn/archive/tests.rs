use super::*;
use crate::{TextureAsset, TextureUsage, bake_texture, load_or_compress_texture};
use std::fs;

fn pattern(width: u32, height: u32) -> TextureAsset {
    let mut tex = TextureAsset {
        name: "odd".into(),
        width,
        height,
        srgb: true,
        rgba8: vec![0; (width * height * 4) as usize],
    };
    let mut state = 0x6412_395fu32;
    for p in tex.rgba8.chunks_exact_mut(4) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        p.copy_from_slice(&state.to_le_bytes());
    }
    tex
}

#[test]
fn warm_and_fresh_cooks_keep_only_the_root_and_read_every_tile_exactly() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let tex = pattern(513, 171);
    for (usage, bc) in [
        (TextureUsage::Color, true),
        (TextureUsage::NormalMap, true),
        (TextureUsage::Cutout(127), true),
        (TextureUsage::LinearData, false),
    ] {
        let (mem, _) = load_or_compress_texture(&tex, usage, bc, None)?;
        let full = mem.tiled_svt.unwrap();
        for expected in [false, true] {
            let (c, hit) = load_or_compress_texture(&tex, usage, bc, Some(dir.path()))?;
            assert_eq!(hit, expected);
            assert_eq!(c.format, mem.format);
            assert_eq!(c.response, mem.response);
            let t = c.tiled_svt.unwrap();
            assert_eq!(t.mips, full.mips);
            assert_eq!(t.payload.len(), t.tile_byte_size as usize);
            assert!(t.resident_bytes() < full.resident_bytes() / 4);
            let root = t.root_mip();
            assert!(t.file_block(root, 0, 0).is_none());
            assert_eq!(t.tile_bytes(root, 0, 0), full.tile_bytes(root, 0, 0));
            let (path, first) = t.file_block(0, 0, 0).unwrap();
            let mut file = File::open(path)?;
            assert_eq!(first.offset(), t.startup_bytes());
            let mut cursor = t.startup_bytes();
            for (mip, m) in t.mips.iter().enumerate().take(root as usize) {
                for y in 0..m.tiles_y {
                    for x in 0..m.tiles_x {
                        let level = mip as u32;
                        assert!(t.tile_bytes(level, x, y).is_none());
                        let (_, b) = t.file_block(level, x, y).unwrap();
                        assert_eq!(b.offset(), cursor);
                        file.seek(SeekFrom::Start(cursor))?;
                        let mut bytes = vec![0; b.stored_bytes()];
                        file.read_exact(&mut bytes)?;
                        assert_eq!(b.decode(&bytes)?, full.tile_bytes(level, x, y).unwrap());
                        cursor += b.stored_bytes() as u64;
                        bytes[0] ^= 1;
                        assert!(b.decode(&bytes).is_err());
                    }
                    assert!(t.file_block(mip as u32, m.tiles_x, y).is_none());
                }
            }
            assert_eq!(cursor, file.metadata()?.len());
        }
    }
    Ok(())
}

#[test]
fn repair_bad_headers_roots_and_detail_blocks_at_their_validation_boundary() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut tex = pattern(257, 259);
    tex.rgba8.fill(140);
    let load = || load_or_compress_texture(&tex, TextureUsage::Color, true, Some(dir.path()));
    let (first, _) = load()?;
    let tiled = first.tiled_svt.unwrap();
    let (path, b) = tiled.file_block(0, 0, 0).unwrap();
    assert!(b.stored_bytes() < b.expanded_bytes());
    let raw = fs::read(path)?;
    for offset in [0, 24, 57, size_of::<Header>(), b.offset() as usize - 1] {
        let mut invalid = raw.clone();
        invalid[offset] ^= 1;
        fs::write(path, invalid)?;
        assert!(!load()?.1);
        assert_eq!(fs::read(path)?, raw);
    }
    fs::write(path, &raw[..raw.len() - 1])?;
    assert!(!load()?.1);
    let mut damaged = raw.clone();
    damaged[b.offset() as usize] ^= 4;
    fs::write(path, damaged)?;
    // Interactive registration must not inspect a single detail page.
    assert!(load()?.1);
    assert!(!bake_texture(&tex, TextureUsage::Color, true, dir.path())?);
    assert!(bake_texture(&tex, TextureUsage::Color, true, dir.path())?);
    assert_eq!(fs::read(path)?, raw);
    Ok(())
}

#[test]
fn direct_images_preserve_aligned_mips_and_luts_and_cache_failures_are_explicit()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    for (w, h, usage, bc) in [
        (31, 17, TextureUsage::Color, true),
        (87, 67, TextureUsage::LinearData, false),
        (257, 2, TextureUsage::LutPalette, true),
    ] {
        let tex = pattern(w, h);
        let (expected, _) = load_or_compress_texture(&tex, usage, bc, None)?;
        assert!(!bake_texture(&tex, usage, bc, dir.path())?);
        let (disk, hit) = load_or_compress_texture(&tex, usage, bc, Some(dir.path()))?;
        assert!(hit && disk.tiled_svt.is_none());
        assert_eq!(disk.data, expected.data);
        assert_eq!(disk.mips.len(), expected.mips.len());
        assert!(disk.mips.iter().all(|m| m.byte_offset.is_multiple_of(16)));
        for m in &disk.mips {
            assert!(m.byte_offset + m.byte_len <= disk.data.len() as u64);
        }
    }
    let file = dir.path().join("file");
    fs::write(&file, b"do not overwrite")?;
    let tex = pattern(257, 12);
    let (fallback, hit) = load_or_compress_texture(&tex, TextureUsage::Color, false, Some(&file))?;
    assert!(!hit && fallback.tiled_svt.unwrap().tile_bytes(0, 1, 0).is_some());
    assert!(bake_texture(&tex, TextureUsage::Color, false, &file).is_err());
    assert_eq!(fs::read(&file)?, b"do not overwrite");
    Ok(())
}
