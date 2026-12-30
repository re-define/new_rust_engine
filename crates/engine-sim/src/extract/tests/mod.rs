use super::*;
use engine_assets::{
    AssemblyPartPlacement, FOLIAGE_BONE_COUNT, FOLIAGE_WIND_VARIANTS, MaterialAsset,
    NaniteAssemblyAsset, NaniteAssemblyPart, primitives, skin_foliage_mesh,
};
use engine_core::{AssetId, EntityTags};
use engine_world::{EntitySpawnDesc, LightKind, StreamingConfig, World};
use glam::Quat;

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

mod dynamic;
mod lights;
mod static_and_fast_geo;
