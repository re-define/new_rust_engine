//! Little-endian layer directory for `.wcell` binary chunk files.
//! - v1: 2 layers (`proxy`, `detail`)
//! - v2: 3 layers (`shared`, `proxy`, `detail`)
//! - v3: 4 layers (`shared`, `proxy`, `detail`, `fast_geo` zero-entity static batch)
//!
//! - v4: same directory, no serialized physics handle in each collider
//!
//! Under UE-aligned 3-state streaming (`Unloaded / Loaded / Activated`), a cold load
//! reads `shared`, `detail`, and `fast_geo` once (ignoring legacy `proxy` slots).
//! Decoding maintains full backward compatibility with v1, v2, and v3 archives.

use super::*;
use crate::fast_geo::FastGeoPage;
use engine_jobs::io::IoContext;
use std::io::{Read, Seek, SeekFrom, Write};

const MAGIC: [u8; 8] = *b"NRECell\0";
const VERSION: u32 = 4;
const MAX_LAYER: u64 = 512 * 1024 * 1024;

impl ChunkBlueprint {
    pub fn write_binary(&self, mut dst: impl Write) -> Result<CellFileInfo> {
        validate_shared(self.coord, &self.shared_entities)?;
        validate_rows(self.coord, &self.detail_entities)?;
        if let Some(ref fg) = self.fast_geo {
            source::validate_main_page(fg, self.coord)?;
        }
        let empty_legacy_proxy: &[EntitySpawnDesc] = &[];
        let layers = [
            postcard::to_stdvec(&self.shared_entities)?,
            postcard::to_stdvec(empty_legacy_proxy)?,
            postcard::to_stdvec(&self.detail_entities)?,
            postcard::to_stdvec(&self.fast_geo.as_deref())?,
        ];
        let info = CellFileInfo {
            file_bytes: 24
                + layers
                    .iter()
                    .map(|layer| 12 + layer.len() as u64)
                    .sum::<u64>(),
            decoded_bytes: source::payload_bytes(
                &self.detail_entities,
                &self.shared_entities,
                self.fast_geo.as_deref(),
            ),
            content_bounds: self.content_bounds,
        };
        info.validate()?;
        dst.write_all(&MAGIC)?;
        dst.write_all(&VERSION.to_le_bytes())?;
        for c in self.coord.to_array() {
            dst.write_all(&c.to_le_bytes())?;
        }
        for payload in &layers {
            let len = payload.len() as u64;
            ensure!(len <= MAX_LAYER, "chunk layer too large");
            dst.write_all(&len.to_le_bytes())?;
            dst.write_all(&engine_assets::crc32(payload).to_le_bytes())?;
        }
        for layer in layers {
            dst.write_all(&layer)?;
        }
        dst.flush()?;
        Ok(info)
    }
}

pub(super) fn read(
    path: &std::path::Path,
    coord: IVec3,
    file_bytes: u64,
    ctx: Option<&mut IoContext<'_>>,
) -> Result<CellRows> {
    let trace = ctx.as_ref().map(|c| c.trace());
    let open = trace.and_then(|t| t.span("IO", "OpenCell"));
    let mut file = std::fs::File::open(path)?;
    let mut magic = [0; 8];
    ensure!(
        file.metadata()?.len() == file_bytes,
        "cell length differs from catalog"
    );
    if file_bytes >= 8 {
        file.read_exact(&mut magic)?;
    }
    drop(open);
    if magic == MAGIC {
        return decode(file, coord, ctx);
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
        detail: bp.detail_entities,
        shared: bp.shared_entities,
        fast_geo: bp.fast_geo,
    })
}

// Postcard encodes the legacy handle before the remaining collider fields.
// Consume it unconditionally, but never trust or import it into the live namespace.
#[derive(serde::Deserialize)]
struct LegacyPageV3 {
    coord: IVec3,
    page_tag: u32,
    clusters: Vec<crate::FastGeoStaticCluster>,
    instances: Vec<crate::FastGeoInstance>,
    colliders: Vec<(u64, crate::FastGeoCollider)>,
}

impl From<LegacyPageV3> for FastGeoPage {
    fn from(page: LegacyPageV3) -> Self {
        Self {
            coord: page.coord,
            page_tag: page.page_tag,
            clusters: page.clusters,
            instances: page.instances,
            colliders: page
                .colliders
                .into_iter()
                .map(|(_, collider)| collider)
                .collect(),
        }
    }
}

