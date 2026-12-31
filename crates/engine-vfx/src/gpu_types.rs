//! GPU ABI structs shared between `engine-vfx` (CPU packet compiler), `render-effects`
//! (GPU buffer uploads & indirect dispatches), and `shaders/effects/niagara_*.slang`.

use bytemuck::{Pod, Zeroable};

/// Persistent GPU particle pool capacity (64K active stateful particles = 4.0 MiB VRAM at 64 B/particle).
pub const GPU_VFX_MAX_PARTICLES: u32 = 65_536;
/// Max unique emitter parameter updates uploaded per frame.
pub const GPU_VFX_MAX_EMITTERS: u32 = 256;
/// Persistent GPU emitter constant table slots indexed by `emitter_slot: u16` (1024 × 256 B = 256 KiB).
/// Lets expired one-shot bursts keep their curve/force constants resident while particles finish flying.
pub const GPU_VFX_PERSISTENT_EMITTERS: u32 = 1_024;
/// Max GPU spawn commands submitted in one frame.
pub const GPU_VFX_MAX_SPAWN_BATCHES: u32 = 512;
/// Max hardware-rasterized ribbon quads (blade slash arcs, lightning bolts, energy trails) per frame.
pub const GPU_VFX_MAX_RIBBON_QUADS: u32 = 16_384;

/// 64-byte persistent GPU particle record (`shaders/effects/niagara_common.slang::GpuVfxParticle`).
/// Immutable emitter curves & force parameters live in the persistent GPU emitter table indexed by
/// `meta[0] & (GPU_VFX_PERSISTENT_EMITTERS - 1)` (`emitter_slot`), shrinking the 65,536-particle pool from 13.0 MiB to 4.0 MiB.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVfxParticle {
    /// `xyz` = cam-relative world pos (or emitter-local pos), `w` = age (`< 0` dead).
    pub pos_age: [f32; 4],
    /// `xyz` = velocity (m/s), `w` = lifetime (s).
    pub vel_life: [f32; 4],
    /// `x` = base_size, `y` = roll angle (rad), `z` = angular velocity (rad/s), `w` = reserved.
    pub size_rot: [f32; 4],
    /// `x` = `emitter_slot | (flags << 16)`, `y` = RNG seed, `z` = packed half2 `tint.rg`, `w` = packed half2 `tint.b, 1.0`.
    pub meta: [u32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuVfxParticle>() == 64);

/// 256-byte GPU emitter runtime descriptor (`shaders/effects/niagara_common.slang::GpuVfxEmitterDesc`).
/// Mirrors UE Niagara `FNiagaraEmitterGPUParams` + `NiagaraStateless` force/curve parameters.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVfxEmitterDesc {
    /// Emitter world origin (`xyz`) and uniform scale (`w`).
    pub origin_scale: [f32; 4],
    /// Emitter orientation quaternion (`xyzw`).
    pub rotation: [f32; 4],
    /// Gravity vector (`xyz`) and linear drag coefficient (`w`).
    pub gravity_drag: [f32; 4],
    /// Curl noise (`x`=strength, `y`=frequency, `z`=scroll_speed, `w`=ground_bounce_y).
    pub curl_ground: [f32; 4],
    /// Vortex (`xyz`=world axis, `w`=angular strength).
    pub vortex_axis_strength: [f32; 4],
    /// Attractor (`xyz`=world target pos, `w`=pull strength; positive attracts, negative repels).
    pub attractor_pos_strength: [f32; 4],
    /// Bounce & rendering parameters: `x`=restitution, `y`=soft_fade_m, `z`=velocity_stretch, `w`=emissive_boost.
    pub bounce_render: [f32; 4],
    /// Rendering flags & enums: `x`=sprite_shape, `y`=blend_mode (0=additive, 1=alpha), `z`=alignment (0=cam, 1=vel, 2=ground_xz, 3=axis_y, 4=emitter), `w`=flags.
    pub render_flags: [u32; 4],
    /// 4-stop HDR RGBA Color-Over-Life LUT (stops at normalized age `0.0, 0.33, 0.66, 1.0`).
    pub color_stops: [[f32; 4]; 4],
    /// 4-stop Size-Over-Life multiplier (`x,y,z,w` at `0.0, 0.33, 0.66, 1.0`).
    pub size_stops: [f32; 4],
    /// Extra per-emitter tuning: `x`=vortex_pull_in, `y`=attractor_radius, `z`=ring_inner_ratio, `w`=uv_scroll_speed.
    pub extra: [f32; 4],
    /// `pad0[0]` stores the persistent `emitter_slot: u16` as `f32::from_bits(slot)`.
    pub pad0: [f32; 4],
    pub pad1: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuVfxEmitterDesc>() == 256);

