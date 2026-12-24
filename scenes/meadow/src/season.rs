//! Central UE5-style `SeasonController`, interactive `GroundTrailField` (grass flattening +
//! winter snow footprints), Niagara seasonal weather VFX, and UAF runner behavior.

use crate::terrain::terrain_height;
use engine_assets::{AssetRegistry, GpuWorldSurfaceParams, MaterialAsset, TextureAsset};
use engine_core::{AssetId, EntityId};
use engine_mover::MoverInputCmd;
use engine_render_core::{GpuAtmosphereParams, GpuStylizedParams};
use engine_runtime::runtime::{AgentBehavior, AgentMotion, AgentUpdate};
use engine_vfx::{
    ColorCurve4, EmitterSpawn, ForceModules, InitialVelocity, ShapeLocation, SizeCurve4,
    SpriteAlign, SpriteBlend, SpriteRendererSpec, SpriteShape, VfxBurstEvent, VfxEmitterAsset,
    VfxRenderer, VfxSystemAsset, VfxSystemId, VfxWorld,
};
use glam::{DVec3, Quat, Vec2, Vec3};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub const SEASON_CYCLE_SECONDS: f64 = 18.0;

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-5)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let u = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * u,
        a[1] + (b[1] - a[1]) * u,
        a[2] + (b[2] - a[2]) * u,
    ]
}

/// Shared simulation clock aligning UAF runner choreography with `SeasonController` & camera track.
pub struct MeadowClock {
    start_s: AtomicU64,
}

impl MeadowClock {
    pub fn new() -> Self {
        Self {
            start_s: AtomicU64::new(u64::MAX),
        }
    }

    pub fn cycle_time(&self, game_s: f64) -> f64 {
        let bits = game_s.to_bits();
        let _ = self
            .start_s
            .compare_exchange(u64::MAX, bits, Ordering::AcqRel, Ordering::Acquire);
        let t0 = f64::from_bits(self.start_s.load(Ordering::Acquire));
        let elapsed = (game_s - t0).max(0.0);
        // Avoid single-frame wrap flash at exact t = 18.000s during 18s offline video capture
        if (SEASON_CYCLE_SECONDS - 0.001..=SEASON_CYCLE_SECONDS + 0.05).contains(&elapsed) {
            SEASON_CYCLE_SECONDS - 0.001
        } else {
            elapsed % SEASON_CYCLE_SECONDS
        }
    }
}

/// Interactive grass tuft record driven by wind sway + `GroundTrailField` character trampling.
#[derive(Clone, Copy)]
pub struct InteractiveGrass {
    pub entity: EntityId,
    pub base_pos: DVec3,
    pub base_rot: Quat,
    pub base_scale: Vec3,
    pub phase: f32,
}

/// Wind-animated garment on the clothesline.
#[derive(Clone, Copy)]
pub struct HangingGarment {
    pub entity: EntityId,
    pub base_pos: DVec3,
    pub base_rot: Quat,
    pub phase: f32,
}

/// Visibility-togglable seasonal entity (leaf stage, wildflower, snowman, backpack).
#[derive(Clone, Copy)]
pub struct SeasonalProp {
    pub entity: EntityId,
    pub base_pos: DVec3,
    pub base_rot: Quat,
    pub base_scale: Vec3,
}

#[derive(Clone, Copy)]
struct TrailStamp {
    pos: Vec2,
    dir: Vec2,
    age_s: f32,
}

/// World-space footprint bounds of the live `128×128` Winter snow displacement map:
/// `x ∈ [-10, +10]` (`20 m`), `z ∈ [-8, +10]` (`18 m`) -> ~0.15 m texel resolution!
pub const SNOW_DISP_ORIGIN: [f32; 2] = [-10.0, -8.0];
pub const SNOW_DISP_SIZE: [f32; 2] = [20.0, 18.0];
pub const SNOW_DISP_MAX_AMP: f32 = 0.32;
const DISP_RES: usize = 128;

/// Live `128×128` linear heightmap driving true GPU vertex displacement & per-pixel normal
/// perturbation (`MaterialFlags::WORLD_DISPLACEMENT`) for deep 3D Winter snow footprints!
pub struct SnowDisplacementMap {
    /// Signed normalized height in `[-1.0, +0.45]` (`0.0` = undisturbed snow, `-1.0` = deep boot pit, `+0.35` = raised snow rim).
    height: Vec<f32>,
    /// Per-texel cavity ambient occlusion (`0.42` inside deep trench -> `1.0` undisturbed snow).
    ao: Vec<f32>,
    dirty: bool,
    has_carved_data: bool,
}

impl SnowDisplacementMap {
    pub fn new() -> Self {
        Self {
            height: vec![0.0; DISP_RES * DISP_RES],
            ao: vec![1.0; DISP_RES * DISP_RES],
            dirty: false,
            has_carved_data: false,
        }
    }

