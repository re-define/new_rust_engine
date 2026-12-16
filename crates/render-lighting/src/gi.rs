//! Diffuse multi-bounce lighting. Each level has its own half of a hash table.
//! Only the retired previous table is sampled, so collisions cannot tear RGB.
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
    previous: u64,
    current: u64,
    lights: u64,
    prev_pixels: u64,
    pixels: u64,
    bindings: u64,
    direct: u32,
    indirect: u32,
    normal: u32,
    albedo: u32,
    cells: u32,
    history: u32,
    motion: u32,
    step_size: u32,
}
const _: () = assert!(std::mem::size_of::<GiPush>() == 120);

/// Frame-local slots and addresses. A custom probe filter can reuse these
/// without looking up a name or re-importing the same physical allocation.
#[derive(Clone, Copy)]
pub struct GiResources {
    pub probes: ComputeBuffer,
    pub filter: Option<(ComputeBuffer, ComputeBuffer, ComputeBuffer)>,
    pub previous: ComputeBuffer,
    pub current: ComputeBuffer,
    push: GiPush,
}

#[derive(Clone, Copy)]
pub enum Gi12 {
    Prepare,
    Clear,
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
    // The low 16 bits of the key are implicit in the bucket. Two packed
    // reservoirs in each bucket carry independent samples and 16-bit tags.
    const CELLS: u32 = 1 << 17;
    const _: () = assert!(CELLS.is_power_of_two() && CELLS >= (1 << 16));
    let t = &env.gpu_scene.targets;
    let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
    let (x, y) = (t.width.div_ceil(8), t.height.div_ceil(8));
    let names = ["GiHashA", "GiHashB"];
    let ping = env.snapshot.time.frame_id as usize & 1;
    let probe_bytes = u64::from(x) * u64::from(y) * 48;
    let probes = env.compute_buffer(rdg, "GiProbes", probe_bytes)?;
    let filter = if env.config.denoise_mode != DenoiseMode::Off {
        let pixels = ["GiPixelsA", "GiPixelsB"];
        let size = u64::from(t.width) * u64::from(t.height) * 16;
        Some((
            env.compute_buffer(rdg, "GiScratch", probe_bytes)?,
            env.compute_buffer(rdg, pixels[ping ^ 1], size)?,
            env.compute_buffer(rdg, pixels[ping], size)?,
        ))
    } else {
        None
    };
    // A uint4 after both levels records the frame, jitter and trace mode.
    let bytes = u64::from(CELLS) * 2 * 16 + 16;
    let previous = env.compute_buffer(rdg, names[ping ^ 1], bytes)?;
    let current = env.compute_buffer(rdg, names[ping], bytes)?;
    if previous.fresh {
        previous.clear(rdg, "GiInitHistory");
    }
    let (normal, albedo) = (bb.gbuf_normal, bb.gbuf_albedo);
    let (dir, ind) = (bb.raw_direct, bb.raw_indirect);
    let motion = bb.motion_vectors;
    let pc = GiPush {
        camera: fb.camera_buf.device_address,
        vis: t.vis64_buf.device_address,
        tlas: env.gpu_scene.rays.tlas,
        bindings: env.gpu_scene.rays.bindings,
        probes: probes.address,
        scratch: 0,
        prev_pixels: filter.map_or(0, |(_, prev, _)| prev.address),
        pixels: filter.map_or(0, |(_, _, dst)| dst.address),
        previous: previous.address,
        current: current.address,
        lights: fb.lights_buf.device_address,
        direct: rdg.image_info(dir).sampled_slot,
        indirect: rdg.image_info(ind).storage_slot,
        normal: rdg.image_info(normal).sampled_slot,
        albedo: rdg.image_info(albedo).sampled_slot,
        cells: CELLS,
        // 0 bypasses filtering, 1 initializes history, 2 permits reprojection.
        history: filter.map_or(0, |(_, prev, _)| {
            1 + u32::from(!previous.fresh && !prev.fresh)
        }),
        motion: rdg.image_info(motion).sampled_slot,
        step_size: 0,
    };
    bb.insert_custom(GiResources {
        probes,
        filter,
        previous,
        current,
        push: pc,
    });
    Ok(())
}

impl RenderSystem for Gi12 {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.indirect == IndirectMode::Gi12
            && (!matches!(self, Self::Filter1 | Self::Filter2)
                || env.config.denoise_mode != DenoiseMode::Off)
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
            previous,
            current,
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
            Clear => current.clear(rdg, "GiClearHash"),
            Trace => {
                let vis = rdg.track_buffer(t.vis64_buf.handle);
                let dir = bb.raw_direct;
                let mut trace = surface();
                trace.push(Image::all(dir, Usage::ShaderSampledRead));
                let mut buffers = vec![
                    (vis, Buffer::ComputeStorageRead),
                    (previous.id, Buffer::ComputeStorageRead),
                    (current.id, Buffer::ComputeStorageReadWrite),
                    (probes.id, Buffer::ComputeStorageWrite),
                ];
                buffers.push((
                    rdg.track_buffer(t.surface_buf.handle),
                    Buffer::ComputeStorageRead,
                ));
                if pc.tlas == 0 {
                    buffers.push((
                        rdg.track_buffer(env.gpu_scene.material_table_buf.handle),
                        Buffer::ComputeStorageRead,
                    ));
                }
                if pc.tlas != 0 {
                    let scene = &env.gpu_scene;
                    scene.rays.surface_reads(rdg, &mut buffers);
                    scene.material_reads(rdg, &mut buffers);
                    buffers.push((
                        rdg.track_buffer(scene.frame_bufs[env.frame_slot].world_surface_buf.handle),
                        Buffer::ComputeStorageRead,
                    ));
                    buffers.push((
                        rdg.track_buffer(scene.frame_bufs[env.frame_slot].vis_frame_buf.handle),
                        Buffer::ComputeStorageRead,
                    ));
                    buffers.push((
                        rdg.track_buffer(scene.frame_bufs[env.frame_slot].lights_buf.handle),
                        Buffer::ComputeStorageRead,
                    ));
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
                rdg.mark_external_buffer_output(current.id);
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
                        groups,
                    },
                    false,
                );
            }
            Resolve => {
                let vis = rdg.track_buffer(t.vis64_buf.handle);
                let ind = bb.raw_indirect;
                let mut inputs = vec![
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
                    inputs.push((previous.id, Buffer::ComputeStorageRead));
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
