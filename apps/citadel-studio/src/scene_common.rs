//! Shared studio scene building utilities (`scene_common`):
//! - Deterministic `Lcg` PRNG
//! - Catmull-Rom cinematic camera spline (`TourKey`, `sample_tour_spline`)
//! - Shared 24-hour celestial light rig (`SceneLightRig`)
//! - Spatial `ChunkBlueprint` insertion helpers & `.clod` v2 mesh loader.

use crate::day_night::{CelestialFrame, sample_celestial};
use anyhow::Result;
use engine_assets::{MeshAsset, load_clod_v2};
use engine_core::EntityId;
use engine_runtime::EngineRuntime;
use engine_world::{ChunkBlueprint, EntitySpawnDesc, LightComponent};
use glam::{DVec3, IVec3, Vec3};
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

/// Keyframe along a smooth Catmull-Rom cinematic camera spline.
#[derive(Clone, Copy)]
pub struct TourKey {
    pub t: f32,
    pub eye: Vec3,
    pub target: Vec3,
}

pub fn catmull_rom(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, u: f32) -> Vec3 {
    let u2 = u * u;
    let u3 = u2 * u;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * u
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * u2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * u3)
}

pub fn sample_tour_spline(keys: &[TourKey], progress: f32) -> (Vec3, Vec3) {
    let t = progress.clamp(0.0, 1.0);
    let last = keys.len() - 1;
    let seg = keys
        .windows(2)
        .position(|w| t <= w[1].t)
        .unwrap_or(last - 1);
    let k0 = keys[seg.saturating_sub(1)];
    let k1 = keys[seg];
    let k2 = keys[(seg + 1).min(last)];
    let k3 = keys[(seg + 2).min(last)];
    let span = (k2.t - k1.t).max(1e-5);
    let u = ((t - k1.t) / span).clamp(0.0, 1.0);
    let eye = catmull_rom(k0.eye, k1.eye, k2.eye, k3.eye, u);
    let target = catmull_rom(k0.target, k1.target, k2.target, k3.target, u);
    (eye, target)
}

/// Shared 24-hour celestial light rig controller for studio scenes.
pub struct SceneLightRig {
    pub sun_entity: EntityId,
    pub sky_fill_entity: EntityId,
    pub uplight_entities: Vec<EntityId>,
    pub beacon_entities: Vec<(EntityId, bool /* warm */)>,
    pub hour: f32,
    pub cycle_seconds: f32,
    /// Per-scene pacing factor used by `--record-video` (`cycle_seconds = (seconds * mult).max(min)`).
    pub video_cycle_multiplier: f32,
    pub min_video_cycle_seconds: f32,
}

impl SceneLightRig {
    pub fn apply_video_duration(&mut self, seconds: f32) {
        self.cycle_seconds = (seconds * self.video_cycle_multiplier).max(self.min_video_cycle_seconds);
    }

    pub fn update_day_night(&mut self, engine: &mut EngineRuntime, dt: f32) -> CelestialFrame {
        if let Some(ov) = engine.hour_override {
            self.hour = ov;
        } else if engine.day_cycle_enabled {
            self.hour = (self.hour + 24.0 * dt / self.cycle_seconds).rem_euclid(24.0);
        }
        let cel = sample_celestial(self.hour);

        let sun_rot = LightComponent::aiming_rotation(-cel.key_toward_sky);
        engine
            .world
            .set_world_transform(self.sun_entity, DVec3::ZERO, sun_rot, None);
        if let Some(l) = engine.world.lights.get_mut(&self.sun_entity) {
            l.color = cel.key_color;
            l.intensity = 2.15 * cel.key_intensity_scale;
        }

        if let Some(l) = engine.world.lights.get_mut(&self.sky_fill_entity) {
            l.color = cel.sky_fill_color;
            l.intensity = 0.44 * cel.sky_fill_intensity_scale;
        }

        for &u in &self.uplight_entities {
            if let Some(l) = engine.world.lights.get_mut(&u) {
                l.intensity = 34.0 * cel.beacon_intensity_scale;
            }
        }
        for &(b, warm) in &self.beacon_entities {
            if let Some(l) = engine.world.lights.get_mut(&b) {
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
    let coord = IVec3::new(
        (desc.world_position.x / world_chunk_sz as f64).floor() as i32,
        0,
        (desc.world_position.z / world_chunk_sz as f64).floor() as i32,
    );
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
    let coord = IVec3::new(
        (desc.world_position.x / world_chunk_sz as f64).floor() as i32,
        0,
        (desc.world_position.z / world_chunk_sz as f64).floor() as i32,
    );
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