fn decode(
    mut file: impl Read + Seek,
    coord: IVec3,
    mut ctx: Option<&mut IoContext<'_>>,
) -> Result<CellRows> {
    let trace = ctx.as_ref().map(|c| c.trace());
    let read = trace.and_then(|t| t.span("IO", "ReadCellDirectory"));
    let mut bytes = [0; 16];
    file.read_exact(&mut bytes)?;
    let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let version = word(0);
    ensure!((1..=VERSION).contains(&version), "unsupported cell schema");
    ensure!(
        IVec3::new(word(4) as i32, word(8) as i32, word(12) as i32) == coord,
        "chunk coordinate mismatch"
    );
    // Slots: [0=shared, 1=proxy, 2=detail, 3=fast_geo]
    let mut layers = [(0u64, 0u64, 0u32); 4];
    let (first, count) = match version {
        1 => (1usize, 2usize),
        2 => (0usize, 3usize),
        3 | VERSION => (0usize, 4usize),
        _ => unreachable!(),
    };
    let header = 24 + 12 * count as u64;
    let mut end = header;
    for entry in &mut layers[first..first + count] {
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

    let mut read_payload = |index: usize| -> Result<Vec<u8>> {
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
            engine_assets::crc32(&payload) == crc,
            "chunk layer {index} checksum failed"
        );
        Ok(payload)
    };

    let shared = if version >= 2 {
        let payload = read_payload(0)?;
        let (rows, rest): (Vec<EntitySpawnDesc>, _) = postcard::take_from_bytes(&payload)?;
        ensure!(rest.is_empty(), "trailing cell data");
        rows
    } else {
        Vec::new()
    };

    let detail = {
        let payload = read_payload(2)?;
        let (rows, rest): (Vec<EntitySpawnDesc>, _) = postcard::take_from_bytes(&payload)?;
        ensure!(rest.is_empty(), "trailing cell data");
        rows
    };

    let fast_geo = if version >= 3 {
        let payload = read_payload(3)?;
        let (page, rest): (Option<FastGeoPage>, _) = if version == 3 {
            let (old, rest) = postcard::take_from_bytes::<Option<LegacyPageV3>>(&payload)?;
            (old.map(Into::into), rest)
        } else {
            postcard::take_from_bytes(&payload)?
        };
        ensure!(rest.is_empty(), "trailing cell data");
        page.map(Arc::new)
    } else {
        None
    };

    Ok(CellRows {
        detail,
        shared,
        fast_geo,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_geo::{FastGeoCollider, FastGeoInstance, FastGeoShape};
    use glam::{Quat, Vec3};
    use std::io::Cursor;

    #[test]
    fn layers_are_independent_versioned_and_checked() -> Result<()> {
        let mut bytes = Vec::new();
        let mut fg = FastGeoPage::new(IVec3::NEG_X, 0);
        fg.instances.push(FastGeoInstance {
            world_position: DVec3::new(-42.0, 2.5, 11.0),
            mesh: engine_core::AssetId(101),
            material: engine_core::AssetId(202),
            ..Default::default()
        });
        fg.colliders.push(FastGeoCollider::new(
            DVec3::new(-42.0, 2.5, 11.0),
            Quat::IDENTITY,
            Vec3::ONE,
            FastGeoShape::Box {
                half_extents: [1.5, 2.0, 1.5],
            },
        ));
        let bp = ChunkBlueprint {
            coord: IVec3::NEG_X,
            shared_entities: vec![EntitySpawnDesc::default()],
            detail_entities: vec![EntitySpawnDesc {
                name: "杉木🌲".into(),
                world_position: DVec3::new(12345678.125, 3., -4.3),
                tags: engine_core::EntityTags(1 << 100),
                light: Some(crate::LightComponent::point([1.; 3], 12., 4., 0.1)),
                ..Default::default()
            }],
            fast_geo: Some(Arc::new(fg)),
            ..Default::default()
        };
        let info = bp.write_binary(&mut bytes)?;
        assert_eq!(info.file_bytes, bytes.len() as u64);

        let decode_slice = |data: &[u8], coord| {
            let mut c = Cursor::new(data);
            c.set_position(8);
            decode(c, coord, None)
        };

        // v4 cold decode restores shared, detail, AND fast_geo in one pass.
        let first = decode_slice(&bytes, bp.coord)?;
        assert_eq!(
            info.decoded_bytes,
            source::payload_bytes(&first.detail, &first.shared, first.fast_geo.as_deref())
        );
        assert_eq!(first.shared.len(), 1);
        assert_eq!(first.detail.len(), 1);
        assert_eq!(first.detail[0].name, bp.detail_entities[0].name);
        assert_eq!(
            first.detail[0].world_position,
            bp.detail_entities[0].world_position
        );
        assert_eq!(first.detail[0].tags.0, 1 << 100);
        assert_eq!(first.detail[0].light.unwrap().intensity, 12.);
        let fg_decoded = first
            .fast_geo
            .expect("v4 must decode FastGeoPage on cold read");
        assert_eq!(fg_decoded.instances.len(), 1);
        assert_eq!(fg_decoded.colliders.len(), 1);
        assert_eq!(fg_decoded.instances[0].mesh, engine_core::AssetId(101));

        // Directory layout in v3 and v4: header = 24 + 4*12 = 72 bytes.
        let shared_len = u64::from_le_bytes(bytes[24..32].try_into()?) as usize;
        let proxy_len = u64::from_le_bytes(bytes[36..44].try_into()?) as usize;
        let detail_len = u64::from_le_bytes(bytes[48..56].try_into()?) as usize;
        let payload_start = 72usize;

        // A v3 file may have duplicate surrogate keys. Keep both shapes and discard both keys.
        let fg = &fg_decoded;
        let mut second = fg.colliders[0];
        second.world_position.x += 4.;
        let colliders = [(u64::MAX, fg.colliders[0]), (u64::MAX, second)];
        let legacy = postcard::to_stdvec(&Some((
            fg.coord,
            fg.page_tag,
            &fg.clusters,
            &fg.instances,
            colliders.as_slice(),
        )))?;
        let mut v3 = bytes[..payload_start + shared_len + proxy_len + detail_len].to_vec();
        v3[8..12].copy_from_slice(&3u32.to_le_bytes());
        v3[60..68].copy_from_slice(&(legacy.len() as u64).to_le_bytes());
        v3[68..72].copy_from_slice(&engine_assets::crc32(&legacy).to_le_bytes());
        v3.extend(legacy);
        let migrated = decode_slice(&v3, bp.coord)?.fast_geo.unwrap();
        assert_eq!(migrated.instances[0].mesh, fg.instances[0].mesh);
        assert_eq!(migrated.colliders.len(), 2);
        assert_eq!(
            migrated.colliders[0].world_position,
            fg.colliders[0].world_position
        );
        assert_eq!(migrated.colliders[1].world_position, second.world_position);

        // Backward-compatibility check: synthesize v2 (3 directory entries, no fast_geo).
        let mut v2_bytes = [
            &bytes[..24],
            &bytes[24..60],
            &bytes[payload_start..payload_start + shared_len + proxy_len + detail_len],
        ]
        .concat();
        v2_bytes[8..12].copy_from_slice(&2u32.to_le_bytes());
        let dec_v2 = decode_slice(&v2_bytes, bp.coord)?;
        assert_eq!(dec_v2.shared.len(), 1);
        assert!(dec_v2.fast_geo.is_none());
        assert_eq!(dec_v2.detail[0].name, bp.detail_entities[0].name);

        // Backward-compatibility check: synthesize v1 (2 directory entries: proxy + detail).
        let mut v1_bytes = [
            &bytes[..24],
            &bytes[36..60],
            &bytes[payload_start + shared_len..payload_start + shared_len + proxy_len + detail_len],
        ]
        .concat();
        v1_bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        let dec_v1 = decode_slice(&v1_bytes, bp.coord)?;
        assert!(dec_v1.shared.is_empty());
        assert!(dec_v1.fast_geo.is_none());
        assert_eq!(dec_v1.detail[0].name, bp.detail_entities[0].name);

        // Corrupt shared layer payload: checksum fails.
        let mut bad_base = bytes.clone();
        bad_base[payload_start] ^= 1;
        assert!(decode_slice(&bad_base, bp.coord).is_err());

        // Coordinate mismatch and truncation fail cleanly.
        assert!(decode_slice(&bytes, IVec3::X).is_err());
        assert!(decode_slice(&bytes[..bytes.len() - 1], bp.coord).is_err());

        // Corrupt fast_geo tail byte: checksum fails.
        *bytes.last_mut().unwrap() ^= 1;
        assert!(decode_slice(&bytes, bp.coord).is_err());

        // Unknown schema version fails.
        bytes[8] = 77;
        assert!(decode_slice(&bytes, bp.coord).is_err());
        Ok(())
    }
}
