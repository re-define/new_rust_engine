//! Little-endian layer directory. v2 stores shared visuals once. A transition
//! between detail and proxy reads only its overlay. v1 has no shared layer.
use super::*;
use engine_jobs::io::IoContext;
use std::io::{Read, Seek, SeekFrom, Write};

const MAGIC: [u8; 8] = *b"NRECell\0";
const VERSION: u32 = 2;
const MAX_LAYER: u64 = 512 * 1024 * 1024;

impl ChunkBlueprint {
    pub fn write_binary(&self, mut dst: impl Write) -> Result<()> {
        validate_shared(self.coord, &self.shared_entities)?;
        validate_rows(self.coord, &self.proxy_entities)?;
        validate_rows(self.coord, &self.detail_entities)?;
        let layers = [
            postcard::to_stdvec(&self.shared_entities)?,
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
    cold: bool,
    ctx: Option<&mut IoContext<'_>>,
) -> Result<CellRows> {
    let trace = ctx.as_ref().map(|c| c.trace());
    let open = trace.and_then(|t| t.span("IO", "OpenCell"));
    let mut file = std::fs::File::open(path)?;
    let mut magic = [0; 8];
    if file.metadata()?.len() >= 8 {
        file.read_exact(&mut magic)?;
    }
    drop(open);
    if magic == MAGIC {
        return decode(file, coord, detail, cold, ctx);
    }
    ensure!(
        path.extension().is_none_or(|s| s != "wcell"),
        "invalid binary cell header"
    );
    file.rewind()?;
    let mut bytes = Vec::new();
    {
        let _read = trace.and_then(|t| t.span("IO", "ReadCell"));
        file.read_to_end(&mut bytes)?;
    }
    if let Some(ctx) = ctx {
        ctx.account_read(bytes.len() as u64)
    }
    let _decode = trace.and_then(|t| t.span("IO", "DecodeJSON"));
    let bp: ChunkBlueprint = serde_json::from_slice(&bytes)?;
    ensure!(bp.coord == coord, "chunk coordinate mismatch");
    Ok(CellRows {
        overlay: if detail {
            bp.detail_entities
        } else {
            bp.proxy_entities
        },
        shared: if cold { bp.shared_entities } else { Vec::new() },
    })
}

fn decode(
    mut file: impl Read + Seek,
    coord: IVec3,
    detail: bool,
    cold: bool,
    mut ctx: Option<&mut IoContext<'_>>,
) -> Result<CellRows> {
    let trace = ctx.as_ref().map(|c| c.trace());
    let read = trace.and_then(|t| t.span("IO", "ReadCellDirectory"));
    let mut bytes = [0; 16];
    file.read_exact(&mut bytes)?;
    let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let version = word(0);
    ensure!(matches!(version, 1 | VERSION), "unsupported cell schema");
    ensure!(
        IVec3::new(word(4) as i32, word(8) as i32, word(12) as i32) == coord,
        "chunk coordinate mismatch"
    );
    let mut layers = [(0, 0, 0); 3];
    let first = usize::from(version == 1);
    let header = 24 + 12 * (3 - first) as u64;
    let mut end = header;
    for entry in &mut layers[first..] {
        let mut fields = [0; 12];
        file.read_exact(&mut fields)?;
        let len = u64::from_le_bytes(fields[..8].try_into().unwrap());
        let crc = u32::from_le_bytes(fields[8..].try_into().unwrap());
        ensure!((1..=MAX_LAYER).contains(&len), "invalid layer length");
        *entry = (end, len, crc);
        end += len;
    }
    ensure!(file.seek(SeekFrom::End(0))? == end, "invalid cell length");
    if let Some(c) = &mut ctx {
        c.account_read(header)
    }
    drop(read);
    let mut read_layer = |index: usize| -> Result<Vec<EntitySpawnDesc>> {
        let (offset, len, crc) = layers[index];
        let read = trace.and_then(|t| t.span("IO", "ReadCell"));
        file.seek(SeekFrom::Start(offset))?;
        let mut payload = vec![0; len as usize];
        file.read_exact(&mut payload)?;
        if let Some(c) = &mut ctx {
            c.account_read(len);
            ensure!(!c.cancelled(), "cell cancelled");
        }
        drop(read);
        let _decode = trace.and_then(|t| t.span("IO", "DecodeCell"));
        ensure!(
            crc32fast::hash(&payload) == crc,
            "chunk layer {index} checksum failed"
        );
        let (rows, rest) = postcard::take_from_bytes(&payload)?;
        ensure!(rest.is_empty(), "trailing cell data");
        Ok(rows)
    };
    Ok(CellRows {
        shared: if cold && version == VERSION {
            read_layer(0)?
        } else {
            Vec::new()
        },
        overlay: read_layer(1 + usize::from(detail))?,
    })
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
            shared_entities: vec![EntitySpawnDesc::default()],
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
            decode(c, bp.coord, detail, false, None).map(|r| r.overlay)
        };
        let mut c = Cursor::new(bytes.as_slice());
        c.set_position(8);
        let first = decode(c, bp.coord, true, true, None)?;
        assert_eq!(first.shared.len(), 1);
        // v1 had two directory records followed by the proxy and detail data.
        let shared_len = u64::from_le_bytes(bytes[24..32].try_into()?) as usize;
        let mut legacy = [&bytes[..24], &bytes[36..60], &bytes[60 + shared_len..]].concat();
        legacy[8..12].copy_from_slice(&1u32.to_le_bytes());
        let mut v1 = Cursor::new(&legacy);
        v1.set_position(8);
        let decoded = decode(v1, bp.coord, true, true, None)?;
        assert!(decoded.shared.is_empty());
        assert_eq!(decoded.overlay[0].name, bp.detail_entities[0].name);
        let mut bad_base = bytes.clone();
        bad_base[60] ^= 1;
        let mut c = Cursor::new(bad_base.as_slice());
        c.set_position(8);
        assert!(decode(c, bp.coord, false, true, None).is_err());
        assert!(layer(&bad_base, true).is_ok());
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
                false,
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
