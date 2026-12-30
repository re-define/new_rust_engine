use super::*;
use engine_assets::{
    AssemblyPartPlacement, FOLIAGE_BONE_COUNT, FOLIAGE_WIND_VARIANTS, MaterialAsset,
    NaniteAssemblyAsset, NaniteAssemblyPart, primitives, skin_foliage_mesh,
};
use engine_core::{AssetId, EntityTags};
use engine_world::{EntitySpawnDesc, LightKind, StreamingConfig, World};
use glam::Quat;
use std::sync::LazyLock;

static EMPTY_SKINS: LazyLock<SkinSlices> = LazyLock::new(SkinSlices::default);

pub(super) fn test_time(frame_id: u64) -> engine_core::time::FrameTime {
    engine_core::time::FrameTime {
        frame_id,
        history_epoch: 1,
        ..Default::default()
    }
}

pub(super) fn test_camera() -> CameraSnapshot {
    CameraSnapshot {
        world_pos: DVec3::ZERO,
        target: DVec3::new(0.0, 0.0, -10.0),
        fov_y_rad: 1.0,
        near: 0.1,
        aspect: 16.0 / 9.0,
        width: 1280,
        height: 720,
        hour_of_day: 12.0,
        sun_toward_sky: Vec3::Y,
        moon_toward_sky: Vec3::NEG_Y,
        wind_strength: 0.5,
        exposure_ev: 0.0,
        jitter_ndc: [0.0, 0.0],
    }
}

pub(super) fn test_input_at(
    time: engine_core::time::FrameTime,
    camera: CameraSnapshot,
) -> SnapshotInput<'static> {
    SnapshotInput {
        time,
        camera,
        prev_view_proj: Mat4::IDENTITY,
        entity_skin_slices: &EMPTY_SKINS,
        entity_prev_skin_slices: &EMPTY_SKINS,
        foliage_skin_base: None,
        prev_foliage_skin_base: None,
        skin_matrices: Vec::new(),
        selected_entity: None,
        extensions: Default::default(),
    }
}

pub(super) fn test_input(frame_id: u64) -> SnapshotInput<'static> {
    test_input_at(test_time(frame_id), test_camera())
}

mod dynamic;
mod fast_geo;
mod lights;
mod static_pages;
