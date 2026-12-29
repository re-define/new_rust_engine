//! Lightweight directory entries let the partition query bounds and reserve I/O
//! before opening a cooked payload. Only legacy bare paths need a metadata lookup.
use super::*;
use crate::fast_geo::{FastGeoPage, FastGeoTransformStorage};
use anyhow::Context;
use std::{mem::size_of_val, path::PathBuf};

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CellFileInfo {
    pub file_bytes: u64,
    pub decoded_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_bounds: Option<[DVec3; 2]>,
}

impl CellFileInfo {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.file_bytes > 0, "empty cell file");
        if let Some([min, max]) = self.content_bounds {
            ensure!(
                min.is_finite() && max.is_finite() && min.cmple(max).all(),
                "invalid cell content bounds"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub enum ChunkSource {
    Memory {
        blueprint: Arc<ChunkBlueprint>,
        row_bytes: u64,
    },
    File {
        path: PathBuf,
        info: CellFileInfo,
    },
}

pub(super) fn validate_main_page(page: &FastGeoPage, coord: IVec3) -> Result<()> {
    ensure!(page.coord == coord, "FastGeoPage coordinate mismatch");
    ensure!(page.page_tag == 0, "primary cell must own FastGeo tag 0");
    page.validate()
}

/// Logical owned payload bytes, excluding allocator slack and shared Arc targets.
pub(super) fn payload_bytes(
    detail: &[EntitySpawnDesc],
    shared: &[EntitySpawnDesc],
    page: Option<&FastGeoPage>,
) -> u64 {
    let mut bytes = size_of_val(detail)
        + size_of_val(shared)
        + detail
            .iter()
            .chain(shared)
            .map(|row| row.name.len())
            .sum::<usize>();
    if let Some(fg) = page {
        bytes += size_of_val(fg)
            + size_of_val(fg.instances.as_slice())
            + size_of_val(fg.clusters.as_slice())
            + size_of_val(fg.colliders.as_slice());
        for cluster in &fg.clusters {
            bytes += match &cluster.transforms {
                FastGeoTransformStorage::CompressedFp32 { instances, .. } => {
                    size_of_val(instances.as_slice())
                }
                FastGeoTransformStorage::UncompressedFp64 { instances } => {
                    size_of_val(instances.as_slice())
                }
            };
        }
    }
    bytes as u64
}

impl ChunkSource {
    pub(crate) fn from_memory(blueprint: ChunkBlueprint) -> Self {
        // In-memory cells copy their rows and names, but share the FastGeo Arc.
        let row_bytes = payload_bytes(&blueprint.detail_entities, &blueprint.shared_entities, None);
        Self::Memory {
            blueprint: Arc::new(blueprint),
            row_bytes,
        }
    }

    pub(crate) fn from_file(path: PathBuf, info: Option<CellFileInfo>) -> Result<Self> {
        let info = match info {
            Some(info) => info,
            None => {
                let file_bytes = path
                    .metadata()
                    .with_context(|| format!("reading cell directory {}", path.display()))?
                    .len();
                CellFileInfo {
                    file_bytes,
                    decoded_bytes: file_bytes,
                    content_bounds: None,
                }
            }
        };
        info.validate()?;
        Ok(Self::File { path, info })
    }

    pub(super) fn reservation(&self) -> u64 {
        match self {
            Self::Memory { row_bytes, .. } => *row_bytes,
            Self::File { info, .. } => info.file_bytes.max(info.decoded_bytes),
        }
    }

    pub fn content_bounds(&self) -> Option<[DVec3; 2]> {
        match self {
            Self::Memory { blueprint: bp, .. } => bp.content_bounds,
            Self::File { info, .. } => info.content_bounds,
        }
    }

    pub fn blueprint(&self, coord: IVec3) -> Result<ChunkBlueprint> {
        let rows = self.read_on(coord, None)?;
        Ok(ChunkBlueprint {
            coord,
            shared_entities: rows.shared,
            detail_entities: rows.detail,
            fast_geo: rows.fast_geo,
            content_bounds: self.content_bounds(),
        })
    }

    pub(crate) fn read_on(
        &self,
        coord: IVec3,
        ctx: Option<&mut engine_jobs::io::IoContext<'_>>,
    ) -> Result<CellRows> {
        let rows = match self {
            Self::Memory { blueprint: bp, .. } => CellRows {
                detail: bp.detail_entities.clone(),
                shared: bp.shared_entities.clone(),
                fast_geo: bp.fast_geo.clone(),
            },
            Self::File { path, info } => cell::read(path, coord, info.file_bytes, ctx)
                .with_context(|| format!("loading {} ({coord:?})", path.display()))?,
        };
        validate_rows(coord, &rows.detail)?;
        validate_shared(coord, &rows.shared)?;
        if let Some(ref fg) = rows.fast_geo {
            validate_main_page(fg, coord)?;
        }
        Ok(rows)
    }
}
