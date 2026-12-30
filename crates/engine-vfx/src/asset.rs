//! UE6 Niagara-modeled VFX Asset descriptors (`VfxSystemAsset`, `VfxEmitterAsset`,
//! modular Spawn / ShapeLocation / Velocity / Forces / Curves / Renderers).

use glam::{Vec3, Vec4};
use serde::{Deserialize, Serialize};

/// Stable handle identifying a registered `VfxSystemAsset` in `VfxWorld`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VfxSystemId(pub u32);

/// UE Niagara simulation execution target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SimTarget {
    /// Persistent GPU Compute particle pool (`shaders/effects/niagara_sim.slang`) with forces, curl noise & collision bounce.
    #[default]
    GpuCompute,
    /// UE 5.10 Niagara Stateless analytic mode (lightweight deterministic bursts).
    Stateless,
}

/// Coordinate space of particle simulation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SimSpace {
    #[default]
    World,
    Local,
}

/// System loop policy (matches `ENiagaraLoopBehavior`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoopBehavior {
    #[default]
    Once,
    Infinite,
    Multiple(u32),
}

/// 4-stop HDR RGBA Color-Over-Life curve (`t = 0.0, 0.33, 0.66, 1.0`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ColorCurve4 {
    pub stops: [[f32; 4]; 4],
}

impl Default for ColorCurve4 {
    fn default() -> Self {
        Self {
            stops: [
                [1.0, 1.0, 1.0, 1.0],
                [1.0, 0.8, 0.4, 1.0],
                [1.0, 0.3, 0.05, 0.7],
                [0.4, 0.05, 0.0, 0.0],
            ],
        }
    }
}

#[inline]
fn curve4_segment(u: f32) -> (usize, f32) {
    let t = u.clamp(0.0, 1.0) * 3.0;
    let i = (t.floor() as usize).min(2);
    (i, t - i as f32)
}

impl ColorCurve4 {
    pub fn sample(&self, u: f32) -> [f32; 4] {
        let (i, f) = curve4_segment(u);
        Vec4::from_array(self.stops[i])
            .lerp(Vec4::from_array(self.stops[i + 1]), f)
            .to_array()
    }
}

/// 4-stop Size-Over-Life multiplier curve (`t = 0.0, 0.33, 0.66, 1.0`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SizeCurve4 {
    pub stops: [f32; 4],
}

impl Default for SizeCurve4 {
    fn default() -> Self {
        Self {
            stops: [0.3, 1.0, 0.75, 0.0],
        }
    }
}

impl SizeCurve4 {
    pub fn sample(&self, u: f32) -> f32 {
        let (i, f) = curve4_segment(u);
        self.stops[i] + (self.stops[i + 1] - self.stops[i]) * f
    }
}

/// Emitter spawn module configuration (matches Niagara `SpawnRate` + `SpawnBurstInstantaneous`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EmitterSpawn {
    /// Continuous spawn rate (particles per second).
    pub rate_per_sec: f32,
    /// Instantaneous bursts `(trigger_time_s, particle_count)`.
    pub bursts: Vec<(f32, u32)>,
    /// Optional spawn-per-unit-distance (`> 0` emits particles as emitter moves).
    pub per_meter: f32,
}

/// UE Niagara `ShapeLocation` module.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub enum ShapeLocation {
    #[default]
    Point,
    Sphere {
        radius: f32,
        surface_only: bool,
    },
    Ring {
        radius: f32,
        thickness: f32,
    },
    Cone {
        radius: f32,
        height: f32,
    },
    Box {
        half_extents: Vec3,
    },
    LineSegment {
        start: Vec3,
        end: Vec3,
    },
}

/// UE Niagara `AddVelocity` module.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum InitialVelocity {
    Radial {
        speed_min: f32,
        speed_max: f32,
    },
    Directional {
        dir: Vec3,
        spread_deg: f32,
        speed_min: f32,
        speed_max: f32,
    },
    Cone {
        axis: Vec3,
        angle_deg: f32,
        speed_min: f32,
        speed_max: f32,
    },
    Tangential {
        axis: Vec3,
        speed_min: f32,
        speed_max: f32,
        upward_boost: f32,
    },
}