    pub fn build_neutral_texture() -> TextureAsset {
        let mut rgba8 = vec![0u8; DISP_RES * DISP_RES * 4];
        for px in rgba8.chunks_exact_mut(4) {
            px[0] = 128; // 0.50 -> 0.0 m neutral height
            px[1] = 128;
            px[2] = 128;
            px[3] = 255; // 1.00 -> unoccluded snow
        }
        TextureAsset {
            name: "Meadow_SnowDisplacement".into(),
            width: DISP_RES as u32,
            height: DISP_RES as u32,
            srgb: false,
            rgba8,
        }
    }

    pub fn reset(&mut self) {
        if self.has_carved_data {
            self.height.fill(0.0);
            self.ao.fill(1.0);
            self.has_carved_data = false;
            self.dirty = true;
        }
    }

    /// Carve one directional snow footprint (deep elliptical boot pit + pushed-up surrounding snow bank!)
    /// plus a soft continuous ankle-drag groove along the stride vector.
    pub fn stamp_footprint(&mut self, world_xz: Vec2, dir_xz: Vec2, is_left: bool) {
        let dir = dir_xz.normalize_or(Vec2::X);
        let side = Vec2::new(-dir.y, dir.x);
        let center = world_xz + side * if is_left { 0.22 } else { -0.22 };

        let radius_m = 0.88_f32;
        let min_u = (((center.x - radius_m) - SNOW_DISP_ORIGIN[0]) / SNOW_DISP_SIZE[0]).clamp(0.0, 1.0);
        let max_u = (((center.x + radius_m) - SNOW_DISP_ORIGIN[0]) / SNOW_DISP_SIZE[0]).clamp(0.0, 1.0);
        let min_v = (((center.y - radius_m) - SNOW_DISP_ORIGIN[1]) / SNOW_DISP_SIZE[1]).clamp(0.0, 1.0);
        let max_v = (((center.y + radius_m) - SNOW_DISP_ORIGIN[1]) / SNOW_DISP_SIZE[1]).clamp(0.0, 1.0);

        let ix0 = (min_u * (DISP_RES - 1) as f32).floor() as usize;
        let ix1 = (max_u * (DISP_RES - 1) as f32).ceil().min((DISP_RES - 1) as f32) as usize;
        let iy0 = (min_v * (DISP_RES - 1) as f32).floor() as usize;
        let iy1 = (max_v * (DISP_RES - 1) as f32).ceil().min((DISP_RES - 1) as f32) as usize;

        for iy in iy0..=iy1 {
            let wz = SNOW_DISP_ORIGIN[1] + (iy as f32 + 0.5) / DISP_RES as f32 * SNOW_DISP_SIZE[1];
            for ix in ix0..=ix1 {
                let wx = SNOW_DISP_ORIGIN[0] + (ix as f32 + 0.5) / DISP_RES as f32 * SNOW_DISP_SIZE[0];
                let d = Vec2::new(wx - center.x, wz - center.y);
                // Crisp elliptical boot indentation elongated along stride direction
                let along = d.dot(dir);
                let across = d.dot(side);
                let r_boot = ((along / 0.38).powi(2) + (across / 0.25).powi(2)).sqrt();
                let idx = iy * DISP_RES + ix;

                if r_boot < 1.0 {
                    // Deep concave boot pit (`-0.96 * amp ≈ -0.31 m`)
                    let pit = (1.0 - r_boot * r_boot).powf(0.80);
                    let target_h = -0.96 * pit;
                    self.height[idx] = self.height[idx].min(target_h);
                    self.ao[idx] = self.ao[idx].min(1.0 - 0.62 * pit);
                    self.has_carved_data = true;
                    self.dirty = true;
                } else if r_boot < 1.85 {
                    // Displaced snow pushed up into a crisp sunlit outer snow bank rim (`+0.38 * amp ≈ +0.12 m`)
                    let u = (r_boot - 1.0) / 0.85;
                    let rim = (u * std::f32::consts::PI).sin().powf(1.15) * 0.38;
                    if self.height[idx] >= -0.05 {
                        self.height[idx] = self.height[idx].max(rim);
                        self.has_carved_data = true;
                        self.dirty = true;
                    }
                }
            }
        }
    }

