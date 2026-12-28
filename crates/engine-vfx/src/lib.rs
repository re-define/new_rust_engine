//! UE6 Niagara-inspired modular VFX system (`System -> Emitter -> Module Stack -> Renderers`)
//! with Stateless & GPU-Compute simulation descriptors, `VfxDataChannel` event bus,
//! Catmull-Rom ribbon trail generator, and dynamic `LightRenderer` light emission.
//!
//! Pure CPU/data crate (zero Vulkan/RHI dependency) so gameplay, UAF Animation Notifies,
//! and scenes author and drive VFX cleanly while `render-effects` executes the GPU
//! compute simulation (`shaders/effects/niagara_sim.slang`) and HDR hardware rasterization (`shaders/effects/niagara_render.slang`).

pub mod asset;
pub mod gpu_types;
pub mod runtime;

pub use asset::{
    ColorCurve4, EmitterSpawn, ForceModules, InitialVelocity, LightRendererSpec, LoopBehavior,
    RibbonBlend, RibbonRendererSpec, ShapeLocation, SimSpace, SimTarget, SizeCurve4, SpriteAlign,
    SpriteBlend, SpriteRendererSpec, SpriteShape, VfxEmitterAsset, VfxRenderer, VfxSystemAsset,
    VfxSystemId,
};
pub use gpu_types::{
    GPU_VFX_MAX_EMITTERS, GPU_VFX_MAX_PARTICLES, GPU_VFX_MAX_RIBBON_QUADS,
    GPU_VFX_MAX_SPAWN_BATCHES, GPU_VFX_PERSISTENT_EMITTERS, GpuVfxEmitterDesc, GpuVfxParticle,
    GpuVfxRibbonQuad, GpuVfxSpawnBatch, VfxDynamicLight, VfxFramePacket,
};
pub use runtime::{
    VfxAttachedRibbon, VfxBurstEvent, VfxDataChannel, VfxEmitterState, VfxInstanceHandle,
    VfxLightningEvent, VfxRibbonStyle, VfxSystemInstance, VfxWorld,
};