impl InitialVelocity {
    /// Stationary emitter (ground sigils, shockwave rings, impact flares).
    pub const ZERO: Self = Self::Radial {
        speed_min: 0.0,
        speed_max: 0.0,
    };
}

impl Default for InitialVelocity {
    fn default() -> Self {
        Self::Radial {
            speed_min: 1.0,
            speed_max: 3.0,
        }
    }
}

/// Composable GPU force modules (mirrors UE `NiagaraStateless` + `SolveForcesAndVelocity`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ForceModules {
    pub gravity: Vec3,
    pub drag: f32,
    pub curl_strength: f32,
    pub curl_frequency: f32,
    pub curl_speed: f32,
    pub vortex_axis: Vec3,
    pub vortex_strength: f32,
    pub vortex_pull_in: f32,
    /// Local offset from emitter origin for point attractor/repulsor.
    pub attractor_offset: Vec3,
    /// Positive attracts, negative repels.
    pub attractor_strength: f32,
    pub attractor_radius: f32,
    /// Optional ground plane Y height for analytic GPU collision bounce (`None` disables).
    pub ground_bounce_y: Option<f32>,
    pub bounce_restitution: f32,
}

impl Default for ForceModules {
    fn default() -> Self {
        Self {
            gravity: Vec3::new(0.0, -9.8, 0.0),
            drag: 0.6,
            curl_strength: 0.0,
            curl_frequency: 1.2,
            curl_speed: 1.5,
            vortex_axis: Vec3::Y,
            vortex_strength: 0.0,
            vortex_pull_in: 0.0,
            attractor_offset: Vec3::ZERO,
            attractor_strength: 0.0,
            attractor_radius: 1.5,
            ground_bounce_y: None,
            bounce_restitution: 0.45,
        }
    }
}