    pub fn flush_if_dirty(&mut self, assets: &AssetRegistry, tex_id: AssetId) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let mut rgba8 = vec![0u8; DISP_RES * DISP_RES * 4];
        for i in 0..DISP_RES * DISP_RES {
            let h_u8 = ((self.height[i] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            let ao_u8 = (self.ao[i].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            let b = i * 4;
            rgba8[b] = h_u8;
            rgba8[b + 1] = h_u8;
            rgba8[b + 2] = h_u8;
            rgba8[b + 3] = ao_u8;
        }
        assets.insert_with_id(
            tex_id,
            TextureAsset {
                name: "Meadow_SnowDisplacement".into(),
                width: DISP_RES as u32,
                height: DISP_RES as u32,
                srgb: false,
                rgba8,
            },
        );
    }
}

/// Ring buffer tracking recent character footstep/run positions (CPU analogue of UE5 RVT trail).
#[derive(Default)]
struct GroundTrailField {
    stamps: VecDeque<TrailStamp>,
    last_stamp_pos: Option<Vec2>,
    last_footprint_pos: Option<Vec2>,
    left_foot: bool,
}

impl GroundTrailField {
    fn clear(&mut self) {
        self.stamps.clear();
        self.last_stamp_pos = None;
        self.last_footprint_pos = None;
    }

    fn update(&mut self, dt: f32, runner_xz: Vec2, runner_dir: Vec2) -> Option<(Vec2, Vec2, bool)> {
        for s in &mut self.stamps {
            s.age_s += dt;
        }
        while self.stamps.back().is_some_and(|s| s.age_s > 5.0) {
            self.stamps.pop_back();
        }
        // Record grass-bending trail stamp every ~0.35 m of motion
        let should_stamp = self
            .last_stamp_pos
            .is_none_or(|prev| prev.distance_squared(runner_xz) >= 0.32 * 0.32);
        if should_stamp {
            self.last_stamp_pos = Some(runner_xz);
            self.stamps.push_front(TrailStamp {
                pos: runner_xz,
                dir: runner_dir.normalize_or(Vec2::X),
                age_s: 0.0,
            });
            while self.stamps.len() > 64 {
                self.stamps.pop_back();
            }
        }
        // Record discrete boot footprint every ~0.48 m for continuous sculpted Winter snow trenches!
        let should_step = self
            .last_footprint_pos
            .is_none_or(|prev| prev.distance_squared(runner_xz) >= 0.48 * 0.48);
        if should_step {
            self.last_footprint_pos = Some(runner_xz);
            let is_left = self.left_foot;
            self.left_foot = !self.left_foot;
            Some((runner_xz, runner_dir.normalize_or(Vec2::X), is_left))
        } else {
            None
        }
    }

    /// Evaluate grass bend vector `(direction_xz, strength_0_to_1)` at a tuft position.
    fn sample_grass_bend(&self, tuft_xz: Vec2) -> (Vec2, f32) {
        let mut best_strength = 0.0_f32;
        let mut best_dir = Vec2::X;
        let radius = 1.15_f32;
        for s in &self.stamps {
            let d = tuft_xz - s.pos;
            let dist_sq = d.length_squared();
            if dist_sq < radius * radius {
                let dist = dist_sq.sqrt();
                let radial = 1.0 - (dist / radius);
                let fade = (1.0 - s.age_s / 5.0).clamp(0.0, 1.0);
                let w = radial * radial * (3.0 - 2.0 * radial) * fade;
                if w > best_strength {
                    best_strength = w;
                    // Push blades outward away from trail centerline + slightly forward along stride
                    let out = if dist > 0.05 { d / dist } else { s.dir };
                    best_dir = (out * 0.72 + s.dir * 0.28).normalize_or(Vec2::X);
                }
            }
        }
        (best_dir, best_strength)
    }
}

// =============================================================================
// Niagara Seasonal Weather VFX Presets (Summer Pollen / Autumn Leaves / Winter Snow)
// =============================================================================

pub fn summer_pollen_vfx() -> VfxSystemAsset {
    VfxSystemAsset::new("MeadowSummerPollen", 1.2)
        .with_emitter(VfxEmitterAsset {
            name: "SunlitPollen".into(),
            local_offset: Vec3::new(0.0, 2.2, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 14)],
                ..Default::default()
            },
            shape: ShapeLocation::Box {
                half_extents: Vec3::new(9.5, 2.2, 8.0),
            },
            velocity: InitialVelocity::Directional {
                dir: Vec3::new(0.85, 0.15, 0.2),
                spread_deg: 28.0,
                speed_min: 0.45,
                speed_max: 1.15,
            },
            lifetime_range: [2.2, 3.8],
            size_range: [0.05, 0.10],
            forces: ForceModules {
                gravity: Vec3::new(0.0, 0.05, 0.0),
                drag: 0.35,
                curl_strength: 0.85,
                curl_frequency: 0.45,
                curl_speed: 0.8,
                ..Default::default()
            },
            color_over_life: ColorCurve4 {
                stops: [
                    [1.6, 1.9, 1.1, 0.0],
                    [1.8, 2.1, 1.2, 0.75],
                    [1.4, 1.8, 1.0, 0.55],
                    [1.0, 1.4, 0.8, 0.0],
                ],
            },
            size_over_life: SizeCurve4 {
                stops: [0.3, 1.0, 0.9, 0.0],
            },
            renderer: VfxRenderer::Sprite(SpriteRendererSpec {
                shape: SpriteShape::SoftGlow,
                blend: SpriteBlend::Additive,
                alignment: SpriteAlign::CameraFacing,
                soft_fade_m: 0.25,
                emissive_boost: 0.9,
                ..Default::default()
            }),
            ..Default::default()
        })
}

