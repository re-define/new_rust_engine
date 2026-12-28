//! UE6 Niagara GPU Compute Particle Simulator & Hardware HDR Sprite/Ribbon Rasterizer.
//!
//! - 64-byte cache-line-aligned `GpuVfxParticle` (`4.0 MiB` for 65,536 particles) indexing
//!   a persistent 1024-slot GPU emitter constant table (`256 KiB`).
//! - Ping-Pong alive particle lists + GPU indirect compute dispatch (`NiagaraSimulate`
//!   dispatches `ceil(alive_in / 64)` workgroups instead of scanning all 65,536 slots).
//! - 256-bucket back-to-front logarithmic depth sort for flicker-free `AlphaBlend` smoke/dust.

use crate::pipelines::NiagaraPipelines;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer, DispatchSize, GpuCommand, GpuSystemGraph, MemoryClass, MemoryLocation,
    RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage, RenderBlackboard, RenderBuffer,
    RenderContext, RenderSystem,
};
use engine_rhi::{
    BufferUsage, ClearValue, DynamicAttachmentDesc, DynamicRenderingPassDesc, Extent2D, Format,
    ImageLayout, LoadOp, Offset2D, Rect2D, RenderEncoder, StoreOp,
};
use engine_vfx::{
    GPU_VFX_MAX_EMITTERS, GPU_VFX_MAX_PARTICLES, GPU_VFX_MAX_RIBBON_QUADS,
    GPU_VFX_MAX_SPAWN_BATCHES, GPU_VFX_PERSISTENT_EMITTERS, GpuVfxEmitterDesc, GpuVfxParticle,
    GpuVfxRibbonQuad, GpuVfxSpawnBatch,
};