/// Procedural high-craft GPU sprite SDF / material shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum SpriteShape {
    #[default]
    SoftGlow = 0,
    SparkNeedle = 1,
    ShockwaveRing = 2,
    ArcaneSigil = 3,
    SmokePuff = 4,
    SlashCrescent = 5,
    StarFlare = 6,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum SpriteBlend {
    #[default]
    Additive = 0,
    AlphaBlend = 1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum SpriteAlign {
    /// Camera-facing billboard.
    #[default]
    CameraFacing = 0,
    /// Velocity-aligned stretched billboard (sparks, needles, slash waves).
    VelocityAligned = 1,
    /// Flat on world XZ ground plane (shockwaves, ground runes, impact rings).
    GroundXZ = 2,
    /// Vertical cylinder aligned to world Y (energy pillars, rising flares).
    AxisY = 3,
    /// Oriented by emitter rotation forward/right (angled slash waves, energy arcs).
    EmitterOriented = 4,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SpriteRendererSpec {
    pub shape: SpriteShape,
    pub blend: SpriteBlend,
    pub alignment: SpriteAlign,
    pub soft_fade_m: f32,
    pub velocity_stretch: f32,
    pub emissive_boost: f32,
    pub ring_inner_ratio: f32,
    pub uv_scroll_speed: f32,
}

impl Default for SpriteRendererSpec {
    fn default() -> Self {
        Self {
            shape: SpriteShape::SoftGlow,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::CameraFacing,
            soft_fade_m: 0.25,
            velocity_stretch: 0.0,
            emissive_boost: 1.0,
            ring_inner_ratio: 0.72,
            uv_scroll_speed: 1.5,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum RibbonBlend {
    #[default]
    Additive = 0,
    AlphaBlend = 1,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct RibbonRendererSpec {
    pub blend: RibbonBlend,
    pub width: f32,
    pub noise_erosion: f32,
    pub uv_scroll_speed: f32,
    pub soft_fade_m: f32,
    pub core_boost: f32,
}

impl Default for RibbonRendererSpec {
    fn default() -> Self {
        Self {
            blend: RibbonBlend::Additive,
            width: 0.35,
            noise_erosion: 0.45,
            uv_scroll_speed: 2.5,
            soft_fade_m: 0.15,
            core_boost: 2.5,
        }
    }
}

/// Real UE Niagara `UNiagaraLightRendererProperties` — drives dynamic scene `GpuLight`s from VFX.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct LightRendererSpec {
    pub color: [f32; 3],
    pub peak_intensity: f32,
    pub range: f32,
    pub radius: f32,
    pub intensity_curve: SizeCurve4,
    pub local_offset: Vec3,
}

impl Default for LightRendererSpec {
    fn default() -> Self {
        Self {
            color: [1.0, 0.55, 0.18],
            peak_intensity: 80.0,
            range: 10.0,
            radius: 0.35,
            intensity_curve: SizeCurve4 {
                stops: [1.0, 0.65, 0.20, 0.0],
            },
            local_offset: Vec3::new(0.0, 0.5, 0.0),
        }
    }
}

/// Renderer attached to a `VfxEmitterAsset`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum VfxRenderer {
    Sprite(SpriteRendererSpec),
    Ribbon(RibbonRendererSpec),
    Light(LightRendererSpec),
}

/// Modular Niagara Emitter Asset (`Spawn -> Init -> Forces -> Curves -> Renderer`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VfxEmitterAsset {
    pub name: String,
    pub sim_target: SimTarget,
    pub sim_space: SimSpace,
    pub local_offset: Vec3,
    pub spawn: EmitterSpawn,
    pub shape: ShapeLocation,
    pub velocity: InitialVelocity,
    pub lifetime_range: [f32; 2],
    pub size_range: [f32; 2],
    pub rotation_speed_range: [f32; 2],
    pub forces: ForceModules,
    pub color_over_life: ColorCurve4,
    pub size_over_life: SizeCurve4,
    pub renderer: VfxRenderer,
}

impl Default for VfxEmitterAsset {
    fn default() -> Self {
        Self {
            name: "Emitter".to_owned(),
            sim_target: SimTarget::GpuCompute,
            sim_space: SimSpace::World,
            local_offset: Vec3::ZERO,
            spawn: EmitterSpawn::default(),
            shape: ShapeLocation::Point,
            velocity: InitialVelocity::default(),
            lifetime_range: [0.4, 0.9],
            size_range: [0.1, 0.25],
            rotation_speed_range: [-2.0, 2.0],
            forces: ForceModules::default(),
            color_over_life: ColorCurve4::default(),
            size_over_life: SizeCurve4::default(),
            renderer: VfxRenderer::Sprite(SpriteRendererSpec::default()),
        }
    }
}

impl VfxEmitterAsset {
    /// Conservative upper bound on particle/ribbon lifetime for GPU slot retention and aging.
    #[inline]
    pub(crate) fn max_lifetime_s(&self) -> f32 {
        self.lifetime_range[0].max(self.lifetime_range[1]).max(0.05)
    }
}

/// Top-level UE Niagara `UNiagaraSystem` asset combining multiple synchronized emitters.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VfxSystemAsset {
    pub name: String,
    pub loop_behavior: LoopBehavior,
    pub duration_s: f32,
    pub max_distance_m: f32,
    pub emitters: Vec<VfxEmitterAsset>,
}

impl VfxSystemAsset {
    pub fn new(name: impl Into<String>, duration_s: f32) -> Self {
        Self {
            name: name.into(),
            loop_behavior: LoopBehavior::Once,
            duration_s,
            max_distance_m: 120.0,
            emitters: Vec::new(),
        }
    }

    pub fn with_emitter(mut self, emitter: VfxEmitterAsset) -> Self {
        self.emitters.push(emitter);
        self
    }
}
