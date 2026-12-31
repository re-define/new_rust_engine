//! Scene manifest (`scene.json`) schema, 2D/3D chunk coordinate codecs, and validation rules.

use super::{SceneAssetEntry, ScenePlacement};
use crate::camera::CameraPath;
use anyhow::{Result, ensure};
use engine_world::StreamingConfig;
use serde::Deserialize;
use std::path::PathBuf;

/// Deserialize either legacy 2D `[x, z]` (mapped to `[x, 0, z]`) or full 3D `[x, y, z]`.
fn deserialize_chunk_coord<'de, D>(deserializer: D) -> std::result::Result<[i32; 3], D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<i32>::deserialize(deserializer)?;
    match raw.as_slice() {
        [x, z] => Ok([*x, 0, *z]),
        [x, y, z] => Ok([*x, *y, *z]),
        _ => Err(serde::de::Error::custom(
            "expected chunk coord as [x, z] or [x, y, z]",
        )),
    }
}

/// Serialize flat (`y == 0`) chunk coords compactly as `[x, z]` and vertical partitions as `[x, y, z]`.
fn serialize_chunk_coord<S>(coord: &[i32; 3], serializer: S) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::Serialize;
    if coord[1] == 0 {
        [coord[0], coord[2]].serialize(serializer)
    } else {
        coord.serialize(serializer)
    }
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExternalChunk {
    #[serde(
        deserialize_with = "deserialize_chunk_coord",
        serialize_with = "serialize_chunk_coord"
    )]
    pub(super) coord: [i32; 3],
    pub(super) file: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) info: Option<engine_world::CellFileInfo>,
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub(super) version: u32,
    pub(super) builder: String,
    pub(super) title: String,
    pub(super) npcs: usize,
    #[serde(default)]
    pub(super) streaming: StreamingConfig,
    #[serde(default)]
    pub(super) simulation: crate::SimulationActivationConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) asset_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) assets: Vec<SceneAssetEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) placements: Vec<ScenePlacement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) chunks: Vec<ExternalChunk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) render_blocks: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "engine_audio::AudioPlan::is_empty")]
    pub(super) audio: engine_audio::AudioPlan,
    pub(super) camera: CameraPath,
}

impl Manifest {
    pub(super) const VERSION: u32 = 1;

    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.version == Self::VERSION,
            "unsupported scene version {}",
            self.version
        );
        ensure!(!self.title.trim().is_empty(), "scene title is empty");
        self.audio.validate()?;
        let mut asset_ids = std::collections::HashSet::new();
        for asset in &self.assets {
            ensure!(
                !asset.id.trim().is_empty() && asset_ids.insert(asset.id.as_str()),
                "empty or duplicate scene asset id {:?}",
                asset.id
            );
            ensure!(
                !asset.path.as_os_str().is_empty(),
                "scene asset {:?} has an empty path",
                asset.id
            );
        }
        for placement in &self.placements {
            ensure!(
                asset_ids.contains(placement.asset.as_str()),
                "placement {:?} references undeclared scene asset {:?}",
                placement.name,
                placement.asset
            );
            ensure!(
                placement.position.iter().all(|v| v.is_finite())
                    && placement.rotation_deg.iter().all(|v| v.is_finite())
                    && placement.scale.iter().all(|v| v.is_finite() && *v > 0.0),
                "invalid transform on placement {:?}",
                placement.name
            );
        }
        let mut coords = std::collections::HashSet::new();
        for chunk in &self.chunks {
            ensure!(
                coords.insert(chunk.coord),
                "duplicate external chunk {:?}",
                chunk.coord
            );
            ensure!(
                !chunk.file.as_os_str().is_empty() && chunk.file.is_relative(),
                "expected a scene-relative chunk file"
            );
        }
        if let Some(file) = &self.render_blocks {
            ensure!(
                self.streaming.representation.is_some()
                    && !file.as_os_str().is_empty()
                    && file
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_))),
                "expected a relative render catalog and representation grid"
            );
        }
        self.streaming.validate()?;
        self.simulation.validate()?;
        self.camera.validate()
    }
}