include!(concat!(env!("OUT_DIR"), "/vfx_struct_checks.rs"));
use glam::DVec3;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct NiagaraSimPush {
    particles_bda: u64,
    state_bda: u64,
    emitter_table_bda: u64,
    frame_emitters_bda: u64,
    spawns_bda: u64,
    alive_in_bda: u64,
    alive_out_bda: u64,
    alive_alpha_bda: u64,
    alive_add_bda: u64,
    alive_alpha_unsorted_bda: u64,
    alpha_buckets_bda: u64,
    cam_shift: [f32; 3],
    dt: f32,
    time_s: f32,
    spawn_count: u32,
    emitter_count: u32,
    pad0: u32,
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
struct NiagaraRenderPush {
    camera_bda: u64,
    vis64_bda: u64,
    particles_bda: u64,
    emitter_table_bda: u64,
    alive_indices_bda: u64,
    ribbons_bda: u64,
    time_s: f32,
    ribbon_count: u32,
}
engine_render_core::assert_push_abi!(NiagaraRenderPush =>
    crate::pipelines::shaders::NIAGARA_SPRITE_VERT_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_SPRITE_FRAG_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_RIBBON_VERT_PUSH_BYTES,
    crate::pipelines::shaders::NIAGARA_RIBBON_FRAG_PUSH_BYTES,
);

struct NiagaraUploads {
    emitters_buf: [RenderBuffer; 2],
    spawns_buf: [RenderBuffer; 2],
    ribbons_buf: [RenderBuffer; 2],
    ribbon_scratch: Vec<GpuVfxRibbonQuad>,
}

/// Persistent GPU particle pool & double-buffered upload ring stored inside `FeatureStorage`.
/// Single-frame sorting & render lists (`alive_alpha`, `alive_alpha_unsorted`, `alpha_buckets`,
/// `alive_add`) live in `TransientBufferPool` so they alias cleanly across frames (~1 MiB saved).
struct NiagaraGpuState {
    particles_buf: RenderBuffer,
    emitter_table_buf: RenderBuffer,
    state_buf: RenderBuffer,
    alive_ping_pong: [RenderBuffer; 2],
    uploads: Mutex<NiagaraUploads>,
    initialized: AtomicBool,
    ping_parity: AtomicU32,
    prev_cam_pos: Mutex<Option<DVec3>>,
}

impl NiagaraGpuState {
    fn get_or_init(env: &RenderContext) -> Result<Arc<Self>> {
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
struct NiagaraFrameInfo {
    ribbon_add_count: u32,
    ribbon_alpha_count: u32,
    time_s: f32,
    ribbons_handle: engine_rhi::BufferHandle,
    ribbons_bda: u64,
    alive_alpha: ComputeBuffer,
    alive_add: ComputeBuffer,
}

pub(crate) enum NiagaraStage {
    Simulate,
    Render,
}

impl RenderSystem for NiagaraStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.snapshot
            .extensions
            .get::<engine_vfx::VfxFramePacket>()
            .is_some_and(|vfx| vfx.has_gpu_work())
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let Some(vfx) = env.snapshot.extensions.get::<engine_vfx::VfxFramePacket>() else {
            return Ok(());
        };
        let state = NiagaraGpuState::get_or_init(env)?;
        let pipes = NiagaraPipelines::get(env)?;
        let slot = env.frame_slot() & 1;

        match *self {
            Self::Simulate => {
                let emitter_count = vfx.emitters.len().min(GPU_VFX_MAX_EMITTERS as usize);
                let spawn_count = vfx.spawns.len().min(GPU_VFX_MAX_SPAWN_BATCHES as usize);
                let ribbon_count = vfx
                    .ribbon_quads
                    .len()
                    .min(GPU_VFX_MAX_RIBBON_QUADS as usize);

                let (
                    emitters_handle,
                    emitters_bda,
                    spawns_handle,
                    spawns_bda,
                    ribbons_handle,
                    ribbons_bda,
                    ribbon_add_count,
                    ribbon_alpha_count,
                ) = {
                    let mut uploads_guard = state.uploads.lock().unwrap();
                    let uploads = &mut *uploads_guard;
                    if emitter_count > 0 {
                        uploads.emitters_buf[slot].write_mapped(
                            0,
                            bytemuck::cast_slice(&vfx.emitters[..emitter_count]),
                        )?;
                    }
                    if spawn_count > 0 {
                        uploads.spawns_buf[slot].write_mapped(
                            0,
                            bytemuck::cast_slice(&vfx.spawns[..spawn_count]),
                        )?;
                    }
                    let (mut add_cnt, mut alpha_cnt) = (0u32, 0u32);
                    if ribbon_count > 0 {
                        // Partition ribbons into additive `[0..add_cnt)` and premultiplied smoke
                        // `[add_cnt..ribbon_count)` so smoke trails alpha-blend without per-frame heap alloc.
                        const SMOKE_STYLE: u32 = engine_vfx::VfxRibbonStyle::SmokeTrail as u32;
                        uploads.ribbon_scratch.clear();
                        for q in &vfx.ribbon_quads[..ribbon_count] {
                            if (q.params[0].round() as u32) != SMOKE_STYLE {
                                uploads.ribbon_scratch.push(*q);
                                add_cnt += 1;
                            }
                        }
                        for q in &vfx.ribbon_quads[..ribbon_count] {
                            if (q.params[0].round() as u32) == SMOKE_STYLE {
                                uploads.ribbon_scratch.push(*q);
                                alpha_cnt += 1;
                            }
                        }
                        let scratch_bytes = bytemuck::cast_slice(&uploads.ribbon_scratch);
                        uploads.ribbons_buf[slot].write_mapped(0, scratch_bytes)?;
                    }
                    (
                        uploads.emitters_buf[slot].handle,
                        uploads.emitters_buf[slot].device_address,
                        uploads.spawns_buf[slot].handle,
                        uploads.spawns_buf[slot].device_address,
                        uploads.ribbons_buf[slot].handle,
                        uploads.ribbons_buf[slot].device_address,
                        add_cnt,
                        alpha_cnt,
                    )
                };

                let cur_cam = env.snapshot.camera.world_pos;
                let reset = vfx.reset_pool
                    || env.snapshot.time.resets_history()
                    || !state.initialized.swap(true, Ordering::AcqRel);
                let cam_shift = {
                    let mut guard = state.prev_cam_pos.lock().unwrap();
                    let shift = match *guard {
                        Some(prev) if !reset => (prev - cur_cam).as_vec3(),
                        _ => glam::Vec3::ZERO,
                    };
                    *guard = Some(cur_cam);
                    shift
                };

                let in_idx = (state.ping_parity.fetch_xor(1, Ordering::AcqRel) & 1) as usize;
                let out_idx = in_idx ^ 1;
                let alive_in_buf = &state.alive_ping_pong[in_idx];
                let alive_out_buf = &state.alive_ping_pong[out_idx];

                let p_id = rdg.track_buffer(state.particles_buf.handle);
                let et_id = rdg.track_buffer(state.emitter_table_buf.handle);
                let s_id = rdg.track_buffer(state.state_buf.handle);
                let ain_id = rdg.track_buffer(alive_in_buf.handle);
                let aout_id = rdg.track_buffer(alive_out_buf.handle);
                let alive_alpha = env.transient_buffer_typed(
                    rdg,
                    engine_render_core::buf::NIAGARA_ALIVE_ALPHA,
                    u64::from(GPU_VFX_MAX_PARTICLES),
                )?;
                let alive_alpha_unsorted = env.transient_buffer_typed(
                    rdg,
                    engine_render_core::buf::NIAGARA_ALIVE_ALPHA_UNSORTED,
                    u64::from(GPU_VFX_MAX_PARTICLES),
                )?;
                let alpha_buckets = env.transient_buffer_typed(
                    rdg,
                    engine_render_core::buf::NIAGARA_ALPHA_BUCKETS,
                    256 * 2,
                )?;
                let alive_add = env.transient_buffer_typed(
                    rdg,
                    engine_render_core::buf::NIAGARA_ALIVE_ADD,
                    u64::from(GPU_VFX_MAX_PARTICLES),
                )?;
                let a_id = alive_alpha.id;
                let au_id = alive_alpha_unsorted.id;
                let b_id = alpha_buckets.id;
                let add_id = alive_add.id;
                let em_id = rdg.track_buffer(emitters_handle);
                let sp_id = rdg.track_buffer(spawns_handle);

                let pc = NiagaraSimPush {
                    particles_bda: state.particles_buf.device_address,
                    state_bda: state.state_buf.device_address,
                    emitter_table_bda: state.emitter_table_buf.device_address,
                    frame_emitters_bda: emitters_bda,
                    spawns_bda,
                    alive_in_bda: alive_in_buf.device_address,
                    alive_out_bda: alive_out_buf.device_address,
                    alive_alpha_bda: alive_alpha.address,
                    alive_add_bda: alive_add.address,
                    alive_alpha_unsorted_bda: alive_alpha_unsorted.address,
                    alpha_buckets_bda: alpha_buckets.address,
                    cam_shift: cam_shift.to_array(),
                    dt: vfx.dt.clamp(0.0, 0.05),
                    time_s: vfx.time_s,
                    spawn_count: spawn_count as u32,
                    emitter_count: emitter_count as u32,
                    pad0: 0,
                };

                if reset {
                    rdg.add_system(
                        "NiagaraResetPool",
                        RdgQueue::AsyncCompute,
                        vec![],
                        vec![
                            (p_id, RdgBufferUsage::ComputeStorageWrite),
                            (et_id, RdgBufferUsage::ComputeStorageWrite),
                            (s_id, RdgBufferUsage::ComputeStorageWrite),
                        ],
                        GpuCommand::compute(
                            pipes.niagara_reset,
                            &pc,
                            [GPU_VFX_MAX_PARTICLES.div_ceil(64), 1, 1],
                        ),
                        false,
                    );
                }

                rdg.add_system(
                    "NiagaraClearIndirect",
                    RdgQueue::AsyncCompute,
                    vec![],
                    vec![
                        (em_id, RdgBufferUsage::ComputeStorageRead),
                        (et_id, RdgBufferUsage::ComputeStorageReadWrite),
                        (s_id, RdgBufferUsage::ComputeStorageReadWrite),
                        (b_id, RdgBufferUsage::ComputeStorageWrite),
                    ],
                    GpuCommand::compute(pipes.niagara_clear_indirect, &pc, [1, 1, 1]),
                    false,
                );

                if spawn_count > 0 {
                    rdg.add_system(
                        "NiagaraSpawn",
                        RdgQueue::AsyncCompute,
                        vec![],
                        vec![
                            (et_id, RdgBufferUsage::ComputeStorageRead),
                            (sp_id, RdgBufferUsage::ComputeStorageRead),
                            (p_id, RdgBufferUsage::ComputeStorageReadWrite),
                            (ain_id, RdgBufferUsage::ComputeStorageReadWrite),
                            (s_id, RdgBufferUsage::ComputeStorageReadWrite),
                        ],
                        GpuCommand::compute(pipes.niagara_spawn, &pc, [spawn_count as u32, 1, 1]),
                        false,
                    );
                }

                rdg.add_system(
                    "NiagaraFinalizeSimArgs",
                    RdgQueue::AsyncCompute,
                    vec![],
                    vec![(s_id, RdgBufferUsage::ComputeStorageReadWrite)],
                    GpuCommand::compute(pipes.niagara_finalize_sim_args, &pc, [1, 1, 1]),
                    false,
                );

                rdg.add_system(
                    "NiagaraSimulate",
                    RdgQueue::AsyncCompute,
                    vec![],
                    vec![
                        (et_id, RdgBufferUsage::ComputeStorageRead),
                        (ain_id, RdgBufferUsage::ComputeStorageRead),
                        (aout_id, RdgBufferUsage::ComputeStorageWrite),
                        (p_id, RdgBufferUsage::ComputeStorageReadWrite),
                        (s_id, RdgBufferUsage::ComputeStorageReadWrite),
                        (b_id, RdgBufferUsage::ComputeStorageReadWrite),
                        (au_id, RdgBufferUsage::ComputeStorageWrite),
                        (add_id, RdgBufferUsage::ComputeStorageWrite),
                    ],
                    DispatchSize::Indirect {
                        args_buffer: s_id,
                        args_offset: 64,
                    }
                    .command(pipes.niagara_simulate, &pc, false),
                    false,
                );

                rdg.add_system(
                    "NiagaraAlphaPrefix",
                    RdgQueue::AsyncCompute,
                    vec![],
                    vec![
                        (s_id, RdgBufferUsage::ComputeStorageReadWrite),
                        (b_id, RdgBufferUsage::ComputeStorageReadWrite),
                    ],
                    GpuCommand::compute(pipes.niagara_alpha_prefix, &pc, [1, 1, 1]),
                    false,
                );

                rdg.add_system(
                    "NiagaraAlphaScatter",
                    RdgQueue::AsyncCompute,
                    vec![],
                    vec![
                        (s_id, RdgBufferUsage::ComputeStorageRead),
                        (au_id, RdgBufferUsage::ComputeStorageRead),
                        (b_id, RdgBufferUsage::ComputeStorageReadWrite),
                        (a_id, RdgBufferUsage::ComputeStorageWrite),
                    ],
                    DispatchSize::Indirect {
                        args_buffer: s_id,
                        args_offset: 48,
                    }
                    .command(pipes.niagara_alpha_scatter, &pc, false),
                    false,
                );

                rdg.mark_external_buffer_output(p_id);
                rdg.mark_external_buffer_output(et_id);
                rdg.mark_external_buffer_output(s_id);
                rdg.mark_external_buffer_output(aout_id);

                bb.insert_custom(NiagaraFrameInfo {
                    ribbon_add_count,
                    ribbon_alpha_count,
                    time_s: vfx.time_s,
                    ribbons_handle,
                    ribbons_bda,
                    alive_alpha,
                    alive_add,
                });
            }
            Self::Render => {
                let Some(&info) = bb.get_custom::<NiagaraFrameInfo>() else {
                    return Ok(());
                };
                let t = &env.gpu_scene.viewport.targets;
                let hdr = bb.hdr_color;
                let extent = Extent2D {
                    width: t.width,
                    height: t.height,
                };
                let cam_bda = env.frame_buffers().camera_buf.device_address;
                let vis64_bda = t.vis64_buf.device_address;

                let rec = env.begin_color_secondary(
                    0,
                    &[Format::R16G16B16A16Sfloat],
                    Format::Undefined,
                    extent,
                )?;

                let total_ribbons = info.ribbon_add_count + info.ribbon_alpha_count;
                // 1. Alpha-blended sprites (soft volumetric dust/smoke clouds)
                let pc_alpha = NiagaraRenderPush {
                    camera_bda: cam_bda,
                    vis64_bda,
                    particles_bda: state.particles_buf.device_address,
                    emitter_table_bda: state.emitter_table_buf.device_address,
                    alive_indices_bda: info.alive_alpha.address,
                    ribbons_bda: info.ribbons_bda,
                    time_s: info.time_s,
                    ribbon_count: total_ribbons,
                };
                rec.bind_graphics_pipeline(pipes.niagara_sprite_alpha);
                rec.push_constants(&pc_alpha);
                rec.draw_indirect(state.state_buf.handle, 16, 1, 16);

                // 2. Additive HDR sprites (sparks, shockwaves, arcane sigils, slash waves, flares)
                let pc_add = NiagaraRenderPush {
                    alive_indices_bda: info.alive_add.address,
                    ..pc_alpha
                };
                rec.bind_graphics_pipeline(pipes.niagara_sprite_additive);
                rec.push_constants(&pc_add);
                rec.draw_indirect(state.state_buf.handle, 32, 1, 16);

                // 3. Premultiplied-alpha smoke ribbons (`VFX_RIBBON_SMOKE`)
                if info.ribbon_alpha_count > 0 {
                    rec.bind_graphics_pipeline(pipes.niagara_ribbon_alpha);
                    rec.push_constants(&pc_add);
                    rec.draw(6, info.ribbon_alpha_count, 0, info.ribbon_add_count);
                }

                // 4. Additive HDR ribbons (Catmull-Rom blade slash arcs & jagged lightning bolts)
                if info.ribbon_add_count > 0 {
                    rec.bind_graphics_pipeline(pipes.niagara_ribbon_additive);
                    rec.push_constants(&pc_add);
                    rec.draw(6, info.ribbon_add_count, 0, 0);
                }

                let secondary_cmd = rec.finish()?;

                let rendering = DynamicRenderingPassDesc {
                    render_area: Rect2D {
                        offset: Offset2D { x: 0, y: 0 },
                        extent,
                    },
                    color_attachments: vec![DynamicAttachmentDesc {
                        view: rdg.image_info(hdr).view,
                        layout: ImageLayout::ColorAttachmentOptimal,
                        load_op: LoadOp::Load,
                        store_op: StoreOp::Store,
                        clear_value: ClearValue::color_f32([0.0; 4]),
                    }],
                    depth_attachment: None,
                };

                let mut buffers = vec![
                    (
                        rdg.track_buffer(t.vis64_buf.handle),
                        RdgBufferUsage::GraphicsStorageRead,
                    ),
                    (
                        rdg.track_buffer(state.particles_buf.handle),
                        RdgBufferUsage::GraphicsStorageRead,
                    ),
                    (
                        rdg.track_buffer(state.emitter_table_buf.handle),
                        RdgBufferUsage::GraphicsStorageRead,
                    ),
                    (info.alive_alpha.id, RdgBufferUsage::GraphicsStorageRead),
                    (info.alive_add.id, RdgBufferUsage::GraphicsStorageRead),
                    (
                        rdg.track_buffer(state.state_buf.handle),
                        RdgBufferUsage::IndirectArgsRead,
                    ),
                ];
                if total_ribbons > 0 {
                    buffers.push((
                        rdg.track_buffer(info.ribbons_handle),
                        RdgBufferUsage::GraphicsStorageRead,
                    ));
                }

                rdg.add_system(
                    "NiagaraRenderHDR",
                    RdgQueue::Graphics,
                    vec![RdgImageAccess::all(hdr, RdgUsage::ColorAttachmentWrite)],
                    buffers,
                    GpuCommand::GraphicsSecondary {
                        rendering,
                        secondary_cmds: vec![secondary_cmd],
                    },
                    false,
                );
            }
        }
        Ok(())
    }
}
