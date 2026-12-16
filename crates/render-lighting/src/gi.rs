//! Adaptive diffuse probes and screen-space reconstruction. World-space
//! observations are resolved by the independently scheduled cache provider.
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer, DenoiseMode, GpuCommand, GpuSystemGraph, IndirectMode, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage as Usage, RenderBlackboard, RenderContext,
    RenderSystem,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GiPush {
    camera: u64,
    vis: u64,
    tlas: u64,
    probes: u64,
    scratch: u64,
    cache: u64,
    claims: u64,
    candidates: u64,
    lights: u64,
    prev_pixels: u64,
    pixels: u64,
    bindings: u64,
    direct: u32,
    indirect: u32,
    normal: u32,
    albedo: u32,
    _pad: u32,
    history: u32,
    motion: u32,
    step_size: u32,
}
const _: () = assert!(std::mem::size_of::<GiPush>() == 128);

/// Frame-local slots and addresses. A custom probe filter can reuse these
/// without looking up a name or re-importing the same physical allocation.
#[derive(Clone, Copy)]
pub struct GiResources {
    pub probes: ComputeBuffer,
    pub filter: Option<(ComputeBuffer, ComputeBuffer, ComputeBuffer)>,
    push: GiPush,
}

#[derive(Clone, Copy)]
pub enum Gi12 {
    Prepare,
    Trace,
    Filter1,
    Filter2,
    Resolve,
}

fn prepare(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
) -> anyhow::Result<()> {
    let cache = bb.get_custom::<engine_render_core::LightingCacheFrame>();
    let t = &env.gpu_scene.targets;
    let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
    let (x, y) = (t.width.div_ceil(8), t.height.div_ceil(8));
    let probe_bytes = u64::from(x) * u64::from(y) * 2 * 48;
    let probes = env.compute_buffer(rdg, "GiProbes", probe_bytes)?;
    let filter = if env.config.options.denoise != DenoiseMode::Off {
        let history = env.pixel_history(rdg, ["GiPixelsA", "GiPixelsB"], 16)?;
        Some((
            env.compute_buffer(rdg, "GiScratch", probe_bytes)?,
            history.previous,
            history.current,
        ))
    } else {
        None
    };
    let (normal, albedo) = (bb.gbuf_normal, bb.gbuf_albedo);
    let (dir, ind) = (bb.raw_direct, bb.raw_indirect);
    let motion = bb.motion_vectors;
    let pc = GiPush {
        camera: fb.camera_buf.device_address,
        vis: t.vis64_buf.device_address,
        tlas: env.gpu_scene.rays.surface(),
        bindings: env.gpu_scene.rays.bindings,
        probes: probes.address,
        scratch: 0,
        prev_pixels: filter.map_or(0, |(_, prev, _)| prev.address),
        pixels: filter.map_or(0, |(_, _, dst)| dst.address),
        cache: cache.map_or(0, |c| c.previous.address),
        claims: cache.map_or(0, |c| c.claims.address),
        candidates: cache.map_or(0, |c| c.candidates.address),
        lights: fb.lights_buf.device_address,
        direct: rdg.image_info(dir).sampled_slot,
        indirect: rdg.image_info(ind).storage_slot,
        normal: rdg.image_info(normal).sampled_slot,
        albedo: rdg.image_info(albedo).sampled_slot,
        _pad: 0,
        // 0 bypasses filtering, 1 initializes history, 2 permits reprojection.
        history: filter.map_or(0, |(_, prev, _)| 1 + u32::from(!prev.fresh)),
        motion: rdg.image_info(motion).sampled_slot,
        step_size: 0,
    };
    bb.insert_custom(GiResources {
        probes,
        filter,
        push: pc,
    });
    Ok(())
}