pub fn autumn_leaves_vfx() -> VfxSystemAsset {
    VfxSystemAsset::new("MeadowAutumnLeaves", 1.0)
        .with_emitter(VfxEmitterAsset {
            name: "DriftingAutumnLeaves".into(),
            local_offset: Vec3::new(-3.2, 4.8, -0.5),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 26)],
                ..Default::default()
            },
            shape: ShapeLocation::Box {
                half_extents: Vec3::new(8.5, 2.8, 6.5),
            },
            velocity: InitialVelocity::Directional {
                dir: Vec3::new(0.90, -0.34, 0.32),
                spread_deg: 32.0,
                speed_min: 1.4,
                speed_max: 3.6,
            },
            lifetime_range: [2.0, 3.6],
            size_range: [0.11, 0.20],
            rotation_speed_range: [-4.5, 4.5],
            forces: ForceModules {
                gravity: Vec3::new(0.65, -0.95, 0.18),
                drag: 0.55,
                curl_strength: 2.2,
                curl_frequency: 0.65,
                curl_speed: 1.4,
                ground_bounce_y: Some(0.15),
                bounce_restitution: 0.22,
                ..Default::default()
            },
            color_over_life: ColorCurve4 {
                stops: [
                    [1.65, 0.52, 0.08, 0.0],
                    [1.85, 0.60, 0.10, 0.96],
                    [1.45, 0.32, 0.06, 0.90],
                    [0.95, 0.18, 0.04, 0.0],
                ],
            },
            size_over_life: SizeCurve4 {
                stops: [0.6, 1.05, 0.95, 0.3],
            },
            renderer: VfxRenderer::Sprite(SpriteRendererSpec {
                shape: SpriteShape::SparkNeedle,
                blend: SpriteBlend::AlphaBlend,
                alignment: SpriteAlign::VelocityAligned,
                soft_fade_m: 0.15,
                velocity_stretch: 0.025,
                emissive_boost: 1.0,
                ..Default::default()
            }),
            ..Default::default()
        })
}

pub fn winter_snowfall_vfx() -> VfxSystemAsset {
    VfxSystemAsset::new("MeadowWinterSnow", 1.0)
        .with_emitter(VfxEmitterAsset {
            name: "SnowFlurries".into(),
            local_offset: Vec3::new(0.0, 5.8, 1.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 48)],
                ..Default::default()
            },
            shape: ShapeLocation::Box {
                half_extents: Vec3::new(12.0, 2.6, 10.5),
            },
            velocity: InitialVelocity::Directional {
                dir: Vec3::new(0.45, -0.88, 0.12),
                spread_deg: 24.0,
                speed_min: 1.2,
                speed_max: 2.6,
            },
            lifetime_range: [2.4, 4.2],
            size_range: [0.08, 0.18],
            forces: ForceModules {
                gravity: Vec3::new(0.35, -0.55, 0.05),
                drag: 0.45,
                curl_strength: 1.5,
                curl_frequency: 0.55,
                curl_speed: 1.1,
                ..Default::default()
            },
            color_over_life: ColorCurve4 {
                stops: [
                    [1.8, 2.0, 2.4, 0.0],
                    [2.2, 2.4, 2.8, 0.95],
                    [1.8, 2.1, 2.6, 0.80],
                    [1.2, 1.5, 2.0, 0.0],
                ],
            },
            size_over_life: SizeCurve4 {
                stops: [0.5, 1.0, 0.95, 0.2],
            },
            renderer: VfxRenderer::Sprite(SpriteRendererSpec {
                shape: SpriteShape::SoftGlow,
                blend: SpriteBlend::Additive,
                alignment: SpriteAlign::CameraFacing,
                soft_fade_m: 0.20,
                emissive_boost: 0.92,
                ..Default::default()
            }),
            ..Default::default()
        })
}

pub fn winter_footstep_puff_vfx() -> VfxSystemAsset {
    VfxSystemAsset::new("MeadowSnowStepPuff", 0.75)
        .with_emitter(VfxEmitterAsset {
            name: "BootSnowSpray".into(),
            local_offset: Vec3::new(0.0, 0.14, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 14)],
                ..Default::default()
            },
            shape: ShapeLocation::Ring {
                radius: 0.18,
                thickness: 0.08,
            },
            velocity: InitialVelocity::Cone {
                axis: Vec3::Y,
                angle_deg: 68.0,
                speed_min: 0.7,
                speed_max: 2.1,
            },
            lifetime_range: [0.35, 0.70],
            size_range: [0.16, 0.34],
            forces: ForceModules {
                gravity: Vec3::new(0.0, -3.5, 0.0),
                drag: 2.2,
                ..Default::default()
            },
            color_over_life: ColorCurve4 {
                stops: [
                    [0.92, 0.96, 1.0, 0.52],
                    [0.82, 0.90, 1.0, 0.35],
                    [0.72, 0.84, 0.98, 0.14],
                    [0.68, 0.80, 0.96, 0.0],
                ],
            },
            size_over_life: SizeCurve4 {
                stops: [0.45, 1.05, 1.35, 1.5],
            },
            renderer: VfxRenderer::Sprite(SpriteRendererSpec {
                shape: SpriteShape::SmokePuff,
                blend: SpriteBlend::AlphaBlend,
                alignment: SpriteAlign::CameraFacing,
                soft_fade_m: 0.25,
                ..Default::default()
            }),
            ..Default::default()
        })
}

// =============================================================================
// UAF Stylized Explorer Runner Behavior
// =============================================================================