impl Default for GpuVfxEmitterDesc {
    fn default() -> Self {
        Self {
            origin_scale: [0.0, 0.0, 0.0, 1.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            gravity_drag: [0.0, -9.8, 0.0, 0.5],
            curl_ground: [0.0, 1.0, 1.0, -1000.0],
            vortex_axis_strength: [0.0, 1.0, 0.0, 0.0],
            attractor_pos_strength: [0.0, 0.0, 0.0, 0.0],
            bounce_render: [0.45, 0.25, 0.0, 1.0],
            render_flags: [0, 0, 0, 0],
            color_stops: [[1.0; 4]; 4],
            size_stops: [1.0, 1.0, 0.8, 0.0],
            extra: [0.0, 1.0, 0.72, 1.5],
            pad0: [0.0; 4],
            pad1: [0.0; 4],
        }
    }
}

/// 112-byte GPU spawn batch command (`shaders/effects/niagara_common.slang::GpuVfxSpawnBatch`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVfxSpawnBatch {
    /// `x`=persistent emitter_slot (0..1023), `y`=count, `z`=shape_kind, `w`=vel_kind.
    pub header: [u32; 4],
    /// Shape parameters (`xyz`=extents/axis/end, `w`=radius/angle).
    pub shape_a: [f32; 4],
    /// Shape extra (`xyz`=line_start/offset, `w`=surface_only_or_thickness).
    pub shape_b: [f32; 4],
    /// Velocity direction/axis (`xyz`), spread/angle radians (`w`).
    pub vel_dir_spread: [f32; 4],
    /// `x`=speed_min, `y`=speed_max, `z`=life_min, `w`=life_max.
    pub speed_life: [f32; 4],
    /// `x`=size_min, `y`=size_max, `z`=rot_speed_min, `w`=rot_speed_max.
    pub size_rot: [f32; 4],
    /// `xyz`=per-burst color override multiplier, `w`=seed (as f32 bits).
    pub tint_seed: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuVfxSpawnBatch>() == 112);

/// 112-byte GPU-ready Ribbon Quad segment (`shaders/effects/niagara_common.slang::GpuVfxRibbonQuad`).
/// Represents one smoothed segment of a dual-edge sword trail or lightning/energy ribbon.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVfxRibbonQuad {
    /// Vertex 0 (base/left at segment start `u0`): `xyz` = world pos, `w` = `u0` (0=head, 1=tail).
    pub p0_u0: [f32; 4],
    /// Vertex 1 (tip/right at segment start `u0`): `xyz` = world pos, `w` = `u1` (next segment).
    pub p1_u1: [f32; 4],
    /// Vertex 2 (base/left at segment end `u1`): `xyz` = world pos, `w` = `noise_erosion`.
    pub p2_erosion: [f32; 4],
    /// Vertex 3 (tip/right at segment end `u1`): `xyz` = world pos, `w` = `uv_scroll`.
    pub p3_scroll: [f32; 4],
    /// HDR RGBA color at start (`u0`).
    pub color0: [f32; 4],
    /// HDR RGBA color at end (`u1`).
    pub color1: [f32; 4],
    /// `x`=style (0=blade_slash, 1=lightning_arc, 2=energy_beam, 3=smoke_ribbon), `y`=soft_fade_m, `z`=core_boost, `w`=time_s.
    pub params: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuVfxRibbonQuad>() == 112);

/// Dynamic light emitted by a Niagara `LightRenderer` for the current frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct VfxDynamicLight {
    pub position: [f64; 3],
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
    pub radius: f32,
}

/// Complete frame snapshot transferred from `VfxWorld` (GT) to `render-effects` (RT/GPU).
#[derive(Clone, Debug, Default)]
pub struct VfxFramePacket {
    /// Simulation delta time for GPU compute particle integration.
    pub dt: f32,
    /// Monotonic VFX clock (seconds).
    pub time_s: f32,
    /// Conservative upper bound (seconds) until the longest-lived spawned GPU particle expires.
    /// Replaces hard-coded linger frame guesses so GPU simulation retires promptly once all particles die.
    pub max_particle_life_remaining_s: f32,
    /// True on the first GPU work packet after startup or idle. The render pass also handles scene cuts.
    pub reset_pool: bool,
    pub emitters: Vec<GpuVfxEmitterDesc>,
    /// Sprite demand after distance and descriptor culling, before the per-frame ring limit.
    /// One saturated u32 request per uploaded emitter. CPU telemetry only, never a dispatch size.
    pub requested_particles: u64,
    pub spawns: Vec<GpuVfxSpawnBatch>,
    pub ribbon_quads: Vec<GpuVfxRibbonQuad>,
    pub dynamic_lights: Vec<VfxDynamicLight>,
}

impl VfxFramePacket {
    /// True when this packet carries GPU sprite/ribbon simulation or raster work.
    #[inline]
    pub fn has_gpu_work(&self) -> bool {
        !self.emitters.is_empty()
            || !self.spawns.is_empty()
            || !self.ribbon_quads.is_empty()
            || self.max_particle_life_remaining_s > 0.0
    }
}
