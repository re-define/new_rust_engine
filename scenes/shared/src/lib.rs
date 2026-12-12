//! Shared studio scene building utilities (`scene_shared`):
//! - Deterministic `Lcg` PRNG
//! - Shared 24-hour celestial light rig (`SceneLightRig`)
//! - Spatial `ChunkBlueprint` insertion helpers & `.clod` v2 mesh loader.

pub mod actors;
pub mod day_night;
use crate::day_night::{CelestialFrame, sample_celestial};
use anyhow::Result;
use engine_assets::{MeshAsset, TextureAsset, load_clod_v2, primitives};
use engine_core::EntityId;
use engine_world::World;
use engine_world::{ChunkBlueprint, EntitySpawnDesc, LightComponent};
use glam::{DVec3, IVec3};
use std::collections::HashMap;
use std::path::Path;

/// Deterministic LCG PRNG for reproducible scene scattering.
pub struct Lcg(u64);

impl Lcg {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_f32(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 40) as u32) as f32 / ((1u32 << 24) as f32)
    }

    pub fn signed(&mut self) -> f32 {
        self.next_f32() * 2.0 - 1.0
    }

    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

/// Fixed camera samples for checking temporal stability under moving and stationary light.
pub type AuditShot = (&'static str, f32, bool);
pub const DEFAULT_AUDIT_SHOTS: &[AuditShot] = &[
    ("early_moving_sun", 0.32, true),
    ("early_steady_sun", 0.32, false),
    ("late_moving_sun", 0.82, true),
];

/// Shared 24-hour celestial light rig controller for studio scenes.
pub struct SceneLightRig {
    pub sun_entity: EntityId,
    pub sky_fill_entity: EntityId,
    pub uplight_entities: Vec<EntityId>,
    pub beacon_entities: Vec<(EntityId, bool /* warm */)>,
    pub audit_shots: &'static [AuditShot],
    pub hour: f32,
    pub cycle_seconds: f32,
    /// Per-scene pacing factor used by `--record-video` (`cycle_seconds = (seconds * mult).max(min)`).
    pub video_cycle_multiplier: f32,
    pub min_video_cycle_seconds: f32,
}

impl SceneLightRig {
    pub fn apply_video_duration(&mut self, seconds: f32) {
        self.cycle_seconds =
            (seconds * self.video_cycle_multiplier).max(self.min_video_cycle_seconds);
    }

    pub fn update_day_night(
        &mut self,
        world: &mut World,
        hour_override: Option<f32>,
        day_cycle_enabled: bool,
        dt: f32,
    ) -> CelestialFrame {
        if let Some(ov) = hour_override {
            self.hour = ov;
        } else if day_cycle_enabled {
            self.hour = (self.hour + 24.0 * dt / self.cycle_seconds).rem_euclid(24.0);
        }
        let cel = sample_celestial(self.hour);

        let sun_rot = LightComponent::aiming_rotation(-cel.key_toward_sky);
        world.set_world_transform(self.sun_entity, DVec3::ZERO, sun_rot, None);
        if let Some(l) = world.lights.get_mut(&self.sun_entity) {
            l.color = cel.key_color;
            l.intensity = 2.15 * cel.key_intensity_scale;
        }

        if let Some(l) = world.lights.get_mut(&self.sky_fill_entity) {
            l.color = cel.sky_fill_color;
            l.intensity = 0.44 * cel.sky_fill_intensity_scale;
        }

        for &u in &self.uplight_entities {
            if let Some(l) = world.lights.get_mut(&u) {
                l.intensity = 34.0 * cel.beacon_intensity_scale;
            }
        }
        for &(b, warm) in &self.beacon_entities {
            if let Some(l) = world.lights.get_mut(&b) {
                let base = if warm { 26.0 } else { 24.0 };
                l.intensity = base * cel.beacon_intensity_scale;
            }
        }
        cel
    }
}

/// Insert a detail entity into the spatial `ChunkBlueprint` owning `desc.world_position`.
pub fn push_bp_detail(
    world_chunk_sz: f32,
    max_coord: i32,
    bps: &mut HashMap<IVec3, ChunkBlueprint>,
    desc: EntitySpawnDesc,
) {
    let coord = engine_world::streaming::chunk_coord(desc.world_position, world_chunk_sz);
    if coord.x.abs() > max_coord || coord.z.abs() > max_coord {
        return;
    }
    bps.entry(coord)
        .or_insert_with(|| ChunkBlueprint {
            coord,
            ..Default::default()
        })
        .detail_entities
        .push(desc);
}

/// Insert a proxy entity into the spatial `ChunkBlueprint` owning `desc.world_position`.
pub fn push_bp_proxy(
    world_chunk_sz: f32,
    max_coord: i32,
    bps: &mut HashMap<IVec3, ChunkBlueprint>,
    desc: EntitySpawnDesc,
) {
    let coord = engine_world::streaming::chunk_coord(desc.world_position, world_chunk_sz);
    if coord.x.abs() > max_coord || coord.z.abs() > max_coord {
        return;
    }
    bps.entry(coord)
        .or_insert_with(|| ChunkBlueprint {
            coord,
            ..Default::default()
        })
        .proxy_entities
        .push(desc);
}

/// Load a pre-cooked `.clod` v2 mesh archive from disk.
pub fn load_clod_raw(path: &Path) -> Result<MeshAsset> {
    let arc = load_clod_v2(path)?;
    Ok(arc.mesh)
}

/// Citadel architectural 8-material UV LUT palette
/// (Gold, Bronze, Marble, Basalt, Jade, Limestone, Porphyry, Sapphire),
/// authored as scene content on top of the generic `primitives::build_uv_lut_texture` engine API.
pub fn build_surface_lut(name: &str) -> TextureAsset {
    const CITADEL_SWATCHES: [([f32; 3], f32, f32); 8] = [
        ([0.92, 0.72, 0.28], 0.16, 0.95), // 0: Gold
        ([0.38, 0.27, 0.17], 0.36, 0.86), // 1: Bronze
        ([0.83, 0.80, 0.74], 0.32, 0.00), // 2: Marble
        ([0.10, 0.11, 0.13], 0.44, 0.10), // 3: Basalt
        ([0.13, 0.50, 0.37], 0.24, 0.06), // 4: Jade
        ([0.55, 0.52, 0.45], 0.76, 0.00), // 5: Limestone
        ([0.48, 0.19, 0.17], 0.54, 0.00), // 6: Porphyry
        ([0.12, 0.27, 0.64], 0.20, 0.35), // 7: Sapphire
    ];
    primitives::build_uv_lut_texture(name, &CITADEL_SWATCHES)
}