pub struct MeadowRunnerBehavior {
    pub clock: Arc<MeadowClock>,
}

impl AgentBehavior for MeadowRunnerBehavior {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let t = self.clock.cycle_time(agent.time.game_end_s) as f32;
        let pos = agent.mover.state.position;

        // Curve 1 (Summer `1.8..5.5s`): sweeps across foreground meadow right -> left-front -> around bell!
        // Curve 2 (Autumn `5.5..12.8s`): circles gracefully behind the left ridge so Hero Autumn shot is clean.
        // Curve 3 (Winter `12.8..18.0s`): sprints diagonally left -> right across foreground snowfield!
        let (target_xz, speed) = if t < 1.6 {
            (Vec2::new(5.8, 3.2), 2.5)
        } else if t < 5.4 {
            let u = ((t - 1.6) / 3.8).clamp(0.0, 1.0);
            let x = lerp(5.4, -4.6, u);
            let z = 3.2 + (u * std::f32::consts::PI).sin() * 1.55 - u * 1.4;
            (Vec2::new(x, z), 3.6)
        } else if t < 12.6 {
            // Rest behind left midground hill during Autumn transformation
            (Vec2::new(-8.5, -2.5), 3.2)
        } else {
            let u = ((t - 12.6) / 4.8).clamp(0.0, 1.0);
            let x = lerp(-4.5, 4.4, u);
            let z = 1.6 + (u * std::f32::consts::PI).sin() * 2.2;
            (Vec2::new(x, z), 3.4)
        };

        let cur_xz = Vec2::new(pos.x as f32, pos.z as f32);
        let delta = target_xz - cur_xz;
        let dist = delta.length();
        let (move_intent, look_dir) = if dist > 0.25 {
            let dir = delta / dist;
            (
                Vec3::new(dir.x, 0.0, dir.y) * (dist / 0.6).clamp(0.35, 1.0),
                Vec3::new(dir.x, 0.0, dir.y),
            )
        } else {
            (Vec3::ZERO, Vec3::new(0.2, 0.0, 1.0).normalize())
        };

        AgentMotion {
            input: MoverInputCmd {
                move_intent,
                look_dir,
                ..Default::default()
            },
            speeds: Some((speed, speed)),
            ..Default::default()
        }
    }
}

// =============================================================================
// Central UE5-Style SeasonController System
// =============================================================================

pub struct SeasonalMaterials {
    pub terrain_id: AssetId,
    pub terrain_base: MaterialAsset,
    pub grass_id: AssetId,
    pub grass_base: MaterialAsset,
    pub canopy_id: AssetId,
    pub canopy_base: MaterialAsset,
    pub bush_id: AssetId,
    pub bush_base: MaterialAsset,
}

pub struct SeasonController {
    pub clock: Arc<MeadowClock>,
    pub assets: Arc<AssetRegistry>,
    pub materials: SeasonalMaterials,
    pub snow_disp_tex_id: AssetId,
    pub runner_entity: EntityId,
    pub sun_entity: EntityId,
    pub interactive_grass: Vec<InteractiveGrass>,
    pub canopy_stages: [SeasonalProp; 3],
    pub bush_stage0: Vec<SeasonalProp>,
    pub bush_stage1: Vec<SeasonalProp>,
    pub wildflowers: Vec<SeasonalProp>,
    pub garments: Vec<HangingGarment>,
    pub winter_props: Vec<SeasonalProp>,
    pub vfx_pollen: VfxSystemId,
    pub vfx_leaves: VfxSystemId,
    pub vfx_snow: VfxSystemId,
    pub vfx_step_puff: VfxSystemId,
    trail: GroundTrailField,
    snow_disp: SnowDisplacementMap,
    last_time: f64,
    vfx_accum: f32,
    last_mat_key: (i32, i32),
}

