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
    work: u64,
    ray_lights: u64,
    directional: u64,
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
    requests: ComputeBuffer,
    work: ComputeBuffer,
    rays: ComputeBuffer,
    push: GiPush,
}

/// Placement-to-cache interface. Each 48-byte Probe starts with position
/// and normal/depth. A non-positive depth is a missing seed. Providers can
/// replace placement without exposing any denoiser or queue internals.
#[derive(Clone, Copy)]
pub struct ScreenProbeSeeds {
    pub samples: ComputeBuffer,
    pub count: u32,
}

pub(crate) fn probe_dispatch(count: u32) -> [u32; 3] {
    use engine_render_core::layout::draw_flags::PROBE_ROW_GROUPS;
    let groups = count.div_ceil(64);
    [
        groups.min(PROBE_ROW_GROUPS),
        groups.div_ceil(PROBE_ROW_GROUPS).max(1),
        1,
    ]
}

#[derive(Clone, Copy)]
pub enum Gi12 {
    Prepare,
    Place,
    Mark,
    Spawn,
    Schedule,
    Trace,
    Integrate,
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
    let requests = match filter {
        Some((scratch, _, _)) => scratch,
        None => env.compute_buffer(rdg, "GiCandidates", probe_bytes / 2)?,
    };
    // Split tiles emit 3+2 samples, unsplit tiles emit at most four.
    let jobs = u64::from(x) * u64::from(y) * 5;
    let work = env.compute_queue(rdg, "GiRayQueue", 16 + 4 * jobs)?;
    let rays = env.compute_buffer(rdg, "GiRayLights", (4 * jobs).max(16))?;
    let (normal, albedo) = (bb.gbuf_normal, bb.gbuf_albedo);
    let (dir, ind) = (bb.raw_direct, bb.raw_indirect);
    let motion = bb.motion_vectors;
    let pc = GiPush {
        camera: fb.camera_buf.device_address,
        vis: t.vis64_buf.device_address,
        tlas: env.gpu_scene.rays.surface(),
        bindings: env.gpu_scene.rays.bindings,
        probes: probes.address,
        scratch: requests.address,
        work: work.address,
        ray_lights: rays.address,
        directional: 0,
        prev_pixels: filter.map_or(0, |(_, prev, _)| prev.address),
        pixels: filter.map_or(0, |(_, _, dst)| dst.address),
        cache: cache.map_or(0, |c| c.cache.address),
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
        requests,
        work,
        rays,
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
            requests,
            work,
            rays,
            push: prepared,
        } = bb
            .get_custom::<GiResources>()
            .context("missing GiResources from GiPrepare")?;
        let far = bb
            .get_custom::<engine_render_core::DirectionalCache>()
            .map(|f| f.0);
        let pc = GiPush {
            directional: far.map_or(0, |b| b.address),
            ..prepared
        };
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
            Place | Mark | Spawn | Schedule | Trace | Integrate => {
                use Buffer::{
                    ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
                    ComputeStorageWrite as Write,
                };
                let scene = &env.gpu_scene;
                let fb = &scene.frame_bufs[env.frame_slot];
                let probe_groups = probe_dispatch(x * y * 2);
                let mut images = vec![];
                let mut buffers = vec![];
                if matches!(self, Place | Mark | Trace) {
                    images = surface();
                    buffers.push((rdg.track_buffer(t.vis64_buf.handle), Read));
                    buffers.push((rdg.track_buffer(t.surface_buf.handle), Read));
                    if !matches!(self, Trace) || pc.tlas == 0 {
                        buffers.push((rdg.track_buffer(scene.material_table_buf.handle), Read));
                    }
                }
                if matches!(self, Schedule | Trace) {
                    if let Some(b) = far {
                        buffers.push((b.id, Read));
                    }
                    buffers.push((rdg.track_buffer(fb.feedback_buf.handle), Both));
                    if matches!(self, Trace) && pc.tlas != 0 {
                        scene.secondary_reads(rdg, env.frame_slot, &mut buffers);
                    } else {
                        buffers.push((rdg.track_buffer(fb.vis_frame_buf.handle), Read));
                        buffers.push((rdg.track_buffer(fb.world_light_grid.handle), Read));
                    }
                    if let Some(cache) = bb.get_custom::<engine_render_core::LightingCacheFrame>() {
                        buffers.push((cache.cache.id, Read));
                    }
                }
                let (name, pipeline, dispatch) = match self {
                    Place => {
                        buffers.extend([(probes.id, Write), (work.id, Write)]);
                        ("GiPlaceUniform", pipes.gi_place, groups)
                    }
                    Mark => {
                        buffers.push((rdg.track_buffer(fb.feedback_buf.handle), Both));
                        buffers.push((rdg.track_buffer(fb.vis_frame_buf.handle), Read));
                        buffers.extend([(probes.id, Read), (requests.id, Write)]);
                        ("GiMarkAdaptive", pipes.gi_mark, groups)
                    }
                    Spawn => {
                        bb.insert_custom(ScreenProbeSeeds {
                            samples: probes,
                            count: x * y * 2,
                        });
                        buffers.extend([(requests.id, Read), (probes.id, Both)]);
                        ("GiSpawnAdaptive", pipes.gi_spawn, groups)
                    }
                    Schedule => {
                        images.push(Image::all(bb.motion_vectors, Usage::ShaderSampledRead));
                        buffers.extend([(probes.id, Both), (work.id, Both)]);
                        if let Some((_, prev, _)) = filter
                            && pc.history == 2
                        {
                            buffers.push((prev.id, Read));
                        }
                        ("GiScheduleRays", pipes.gi_schedule, probe_groups)
                    }
                    Trace => {
                        env.read_clouds(bb, &mut images);
                        images.push(Image::all(bb.raw_direct, Usage::ShaderSampledRead));
                        buffers.extend([(probes.id, Read), (work.id, Read), (rays.id, Write)]);
                        (
                            "Gi12TraceProbes",
                            if pc.tlas != 0 {
                                pipes.gi_rt
                            } else {
                                pipes.gi_trace
                            },
                            [0; 3],
                        )
                    }
                    Integrate => {
                        buffers.extend([(probes.id, Both), (rays.id, Read)]);
                        ("GiIntegrate", pipes.gi_integrate, probe_groups)
                    }
                    _ => unreachable!(),
                };
                let push_constants = bytemuck::bytes_of(&pc).to_vec();
                let cmd = match (self, pc.tlas != 0) {
                    (Trace, true) => GpuCommand::RayQueryIndirect {
                        pipeline,
                        push_constants,
                        args_buffer: work.id,
                        args_offset: 0,
                    },
                    (Trace, false) => GpuCommand::ComputeIndirect {
                        pipeline,
                        push_constants,
                        args_buffer: work.id,
                        args_offset: 0,
                    },
                    _ => GpuCommand::Compute {
                        pipeline,
                        push_constants,
                        groups: dispatch,
                    },
                };
                rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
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
                let f = &env.gpu_scene.frame_bufs[env.frame_slot];
                inputs.push((
                    rdg.track_buffer(f.feedback_buf.handle),
                    Buffer::ComputeStorageReadWrite,
                ));
                inputs.push((
                    rdg.track_buffer(f.vis_frame_buf.handle),
                    Buffer::ComputeStorageRead,
                ));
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

#[cfg(test)]
mod tests {
    use super::probe_dispatch;
    use engine_render_core::layout::draw_flags::PROBE_ROW_GROUPS;

    #[test]
    fn probe_dispatch_spills_at_the_vulkan_row_limit() {
        let row = PROBE_ROW_GROUPS;
        assert_eq!(probe_dispatch(0), [0, 1, 1]);
        assert_eq!(probe_dispatch(65), [2, 1, 1]);
        assert_eq!(probe_dispatch(row * 64), [row, 1, 1]);
        assert_eq!(probe_dispatch(row * 64 + 1), [row, 2, 1]);
        assert_eq!(probe_dispatch(row * 128), [row, 2, 1]);
    }
}