impl RenderSystem for Gi12 {
    fn uses_surface_queries(
        &self,
        options: &engine_render_core::RenderOptions,
        _scene: &engine_render_core::GpuSceneCache,
    ) -> bool {
        matches!(self, Self::Trace) && options.indirect == IndirectMode::Gi12
    }
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.indirect == IndirectMode::Gi12
            && (!matches!(self, Self::Filter1 | Self::Filter2)
                || env.config.options.denoise != DenoiseMode::Off)
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> anyhow::Result<()> {
        use Gi12::*;
        use anyhow::Context;
        if matches!(self, Prepare) {
            return prepare(env, rdg, bb);
        }
        let &GiResources {
            probes,
            filter,
            push: pc,
        } = bb
            .get_custom::<GiResources>()
            .context("missing GiResources from GiPrepare")?;
        let t = &env.gpu_scene.targets;
        let (x, y) = (t.width.div_ceil(8), t.height.div_ceil(8));
        let groups = [x.div_ceil(8), y.div_ceil(8), 1];
        let pipes = &env.gpu_scene.pipelines;
        let surface = || {
            vec![
                Image::all(bb.motion_vectors, Usage::ShaderSampledRead),
                Image::all(bb.gbuf_normal, Usage::ShaderSampledRead),
                Image::all(bb.gbuf_albedo, Usage::ShaderSampledRead),
            ]
        };
        match self {
            Prepare => unreachable!(),
            Trace => {
                let vis = rdg.track_buffer(t.vis64_buf.handle);
                let dir = bb.raw_direct;
                let mut trace = surface();
                env.read_clouds(bb, &mut trace);
                trace.push(Image::all(dir, Usage::ShaderSampledRead));
                let mut buffers = vec![
                    (vis, Buffer::ComputeStorageRead),
                    (
                        rdg.track_buffer(env.gpu_scene.sky_sh_buf.handle),
                        Buffer::ComputeStorageRead,
                    ),
                    (probes.id, Buffer::ComputeStorageWrite),
                ];
                buffers.push((
                    rdg.track_buffer(t.surface_buf.handle),
                    Buffer::ComputeStorageRead,
                ));
                if let Some((_, prev, _)) = filter
                    && pc.history == 2
                {
                    buffers.push((prev.id, Buffer::ComputeStorageRead));
                }
                let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
                if let Some(cache) = bb.get_custom::<engine_render_core::LightingCacheFrame>() {
                    buffers.extend([
                        (cache.previous.id, Buffer::ComputeStorageRead),
                        (cache.claims.id, Buffer::ComputeStorageReadWrite),
                        (cache.candidates.id, Buffer::ComputeStorageWrite),
                    ]);
                    if pc.tlas == 0 {
                        for buffer in [&fb.world_lights, &fb.world_light_grid] {
                            buffers.push((
                                rdg.track_buffer(buffer.handle),
                                Buffer::ComputeStorageRead,
                            ));
                        }
                    }
                }
                buffers.push((
                    rdg.track_buffer(fb.feedback_buf.handle),
                    Buffer::ComputeStorageReadWrite,
                ));
                if pc.tlas == 0 {
                    buffers.push((
                        rdg.track_buffer(fb.vis_frame_buf.handle),
                        Buffer::ComputeStorageRead,
                    ));
                    buffers.push((
                        rdg.track_buffer(env.gpu_scene.material_table_buf.handle),
                        Buffer::ComputeStorageRead,
                    ));
                }
                if pc.tlas != 0 {
                    env.gpu_scene
                        .secondary_reads(rdg, env.frame_slot, &mut buffers);
                }
                rdg.add_system(
                    "Gi12TraceProbes",
                    RdgQueue::Graphics,
                    trace,
                    buffers,
                    if pc.tlas != 0 {
                        GpuCommand::RayQuery {
                            pipeline: pipes.gi_rt,
                            push_constants: bytemuck::bytes_of(&pc).to_vec(),
                            groups,
                        }
                    } else {
                        GpuCommand::Compute {
                            pipeline: pipes.gi_trace,
                            push_constants: bytemuck::bytes_of(&pc).to_vec(),
                            groups,
                        }
                    },
                    false,
                );
            }
            Filter1 | Filter2 => {
                let (scratch, _, _) = filter.context("filter buffers missing")?;
                let (name, step_size, src, out) = if matches!(self, Filter1) {
                    ("Gi12Filter1", 1, probes, scratch)
                } else {
                    ("Gi12Filter2", 2, scratch, probes)
                };
                let pass = GiPush {
                    probes: src.address,
                    scratch: out.address,
                    step_size,
                    ..pc
                };
                rdg.add_system(
                    name,
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (src.id, Buffer::ComputeStorageRead),
                        (out.id, Buffer::ComputeStorageWrite),
                    ],
                    GpuCommand::Compute {
                        pipeline: pipes.gi_filter,
                        push_constants: bytemuck::bytes_of(&pass).to_vec(),
                        groups: [groups[0], groups[1], 2],
                    },
                    false,
                );
            }
            Resolve => {
                let vis = rdg.track_buffer(t.vis64_buf.handle);
                let ind = bb.raw_indirect;
                let mut inputs = vec![
                    (
                        rdg.track_buffer(
                            env.gpu_scene.frame_bufs[env.frame_slot]
                                .world_light_grid
                                .handle,
                        ),
                        Buffer::ComputeStorageRead,
                    ),
                    (vis, Buffer::ComputeStorageRead),
                    (
                        rdg.track_buffer(t.surface_buf.handle),
                        Buffer::ComputeStorageRead,
                    ),
                    (
                        rdg.track_buffer(env.gpu_scene.material_table_buf.handle),
                        Buffer::ComputeStorageRead,
                    ),
                    (probes.id, Buffer::ComputeStorageRead),
                ];
                if let Some((_, prev, dst)) = filter {
                    if pc.history == 2 {
                        inputs.push((prev.id, Buffer::ComputeStorageRead));
                    }
                    inputs.push((dst.id, Buffer::ComputeStorageWrite));
                    rdg.mark_external_buffer_output(dst.id);
                }
                let mut resolve = surface();
                resolve.push(Image::all(ind, Usage::ComputeStorageReadWrite));
                rdg.add_system(
                    "Gi12Resolve",
                    RdgQueue::Graphics,
                    resolve,
                    inputs,
                    GpuCommand::Compute {
                        pipeline: pipes.gi_resolve,
                        push_constants: bytemuck::bytes_of(&pc).to_vec(),
                        groups: [x, y, 1],
                    },
                    false,
                );
            }
        }
        Ok(())
    }
}