impl SeasonController {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        clock: Arc<MeadowClock>,
        assets: Arc<AssetRegistry>,
        materials: SeasonalMaterials,
        snow_disp_tex_id: AssetId,
        runner_entity: EntityId,
        sun_entity: EntityId,
        interactive_grass: Vec<InteractiveGrass>,
        canopy_stages: [SeasonalProp; 3],
        bush_stage0: Vec<SeasonalProp>,
        bush_stage1: Vec<SeasonalProp>,
        wildflowers: Vec<SeasonalProp>,
        garments: Vec<HangingGarment>,
        winter_props: Vec<SeasonalProp>,
        vfx_pollen: VfxSystemId,
        vfx_leaves: VfxSystemId,
        vfx_snow: VfxSystemId,
        vfx_step_puff: VfxSystemId,
    ) -> Self {
        Self {
            clock,
            assets,
            materials,
            snow_disp_tex_id,
            runner_entity,
            sun_entity,
            interactive_grass,
            canopy_stages,
            bush_stage0,
            bush_stage1,
            wildflowers,
            garments,
            winter_props,
            vfx_pollen,
            vfx_leaves,
            vfx_snow,
            vfx_step_puff,
            trail: GroundTrailField::default(),
            snow_disp: SnowDisplacementMap::new(),
            last_time: -1.0,
            vfx_accum: 0.0,
            last_mat_key: (-1, -1),
        }
    }

    pub fn tick(&mut self, world: &mut engine_world::World, game_s: f64, dt: f32) {
        let t = self.clock.cycle_time(game_s) as f32;
        if self.last_time > t as f64 + 1.0 {
            self.trail.clear();
            self.snow_disp.reset();
        }
        self.last_time = t as f64;

        // Smooth seasonal blend factors:
        // - `autumn_w`: 0 (Summer) -> 1 (Autumn/Winter) across `t = 5.4..6.8s`
        // - `winter_w`: 0 (Summer/Autumn) -> 1 (Winter) across `t = 11.2..12.6s`
        let autumn_w = smoothstep(5.4, 6.8, t);
        let winter_w = smoothstep(11.2, 12.6, t);

        // 1. Update `GpuStylizedParams`: Rich Ghibli Cobalt/Indigo Sky, Ramp-Shaded Cumulus Clouds, & M_PP_SaturatedPenumbra!
        //    Radiance scaled to balance cleanly against `MeadowSun = 9.5` under ACES Auto-Exposure!
        let zenith = lerp3(
            lerp3([0.14, 0.58, 2.15], [0.10, 0.38, 1.65], autumn_w),
            [0.05, 0.16, 1.48],
            winter_w,
        );
        let horizon = lerp3(
            lerp3([1.45, 2.25, 2.75], [1.65, 1.78, 1.72], autumn_w),
            [1.55, 1.85, 2.38],
            winter_w,
        );
        let cloud_cov = lerp(lerp(0.72, 0.42, autumn_w), 0.34, winter_w);
        let cloud_puff = lerp(lerp(1.24, 0.74, autumn_w), 0.62, winter_w);
        let cloud_lit = lerp3(
            lerp3([4.20, 4.10, 3.85], [3.85, 3.05, 2.25], autumn_w),
            [2.95, 3.15, 3.65],
            winter_w,
        );
        let cloud_shd = lerp3(
            lerp3([0.72, 1.18, 2.15], [0.68, 0.85, 1.48], autumn_w),
            [0.36, 0.58, 1.48],
            winter_w,
        );
        let pen_color = lerp3(
            lerp3([0.78, 1.24, 0.64], [1.38, 0.78, 0.38], autumn_w),
            [0.58, 0.74, 1.48],
            winter_w,
        );
        let shd_tint = lerp3(
            lerp3([0.52, 0.76, 1.32], [0.56, 0.68, 1.24], autumn_w),
            [0.38, 0.58, 1.52],
            winter_w,
        );
        let pen_strength = lerp(lerp(1.55, 1.75, autumn_w), 1.80, winter_w);

        world.insert_resource(GpuStylizedParams {
            penumbra_params: [pen_strength, 0.34, 0.25, 0.60],
            penumbra_color_range: [pen_color[0], pen_color[1], pen_color[2], 1.15],
            shadow_tint_sky: [shd_tint[0], shd_tint[1], shd_tint[2], 1.0],
            sky_zenith_cloud: [zenith[0], zenith[1], zenith[2], cloud_cov],
            sky_horizon_haze: [horizon[0], horizon[1], horizon[2], lerp(0.76, 0.88, winter_w)],
            cloud_lit_params: [cloud_lit[0], cloud_lit[1], cloud_lit[2], cloud_puff],
            cloud_shadow_drift: [cloud_shd[0], cloud_shd[1], cloud_shd[2], t * 0.012],
        });

        // 2. Update `GpuWorldSurfaceParams`: drives top-down snow caps (`MAT_FLAG_TOP_COAT`) on
        //    Diving Bell dome, walkways, boulders, fence, and rolling meadow hills!
        world.insert_resource(GpuWorldSurfaceParams {
            triplanar_scales: [0.06, 0.08, 0.07, 0.05],
            coat_altitude: [-12.0, -8.0, winter_w, 1.0],
            coat_tint_rough: [0.88, 0.93, 1.0, 0.36],
            strata_tint_strength: [1.0, 1.0, 1.0, 0.0],
            strata_mask_params: [0.0, 100.0, 0.50, 0.85],
            ground_mask_params: [100.0, 200.0, 0.65, 0.88],
            ground_tint_prop_alt: [1.0, 1.0, 1.0, -12.0],
            weather_and_globals: [0.0, -8.0, 0.0, dt.max(1.0 / 120.0)],
        });

        // 3. Update `GpuAtmosphereParams`: subtle horizon mist separating far hills from sky
        world.insert_resource(GpuAtmosphereParams {
            aerial_and_airglow: [horizon[0], horizon[1], horizon[2], 0.22],
            horizon_haze: [36.0, 145.0, 80.0, 0.0],
            cloud_layer: [1250.0, 320.0, 0.0, 1.6],
            cloud_wind: [4.0, 1.0, 6200.0, 0.95],
            atmosphere_globals: [0.18, 0.0, 0.0, 0.0],
        });

        // 4. Live Seasonal Material Color Palette updates (quantized to ~2% steps so static frames do zero churn!)
        let key = ((autumn_w * 50.0).round() as i32, (winter_w * 50.0).round() as i32);
        if key != self.last_mat_key {
            self.last_mat_key = key;
            // Terrain & Grass share the EXACT same world-space color patches (`Lerp(grassGreen, yellowGreen, fbm)`)
            // so blades fuse seamlessly into the rolling meadow like UE5 RVT!
            let grass_pri = lerp3(
                lerp3([0.13, 0.36, 0.07], [0.42, 0.25, 0.06], autumn_w),
                [0.84, 0.89, 0.96],
                winter_w,
            );
            let grass_sec = lerp3(
                lerp3([0.34, 0.50, 0.08], [0.58, 0.34, 0.08], autumn_w),
                [0.92, 0.95, 1.0],
                winter_w,
            );
            let grass_tip = lerp3(
                lerp3([0.48, 0.64, 0.12], [0.74, 0.46, 0.10], autumn_w),
                [0.96, 0.98, 1.0],
                winter_w,
            );

            let mut terr = self.materials.terrain_base.clone();
            terr.base_color = [grass_pri[0], grass_pri[1], grass_pri[2], 1.0];
            terr.vertex_palette_secondary = grass_sec;
            terr.vertex_palette_tip = grass_tip;
            self.assets.insert_with_id(self.materials.terrain_id, terr);

            let mut gr = self.materials.grass_base.clone();
            gr.base_color = [grass_pri[0], grass_pri[1], grass_pri[2], 1.0];
            gr.vertex_palette_secondary = grass_sec;
            gr.vertex_palette_tip = grass_tip;
            self.assets.insert_with_id(self.materials.grass_id, gr);

            // Canopy & Bushes use SDF scalloped alpha-cutout texture modulated cleanly by seasonal base_color!
            let leaf_can = lerp3([0.24, 0.56, 0.14], [0.76, 0.34, 0.09], autumn_w);
            let leaf_bsh = lerp3([0.16, 0.44, 0.11], [0.64, 0.26, 0.07], autumn_w);

            let mut can = self.materials.canopy_base.clone();
            can.base_color = [leaf_can[0], leaf_can[1], leaf_can[2], 1.0];
            self.assets.insert_with_id(self.materials.canopy_id, can);

            let mut bush = self.materials.bush_base.clone();
            bush.base_color = [leaf_bsh[0], leaf_bsh[1], leaf_bsh[2], 1.0];
            self.assets.insert_with_id(self.materials.bush_id, bush);
        }

        // 5. Progressive 3-Stage Seasonal Leaf Shedding (`秋季逐级减叶，入冬换成无叶模型`)!
        let stage2_vis = 1.0 - smoothstep(6.2, 7.3, t); // Early-autumn drop (~35% outer canopy)
        let stage1_vis = 1.0 - smoothstep(8.6, 9.8, t); // Mid-autumn drop (~35% mid canopy)
        let stage0_vis = 1.0 - smoothstep(11.1, 12.1, t); // Winter full defoliation -> bare snow branches!
        let stage_scales = [stage0_vis, stage1_vis, stage2_vis];
        for (prop, s) in self.canopy_stages.iter().zip(stage_scales) {
            apply_prop_visibility(world, *prop, s);
        }
        for &b in &self.bush_stage1 {
            apply_prop_visibility(world, b, stage2_vis);
        }
        for &b in &self.bush_stage0 {
            apply_prop_visibility(world, b, stage0_vis);
        }

        // Wildflowers bloom only in Summer; fade out smoothly into Autumn
        let flower_vis = 1.0 - smoothstep(5.2, 6.2, t);
        for &fl in &self.wildflowers {
            apply_prop_visibility(world, fl, flower_vis);
        }

        // Clothesline garments flutter in Summer/Autumn breeze, taken down in Winter
        let clothes_vis = 1.0 - smoothstep(10.8, 11.7, t);
        for &g in &self.garments {
            if clothes_vis < 0.02 {
                world.set_world_transform(
                    g.entity,
                    g.base_pos - DVec3::Y * 40.0,
                    g.base_rot,
                    Some(Vec3::splat(0.001)),
                );
            } else {
                let sway = (t * 2.8 + g.phase).sin() * 0.16 + (t * 5.1 + g.phase * 1.7).sin() * 0.05;
                let rot = g.base_rot * Quat::from_rotation_x(sway);
                world.set_world_transform(g.entity, g.base_pos, rot, Some(Vec3::splat(clothes_vis)));
            }
        }

        // Winter-only Snowman & Traveler's Backpack appear beside Diving Bell base!
        let snowman_vis = smoothstep(11.6, 12.6, t);
        for &wp in &self.winter_props {
            apply_prop_visibility(world, wp, snowman_vis);
        }

        // 6. Keep runner seated smoothly on the rolling hillside & update `GroundTrailField`!
        let mut snow_step_pos: Option<DVec3> = None;
        if let Some(rpos) = world.world_position(self.runner_entity) {
            let rx = rpos.x as f32;
            let rz = rpos.z as f32;
            let ground_y = terrain_height(rx, rz) as f64;
            let rrot = world
                .get_row(self.runner_entity)
                .map_or(Quat::IDENTITY, |r| r.transform.rot());
            if (rpos.y - ground_y).abs() > 0.01 {
                world.set_world_transform(
                    self.runner_entity,
                    DVec3::new(rpos.x, ground_y, rpos.z),
                    rrot,
                    None,
                );
            }
            let fwd3 = rrot * Vec3::Z;
            let fwd2 = Vec2::new(fwd3.x, fwd3.z).normalize_or(Vec2::X);
            if let Some((step_xz, step_dir, is_left)) =
                self.trail.update(dt.clamp(0.0, 0.05), Vec2::new(rx, rz), fwd2)
                && winter_w > 0.55
            {
                // Carve true 3D geometric boot pit + raised snow bank directly into the GPU displacement map!
                self.snow_disp.stamp_footprint(step_xz, step_dir, is_left);
                let side = Vec2::new(-step_dir.y, step_dir.x) * if is_left { 0.22 } else { -0.22 };
                let fx = step_xz.x + side.x;
                let fz = step_xz.y + side.y;
                let fy = terrain_height(fx, fz);
                snow_step_pos = Some(DVec3::new(fx as f64, fy as f64, fz as f64));
            }
        }

        // Reset snow displacement cleanly to flat outside Winter, and hot-upload GPU heightmap on edits!
        if winter_w < 0.25 {
            self.snow_disp.reset();
        }
        self.snow_disp.flush_if_dirty(&self.assets, self.snow_disp_tex_id);

        // 7. Update interactive meadow grass tufts: breeze sway + real-time character trampling flatten + winter burial!
        let grass_season_h = 1.0 - smoothstep(11.3, 12.3, t);
        for g in &self.interactive_grass {
            if grass_season_h < 0.02 {
                world.set_world_transform(
                    g.entity,
                    g.base_pos - DVec3::Y * 1.5,
                    g.base_rot,
                    Some(Vec3::splat(0.001)),
                );
                continue;
            }
            let gx = g.base_pos.x as f32;
            let gz = g.base_pos.z as f32;
            let (bend_dir, bend_str) = self.trail.sample_grass_bend(Vec2::new(gx, gz));

            // Gentle rolling meadow wind wave across world XZ
            let wave = (t * 2.1 + gx * 0.35 + gz * 0.28 + g.phase).sin() * 0.14;
            let wind_rot = Quat::from_rotation_z(-wave) * Quat::from_rotation_x(wave * 0.45);

            // Real-time trampling push-down away from runner path (`up to 74 deg` flat!)
            let trample_rot = if bend_str > 0.01 {
                let axis = Vec3::new(-bend_dir.y, 0.0, bend_dir.x).normalize_or(Vec3::X);
                Quat::from_axis_angle(axis, bend_str * 1.28)
            } else {
                Quat::IDENTITY
            };

            let scale = Vec3::new(
                g.base_scale.x,
                g.base_scale.y * grass_season_h * (1.0 - 0.35 * bend_str),
                g.base_scale.z,
            );
            world.set_world_transform(
                g.entity,
                g.base_pos,
                trample_rot * wind_rot * g.base_rot,
                Some(scale),
            );
        }

        // 8. Drive UE6 Niagara Seasonal Weather VFX (Summer Pollen / Autumn Leaves / Winter Snow + Step Puffs)!
        self.vfx_accum += dt.clamp(0.0, 0.05);
        if let Some(vfx) = world.resource_mut::<VfxWorld>() {
            if let Some(step_p) = snow_step_pos {
                vfx.channel.publish_burst(VfxBurstEvent {
                    system: self.vfx_step_puff,
                    position: step_p,
                    rotation: Quat::IDENTITY,
                    scale: 1.0,
                    color_tint: [1.0, 1.0, 1.0],
                });
            }
            let emit_interval = if winter_w > 0.4 {
                0.14
            } else if autumn_w > 0.4 {
                0.18
            } else {
                0.35
            };
            if self.vfx_accum >= emit_interval {
                self.vfx_accum = 0.0;
                let sys = if winter_w > 0.45 {
                    self.vfx_snow
                } else if autumn_w > 0.45 {
                    self.vfx_leaves
                } else {
                    self.vfx_pollen
                };
                vfx.channel.publish_burst(VfxBurstEvent {
                    system: sys,
                    position: DVec3::new(0.0, 0.5, 1.5),
                    rotation: Quat::IDENTITY,
                    scale: 1.0,
                    color_tint: [1.0, 1.0, 1.0],
                });
            }
        }
        let _ = self.sun_entity;
    }
}

fn apply_prop_visibility(world: &mut engine_world::World, prop: SeasonalProp, vis: f32) {
    if vis < 0.02 {
        world.set_world_transform(
            prop.entity,
            prop.base_pos - DVec3::Y * 45.0,
            prop.base_rot,
            Some(Vec3::splat(0.001)),
        );
    } else {
        world.set_world_transform(
            prop.entity,
            prop.base_pos,
            prop.base_rot,
            Some(prop.base_scale * vis),
        );
    }
}
