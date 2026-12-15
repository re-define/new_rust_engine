//! Versioned little-endian directory with independently checksummed layers.
//! Schema changes to EntitySpawnDesc or nested types require a new version.
use super::*;
use std::io::{Read, Seek, SeekFrom, Write};

const MAGIC: [u8; 8] = *b"NRECell\0";
const VERSION: u32 = 1;
const HEADER: u64 = 48;
const MAX_LAYER: u64 = 512 * 1024 * 1024;

impl ChunkBlueprint {
    pub fn write_binary(&self, mut dst: impl Write) -> Result<()> {
        validate_rows(self.coord, &self.proxy_entities)?;
        validate_rows(self.coord, &self.detail_entities)?;
        let layers = [
            postcard::to_stdvec(&self.proxy_entities)?,
            postcard::to_stdvec(&self.detail_entities)?,
        ];
        dst.write_all(&MAGIC)?;
        dst.write_all(&VERSION.to_le_bytes())?;
        for c in self.coord.to_array() {
            dst.write_all(&c.to_le_bytes())?;
        }
        for payload in &layers {
            let len = payload.len() as u64;
            ensure!(len <= MAX_LAYER, "chunk layer too large");
            dst.write_all(&len.to_le_bytes())?;
            dst.write_all(&crc32fast::hash(payload).to_le_bytes())?;
        }
        for layer in layers {
            dst.write_all(&layer)?;
        }
        dst.flush()?;
        Ok(())
    }
}

pub(super) fn read(
    path: &std::path::Path,
    coord: IVec3,
    detail: bool,
    ctx: Option<&mut engine_jobs::io::IoContext<'_>>,
) -> Result<Vec<EntitySpawnDesc>> {
    let trace = ctx.as_ref().map(|c| c.trace());
    let read = trace.and_then(|t| t.span("IO", "ReadCell"));
    let mut file = std::fs::File::open(path)?;
    let mut magic = [0; 8];
    if file.metadata()?.len() >= 8 {
        file.read_exact(&mut magic)?;
    }
    if magic == MAGIC {
        return decode(file, coord, detail, ctx, read);
    }
    ensure!(
        path.extension().is_none_or(|s| s != "wcell"),
        "invalid binary cell header"
    );
    file.rewind()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    drop(read);
    if let Some(ctx) = ctx {
        ctx.account_read(bytes.len() as u64)
    }
    let _decode = trace.and_then(|t| t.span("IO", "DecodeJSON"));
    let bp: ChunkBlueprint = serde_json::from_slice(&bytes)?;
    ensure!(bp.coord == coord, "chunk coordinate mismatch");
    Ok(if detail {
        bp.detail_entities
    } else {
        bp.proxy_entities
    })
}

fn decode(
    mut file: impl Read + Seek,
    coord: IVec3,
    detail: bool,
    ctx: Option<&mut engine_jobs::io::IoContext<'_>>,
    read: Option<engine_core::trace::Span<'_>>,
) -> Result<Vec<EntitySpawnDesc>> {
    let mut bytes = [0; 40];
    file.read_exact(&mut bytes)?;
    let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    ensure!(word(0) == VERSION, "unsupported cell schema");
    ensure!(
        IVec3::new(word(4) as i32, word(8) as i32, word(12) as i32) == coord,
        "chunk coordinate mismatch"
    );
    let len = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
    let (proxy, full) = (len(16), len(28));
    ensure!(
        proxy <= MAX_LAYER && full <= MAX_LAYER && proxy > 0 && full > 0,
        "invalid layer length"
    );
    ensure!(
        file.seek(SeekFrom::End(0))? == HEADER + proxy + full,
        "invalid cell length"
    );
    let (offset, len, crc) = if detail {
        (HEADER + proxy, full, word(36))
    } else {
        (HEADER, proxy, word(24))
    };
    file.seek(SeekFrom::Start(offset))?;
    let mut payload = vec![0; len as usize];
    file.read_exact(&mut payload)?;
    drop(read);
    let _decode = if let Some(ctx) = ctx {
        ctx.account_read(HEADER + len);
        ensure!(!ctx.cancelled(), "cell cancelled");
        ctx.trace().span("IO", "DecodeCell")
    } else {
        None
    };
    ensure!(
        crc32fast::hash(&payload) == crc,
        "chunk layer checksum failed"
    );
    let (rows, rest) = postcard::take_from_bytes(&payload)?;
    ensure!(rest.is_empty(), "trailing cell data");
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    #[test]
    fn layers_are_independent_versioned_and_checked() -> Result<()> {
        let mut bytes = Vec::new();
        let bp = ChunkBlueprint {
            coord: IVec3::NEG_X,
            proxy_entities: vec![EntitySpawnDesc::default()],
            detail_entities: vec![EntitySpawnDesc {
                name: "杉木🌲".into(),
                world_position: DVec3::new(12345678.125, 3., -4.3),
                tags: engine_core::EntityTags(1 << 100),
                light: Some(crate::LightComponent::point([1.; 3], 12., 4., 0.1)),
                ..Default::default()
            }],
        };
        bp.write_binary(&mut bytes)?;
        let layer = |data: &[u8], detail| {
            let mut c = Cursor::new(data);
            c.set_position(8);
            decode(c, bp.coord, detail, None, None)
        };
        let rows = layer(&bytes, true)?;
        assert_eq!(rows[0].name, bp.detail_entities[0].name);
        assert_eq!(rows[0].world_position, bp.detail_entities[0].world_position);
        assert_eq!(rows[0].tags.0, 1 << 100);
        assert_eq!(rows[0].light.unwrap().intensity, 12.);
        assert!(
            decode(
                {
                    let mut c = Cursor::new(&bytes);
                    c.set_position(8);
                    c
                },
                IVec3::X,
                false,
                None,
                None
            )
            .is_err()
        );
        assert!(layer(&bytes[..bytes.len() - 1], false).is_err());
        *bytes.last_mut().unwrap() ^= 1;
        assert!(layer(&bytes, true).is_err());
        assert_eq!(layer(&bytes, false)?.len(), 1);
        bytes[8] = 77;
        assert!(layer(&bytes, false).is_err());
        Ok(())
    }
}
