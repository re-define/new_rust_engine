//! Persistent Niagara GPU particle buffers, push-constant ABI checks, and blackboard frame handoff.

use super::upload::NiagaraUploads;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    BlackboardSlot, ComputeBuffer, MemoryClass, MemoryLocation, RenderBuffer, RenderContext, prod,
};
use engine_rhi::BufferUsage;
use engine_vfx::{
    GPU_VFX_MAX_PARTICLES, GPU_VFX_PERSISTENT_EMITTERS, GpuVfxEmitterDesc, GpuVfxParticle,
};
use std::sync::{Arc, Mutex};

include!(concat!(env!("OUT_DIR"), "/vfx_struct_checks.rs"));

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct NiagaraSimPush {
    pub particles_bda: u64,
    pub state_bda: u64,
    pub emitter_table_bda: u64,
    pub frame_emitters_bda: u64,
    pub spawns_bda: u64,
    pub alive_in_bda: u64,
    pub alive_out_bda: u64,
    pub alive_alpha_bda: u64,
    pub alive_add_bda: u64,
    pub alive_alpha_unsorted_bda: u64,
    pub alpha_buckets_bda: u64,
    pub cam_shift: [f32; 3],
    pub dt: f32,
    pub time_s: f32,
    pub spawn_count: u32,
    pub emitter_count: u32,
    pub pad0: u32,
}
engine_render_core::assert_push_abi!(NiagaraSimPush =>
    crate::pipelines::shaders::NIAGARA_RESET_COMP_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_SPAWN_COMP_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_CLEAR_INDIRECT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_FINALIZE_SIM_ARGS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_SIMULATE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_ALPHA_PREFIX_COMP_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_ALPHA_SCATTER_COMP_PUSH_BYTES,
);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct NiagaraRenderPush {
    pub camera_bda: u64,
    pub vis64_bda: u64,
    pub particles_bda: u64,
    pub emitter_table_bda: u64,
    pub alive_indices_bda: u64,
    pub ribbons_bda: u64,
    pub time_s: f32,
    pub ribbon_count: u32,
}
engine_render_core::assert_push_abi!(NiagaraRenderPush =>
    crate::pipelines::shaders::NIAGARA_SPRITE_VERT_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_SPRITE_FRAG_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_RIBBON_VERT_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_RIBBON_FRAG_PUSH_BYTES,
);

/// `VfxStateHeader` byte offsets matching `shaders/effects/niagara_common.slang`:
/// `[0..15]` counters, `[16..31]` `draw_alpha`, `[32..47]` `draw_additive`,
/// `[48..63]` `alpha_scatter_dispatch`, `[64..79]` `sim_dispatch`.
const STATE_HEADER_BYTES: u64 = 128;
pub(super) const DRAW_ALPHA_OFFSET: u64 = 16;
pub(super) const DRAW_ADDITIVE_OFFSET: u64 = 32;
pub(super) const ALPHA_SCATTER_DISPATCH_OFFSET: u64 = 48;
pub(super) const SIM_DISPATCH_OFFSET: u64 = 64;
pub(super) const DRAW_INDIRECT_STRIDE: u32 = 16;
pub(super) const ALPHA_DEPTH_BUCKETS: u64 = 256;

/// Per-viewport particle pool and upload ring. Each camera needs its own simulation history.
/// Single-frame sorting & render lists (`alive_alpha`, `alive_alpha_unsorted`, `alpha_buckets`,
/// `alive_add`) live in `TransientBufferPool` so they alias cleanly across frames (~1 MiB saved).
pub(super) struct NiagaraGpuState {
    pub particles_buf: RenderBuffer,
    pub emitter_table_buf: RenderBuffer,
    pub state_buf: RenderBuffer,
    pub alive_ping_pong: [RenderBuffer; 2],
    pub uploads: Mutex<NiagaraUploads>,
}

impl NiagaraGpuState {
    pub(super) fn get_or_init(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.viewport.features.get_or_init(|| {
            let storage_bda = BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS;
            let gpu_buf = |name: &str, size: u64, usage: BufferUsage| {
                env.gpu_scene.create_buffer(
                    MemoryClass::Compute,
                    name,
                    size,
                    usage,
                    MemoryLocation::GpuOnly,
                )
            };
            let particles_bytes =
                u64::from(GPU_VFX_MAX_PARTICLES) * size_of::<GpuVfxParticle>() as u64;
            let emitter_table_bytes =
                u64::from(GPU_VFX_PERSISTENT_EMITTERS) * size_of::<GpuVfxEmitterDesc>() as u64;
            let index_bytes = u64::from(GPU_VFX_MAX_PARTICLES) * 4;
            Ok(Self {
                particles_buf: gpu_buf("NiagaraParticles64B", particles_bytes, storage_bda)?,
                emitter_table_buf: gpu_buf(
                    "NiagaraEmitterTable",
                    emitter_table_bytes,
                    storage_bda,
                )?,
                state_buf: gpu_buf(
                    "NiagaraStateHeader",
                    STATE_HEADER_BYTES,
                    storage_bda | BufferUsage::INDIRECT_BUFFER,
                )?,
                alive_ping_pong: [
                    gpu_buf("NiagaraAlivePing", index_bytes, storage_bda)?,
                    gpu_buf("NiagaraAlivePong", index_bytes, storage_bda)?,
                ],
                uploads: Mutex::new(NiagaraUploads::new(env)?),
            })
        })
    }
}

/// Blackboard frame state passed from `NiagaraStage::Simulate` to `NiagaraStage::Render`.
#[derive(Clone, Copy)]
pub(super) struct NiagaraFrameInfo {
    pub ribbon_add_count: u32,
    pub ribbon_alpha_count: u32,
    pub time_s: f32,
    pub ribbons_handle: engine_rhi::BufferHandle,
    pub ribbons_bda: u64,
    pub alive_alpha: ComputeBuffer,
    pub alive_add: ComputeBuffer,
}

impl BlackboardSlot for NiagaraFrameInfo {
    type Product = prod::NiagaraVfx;
    type Value = Self;
}
