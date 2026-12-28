//! Persistent Niagara GPU particle buffers, push-constant ABI checks, and blackboard frame handoff.

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{ComputeBuffer, MemoryClass, MemoryLocation, RenderBuffer, RenderContext};
use engine_rhi::BufferUsage;
use engine_vfx::{
    GPU_VFX_MAX_EMITTERS, GPU_VFX_MAX_PARTICLES, GPU_VFX_MAX_RIBBON_QUADS,
    GPU_VFX_MAX_SPAWN_BATCHES, GPU_VFX_PERSISTENT_EMITTERS, GpuVfxEmitterDesc, GpuVfxParticle,
    GpuVfxRibbonQuad, GpuVfxSpawnBatch,
};
use glam::DVec3;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32},
};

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

pub(super) struct NiagaraUploads {
    pub emitters_buf: [RenderBuffer; 2],
    pub spawns_buf: [RenderBuffer; 2],
    pub ribbons_buf: [RenderBuffer; 2],
    pub ribbon_scratch: Vec<GpuVfxRibbonQuad>,
}

/// Persistent GPU particle pool & double-buffered upload ring stored inside `FeatureStorage`.
/// Single-frame sorting & render lists (`alive_alpha`, `alive_alpha_unsorted`, `alpha_buckets`,
/// `alive_add`) live in `TransientBufferPool` so they alias cleanly across frames (~1 MiB saved).
pub(super) struct NiagaraGpuState {
    pub particles_buf: RenderBuffer,
    pub emitter_table_buf: RenderBuffer,
    pub state_buf: RenderBuffer,
    pub alive_ping_pong: [RenderBuffer; 2],
    pub uploads: Mutex<NiagaraUploads>,
    pub initialized: AtomicBool,
    pub ping_parity: AtomicU32,
    pub prev_cam_pos: Mutex<Option<DVec3>>,
}

impl NiagaraGpuState {
    pub(super) fn get_or_init(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let gpu_buf = |name: &str, size: u64, usage: BufferUsage| {
                env.gpu_scene.create_buffer(
                    MemoryClass::Compute,
                    name,
                    size,
                    usage,
                    MemoryLocation::GpuOnly,
                )
            };
            let upload_pair = |base: &str, size: u64| -> Result<[RenderBuffer; 2]> {
                let b0 = env.gpu_scene.create_buffer(
                    MemoryClass::Upload,
                    &format!("{base}_0"),
                    size,
                    BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS,
                    MemoryLocation::CpuToGpu,
                )?;
                let b1 = env.gpu_scene.create_buffer(
                    MemoryClass::Upload,
                    &format!("{base}_1"),
                    size,
                    BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS,
                    MemoryLocation::CpuToGpu,
                )?;
                Ok([b0, b1])
            };

            let particles_bytes =
                u64::from(GPU_VFX_MAX_PARTICLES) * std::mem::size_of::<GpuVfxParticle>() as u64;
            let emitter_table_bytes = u64::from(GPU_VFX_PERSISTENT_EMITTERS)
                * std::mem::size_of::<GpuVfxEmitterDesc>() as u64;
            let index_bytes = u64::from(GPU_VFX_MAX_PARTICLES) * 4;
            let emitters_bytes =
                u64::from(GPU_VFX_MAX_EMITTERS) * std::mem::size_of::<GpuVfxEmitterDesc>() as u64;
            let spawns_bytes = u64::from(GPU_VFX_MAX_SPAWN_BATCHES)
                * std::mem::size_of::<GpuVfxSpawnBatch>() as u64;
            let ribbons_bytes = u64::from(GPU_VFX_MAX_RIBBON_QUADS)
                * std::mem::size_of::<GpuVfxRibbonQuad>() as u64;

            Ok(Self {
                particles_buf: gpu_buf(
                    "NiagaraParticles64B",
                    particles_bytes,
                    BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS,
                )?,
                emitter_table_buf: gpu_buf(
                    "NiagaraEmitterTable",
                    emitter_table_bytes,
                    BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS,
                )?,
                state_buf: gpu_buf(
                    "NiagaraStateHeader",
                    128,
                    BufferUsage::STORAGE_BUFFER
                        | BufferUsage::INDIRECT_BUFFER
                        | BufferUsage::SHADER_DEVICE_ADDRESS,
                )?,
                alive_ping_pong: [
                    gpu_buf(
                        "NiagaraAlivePing",
                        index_bytes,
                        BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS,
                    )?,
                    gpu_buf(
                        "NiagaraAlivePong",
                        index_bytes,
                        BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS,
                    )?,
                ],
                uploads: Mutex::new(NiagaraUploads {
                    emitters_buf: upload_pair("NiagaraEmitters", emitters_bytes)?,
                    spawns_buf: upload_pair("NiagaraSpawns", spawns_bytes)?,
                    ribbons_buf: upload_pair("NiagaraRibbons", ribbons_bytes)?,
                    ribbon_scratch: Vec::new(),
                }),
                initialized: AtomicBool::new(false),
                ping_parity: AtomicU32::new(0),
                prev_cam_pos: Mutex::new(None),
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
