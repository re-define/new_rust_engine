//! GPU ABI structs shared between `engine-vfx` (CPU packet compiler), `engine-render-core`
//! (frame snapshot & buffer uploads), and `shaders/niagara_*.slang` (GPU Compute & Raster).

use bytemuck::{Pod, Zeroable};

/// Persistent GPU particle pool capacity (64K active stateful particles = 4 MiB VRAM).
pub const GPU_VFX_MAX_PARTICLES: u32 = 65_536;
/// Max unique emitter parameter descriptors active in one frame.
pub const GPU_VFX_MAX_EMITTERS: u32 = 256;
/// Max GPU spawn commands submitted in one frame.
pub const GPU_VFX_MAX_SPAWN_BATCHES: u32 = 512;
/// Max hardware-rasterized ribbon quads (blade slash arcs, lightning bolts, energy trails) per frame.
pub const GPU_VFX_MAX_RIBBON_QUADS: u32 = 16_384;

/// 208-byte self-contained persistent GPU particle record (`shaders/niagara_common.slang::GpuVfxParticle`).
/// Self-contained per-particle curves & forces guarantee zero lifetime hazards when emitters expire.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVfxParticle {
    pub pos_age: [f32; 4],
    pub vel_life: [f32; 4],
    pub size_rot: [f32; 4],
    pub size_stops: [f32; 4],
    pub color_01: [u32; 4],
    pub color_23: [u32; 4],
    pub gravity_drag: [f32; 4],
    pub curl_ground: [f32; 4],
    pub vortex_origin: [f32; 4],
    pub attractor_params: [f32; 4],
    pub orient_quat: [f32; 4],
    pub render_misc: [f32; 4],
    pub flags_seed: [u32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuVfxParticle>() == 208);

/// 256-byte GPU emitter runtime descriptor (`shaders/niagara_common.slang::GpuVfxEmitterDesc`).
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
    /// Rendering flags & enums: `x`=sprite_shape, `y`=blend_mode (0=additive, 1=alpha), `z`=alignment (0=cam, 1=vel, 2=ground_xz, 3=axis_y), `w`=flags.
    pub render_flags: [u32; 4],
    /// 4-stop HDR RGBA Color-Over-Life LUT (stops at normalized age `0.0, 0.33, 0.66, 1.0`).
    pub color_stops: [[f32; 4]; 4],
    /// 4-stop Size-Over-Life multiplier (`x,y,z,w` at `0.0, 0.33, 0.66, 1.0`).
    pub size_stops: [f32; 4],
    /// Extra per-emitter tuning: `x`=vortex_pull_in, `y`=attractor_radius, `z`=ring_inner_ratio, `w`=uv_scroll_speed.
    pub extra: [f32; 4],
    /// Reserved for alignment to exact 256 bytes (16 x float4).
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

/// 112-byte GPU spawn batch command (`shaders/niagara_common.slang::GpuVfxSpawnBatch`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVfxSpawnBatch {
    /// `x`=emitter_idx, `y`=count, `z`=shape_kind, `w`=vel_kind.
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

/// 112-byte GPU-ready Ribbon Quad segment (`shaders/niagara_common.slang::GpuVfxRibbonQuad`).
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
    /// True on scene cut / first frame to reset GPU particle pool cleanly.
    pub reset_pool: bool,
    pub emitters: Vec<GpuVfxEmitterDesc>,
    pub spawns: Vec<GpuVfxSpawnBatch>,
    pub ribbon_quads: Vec<GpuVfxRibbonQuad>,
    pub dynamic_lights: Vec<VfxDynamicLight>,
}

impl VfxFramePacket {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.emitters.is_empty() && self.spawns.is_empty() && self.ribbon_quads.is_empty()
    }
}
