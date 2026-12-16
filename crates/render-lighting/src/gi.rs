//! Directional screen gather. Placement, visibility, filtering and
//! integration are independent graph nodes and have separate timings.
mod resample;
pub use resample::{ProbeRayPhases, ProbeRayQueue, ResampleProbeRays};

use crate::dispatch::{dispatch_64, dispatch_groups};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer, DirectionalCache, GpuCommand, GpuSystemGraph, IndirectMode, LightingCacheFrame,
    PixelHistory, RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage as Usage,
    RenderBlackboard, RenderContext, RenderSystem,
    layout::draw_flags::{PROBE_GATHER_SIDE, PROBE_SPACING, PROBE_TRACE_SIDE},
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
    history_src: u64,
    history_dst: u64,
    bindings: u64,
    direct: u32,
    indirect: u32,
    normal: u32,
    albedo: u32,
    noise: u32,
    history: u32,
    motion: u32,
    step_size: u32,
}
const _: () = assert!(size_of::<GiPush>() == 128);
const BINS: u32 = PROBE_GATHER_SIDE * PROBE_GATHER_SIDE;
const RAYS: u32 = PROBE_TRACE_SIDE * PROBE_TRACE_SIDE;
const _: () = assert!(PROBE_SPACING == 16 && RAYS == 64 && BINS == 16);

#[derive(Clone, Copy)]
struct Filter {
    filtered: ComputeBuffer,
    pixels: PixelHistory,
}

#[derive(Clone, Copy)]
struct GiResources {
    seeds: ScreenProbeSeeds,
    directions: ComputeBuffer,
    previous: Option<ComputeBuffer>,
    filter: Option<Filter>,
    scratch: ComputeBuffer,
    work: ComputeBuffer,
    bounces: ComputeBuffer,
    rays: ComputeBuffer,
}

/// The first 32 bytes of each 48-byte record are position/tag and
/// normal/depth. Nonpositive depth marks an empty slot. No queue offsets,
/// history layout or filtering decisions are exposed to cache providers.
#[derive(Clone, Copy)]
pub struct ScreenProbeSeeds {
    pub samples: ComputeBuffer,
    pub count: u32,
}

#[derive(Clone, Copy)]
pub enum Gi12 {
    Prepare,
    Place,
    Mark,
    Spawn,
    Schedule,
    Trace,
    Bounce,
    Scatter,
    Filter1,
    Filter2,
    Integrate,
    Resolve,
}

fn prepare(env: &RenderContext, rdg: &mut GpuSystemGraph, bb: &mut RenderBlackboard) -> Result<()> {
    let t = &env.gpu_scene.targets;
    let tiles = t.width.div_ceil(PROBE_SPACING) * t.height.div_ceil(PROBE_SPACING);
    let count = 2 * tiles;
    anyhow::ensure!(
        count <= 1 << 23,
        "screen probe index exceeds packed ray format"
    );
    let slots = u64::from(count);
    let samples = env.compute_buffer(rdg, "GiProbes", slots * 48)?;
    // One header, then a 16-byte surface guide and 12 bytes per bin.
    let bytes = 16 + slots * (16 + u64::from(BINS) * 12);
    // Reprojecting a proposal requires a direction atlas, but should not
    // implicitly enable temporal accumulation or allocate pixel histories.
    let (directions, previous) =
        if env.config.integrate_probes() || env.config.options.restir.indirect {
            let atlas = env.compute_history(rdg, ["GiAtlasA", "GiAtlasB"], bytes)?;
            (atlas.current, Some(atlas.previous))
        } else {
            (env.compute_buffer(rdg, "GiAtlasA", bytes)?, None)
        };
    let filter = if env.config.integrate_probes() {
        Some(Filter {
            filtered: env.compute_buffer(rdg, "GiFiltered", bytes)?,
            pixels: env.pixel_history(rdg, ["GiPixelsA", "GiPixelsB"], 16)?,
        })
    } else {
        None
    };
    // Candidate storage retires before filtering. At most the bottom-right
    // 8x8 block can have odd area, including partially populated viewports.
    let scratch = env.compute_buffer(rdg, "GiScratch", bytes)?;
    let jobs = u64::from(tiles + tiles.div_ceil(2)) * u64::from(RAYS);
    let work = env.compute_queue(rdg, "GiRayQueue", 16 + jobs * 4)?;
    // Only a cache miss with a diffuse receiver can enqueue a second
    // ray. The worst case is one 24-byte job per primary ray.
    let bounces = env.compute_queue(rdg, "GiBounceQueue", 16 + jobs * 24)?;
    let rays = env.compute_buffer(rdg, "GiRayLights", jobs * 8)?;
    bb.insert_custom(GiResources {
        seeds: ScreenProbeSeeds { samples, count },
        directions,
        previous,
        filter,
        scratch,
        work,
        bounces,
        rays,
    });
    Ok(())
}

impl RenderSystem for Gi12 {
    fn uses_surface_queries(
        &self,
        options: &engine_render_core::RenderOptions,
        _scene: &engine_render_core::GpuSceneCache,
    ) -> bool {
        matches!(self, Self::Trace | Self::Bounce) && options.indirect == IndirectMode::Gi12
    }
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.indirect == IndirectMode::Gi12
            && (!matches!(self, Self::Filter1 | Self::Filter2) || env.config.integrate_probes())
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Buffer::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        use Gi12::*;
        if matches!(self, Prepare) {
            return prepare(env, rdg, bb);
        }
        let GiResources {
            seeds,
            directions,
            previous,
            filter,
            scratch,
            work,
            bounces,
            rays,
        } = *bb
            .get_custom::<GiResources>()
            .context("missing GiResources from GiPrepare")?;
        let ScreenProbeSeeds {
            samples: probes,
            count,
        } = seeds;
        let far = bb.get_custom::<DirectionalCache>().map(|f| f.0);
        let cache = bb.get_custom::<LightingCacheFrame>().map(|f| f.cache);
        let scene = &env.gpu_scene;
        let fb = &scene.frame_bufs[env.frame_slot];
        let t = &scene.targets;
        let pipes = &scene.pipelines;
        let tiles = [
            t.width.div_ceil(PROBE_SPACING * 8),
            t.height.div_ceil(PROBE_SPACING * 8),
            1,
        ];
        let mut pc = GiPush {
            camera: fb.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            tlas: scene.rays.surface(),
            probes: probes.address,
            scratch: scratch.address,
            work: work.address,
            ray_lights: rays.address,
            cache: cache.map_or(0, |b| b.address),
            directional: far.map_or(0, |b| b.address),
            bindings: scene.rays.bindings,
            history_src: 0,
            history_dst: 0,
            direct: rdg.image_info(bb.raw_direct).sampled_slot,
            indirect: rdg.image_info(bb.raw_indirect).storage_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            noise: scene.lighting_luts.blue_noise,
            history: match self {
                Schedule | Scatter => previous.map_or(0, |p| 1 + u32::from(!p.fresh)),
                Resolve => filter.map_or(0, |f| 1 + u32::from(!f.pixels.previous.fresh)),
                _ => 0,
            },
            step_size: 0,
        };
        let mut images = vec![];
        let mut buffers = vec![];
        let ray_query = matches!(self, Trace | Bounce) && pc.tlas != 0;
        if matches!(self, Place | Mark | Schedule | Trace | Bounce | Resolve) {
            images.extend([
                Image::all(bb.motion_vectors, Usage::ShaderSampledRead),
                Image::all(bb.gbuf_normal, Usage::ShaderSampledRead),
                Image::all(bb.gbuf_albedo, Usage::ShaderSampledRead),
            ]);
            buffers.push((rdg.track_buffer(t.vis64_buf.handle), Read));
            buffers.push((rdg.track_buffer(t.surface_buf.handle), Read));
            if !ray_query {
                buffers.push((rdg.track_buffer(scene.material_table_buf.handle), Read));
            }
        }
        if matches!(self, Mark | Schedule | Trace | Bounce | Scatter | Resolve) {
            buffers.push((rdg.track_buffer(fb.feedback_buf.handle), Both));
            if ray_query {
                scene.secondary_reads(rdg, env.frame_slot, &mut buffers);
            } else {
                buffers.push((rdg.track_buffer(fb.vis_frame_buf.handle), Read));
                if !matches!(self, Mark) {
                    buffers.push((rdg.track_buffer(fb.world_light_grid.handle), Read));
                }
            }
        }
        if matches!(self, Schedule | Trace)
            && let Some(f) = far
        {
            buffers.push((f.id, Read));
        }
        if (matches!(self, Schedule) || (matches!(self, Scatter) && filter.is_some()))
            && let Some(atlas) = previous
            && !atlas.fresh
        {
            pc.history_src = atlas.address;
            buffers.push((atlas.id, Read));
        }

        let (name, pipeline, groups) = match self {
            Prepare => unreachable!(),
            Place => {
                pc.scratch = bounces.address;
                buffers.extend([(probes.id, Write), (work.id, Write), (bounces.id, Write)]);
                ("GiPlaceUniform", pipes.gi_place, tiles)
            }
            Mark => {
                buffers.extend([(probes.id, Read), (scratch.id, Write)]);
                ("GiMarkAdaptive", pipes.gi_mark, tiles)
            }
            Spawn => {
                bb.insert_custom(seeds);
                buffers.extend([(scratch.id, Read), (probes.id, Both)]);
                ("GiSpawnAdaptive", pipes.gi_spawn, tiles)
            }
            Schedule => {
                bb.insert_custom(ProbeRayQueue {
                    seeds,
                    work,
                    reprojection: scratch,
                    previous,
                    output: rays,
                });
                buffers.extend([(probes.id, Both), (work.id, Both), (scratch.id, Write)]);
                ("GiScheduleRays", pipes.gi_schedule, dispatch_groups(count))
            }
            Trace | Bounce => {
                pc.scratch = bounces.address;
                pc.step_size = u32::from(matches!(self, Bounce));
                env.read_clouds(bb, &mut images);
                images.push(Image::all(bb.raw_direct, Usage::ShaderSampledRead));
                if let Some(c) = cache {
                    buffers.push((c.id, Read));
                }
                let label = if matches!(self, Bounce) {
                    buffers.extend([(bounces.id, Read), (rays.id, Both)]);
                    "GiTraceBounces"
                } else {
                    // The optional producer publishes the actual buffer. If
                    // replaced or absent, trace the scheduled directions.
                    let mut output = Write;
                    if let Some(&ProbeRayPhases(phases)) = bb.get_custom::<ProbeRayPhases>() {
                        pc.history_src = phases.address;
                        if phases.id == rays.id {
                            output = Both;
                        } else {
                            buffers.push((phases.id, Read));
                        }
                    }
                    buffers.extend([
                        (probes.id, Read),
                        (work.id, Read),
                        (rays.id, output),
                        (bounces.id, Both),
                    ]);
                    "Gi12TraceProbes"
                };
                (
                    label,
                    if ray_query {
                        pipes.gi_rt
                    } else {
                        pipes.gi_trace
                    },
                    [0; 3],
                )
            }
            Scatter => {
                pc.history_dst = directions.address;
                buffers.extend([
                    (probes.id, Read),
                    (work.id, Read),
                    (rays.id, Read),
                    (scratch.id, Read),
                    (directions.id, Write),
                ]);
                if previous.is_some() {
                    rdg.mark_external_buffer_output(directions.id);
                }
                (
                    "GiScatterDirections",
                    pipes.gi_scatter,
                    dispatch_groups(count),
                )
            }
            Filter1 | Filter2 => {
                let f = filter.context("direction filter requires allocated history")?;
                let (name, step, src, out) = if matches!(self, Filter1) {
                    ("Gi12Filter1", 1, directions, scratch)
                } else {
                    ("Gi12Filter2", 2, scratch, f.filtered)
                };
                pc.history_src = src.address;
                pc.history_dst = out.address;
                pc.step_size = step;
                buffers.extend([(probes.id, Read), (src.id, Read), (out.id, Write)]);
                (name, pipes.gi_filter, dispatch_64(count * BINS))
            }
            Integrate => {
                let atlas = filter.map_or(directions, |f| f.filtered);
                pc.history_src = atlas.address;
                buffers.extend([(probes.id, Both), (atlas.id, Read), (scratch.id, Write)]);
                ("GiIntegrate", pipes.gi_integrate, dispatch_64(count))
            }
            Resolve => {
                if let Some(c) = cache {
                    buffers.push((c.id, Read));
                }
                buffers.extend([(probes.id, Read), (scratch.id, Read)]);
                pc.ray_lights = 0;
                if env.config.options.reconstruction.mode
                    == engine_render_core::reconstruction::ReconstructionMode::RayReconstruction
                {
                    let guide = env.compute_buffer(
                        rdg,
                        "DiffuseHitGuide",
                        u64::from(t.width) * u64::from(t.height) * 4,
                    )?;
                    pc.ray_lights = guide.address;
                    buffers.push((guide.id, Write));
                    bb.insert_custom(engine_render_core::DiffuseSignal(guide));
                }
                if let Some(f) = filter {
                    f.pixels.declare(rdg, &mut buffers);
                    pc.history_src = f.pixels.previous_address();
                    pc.history_dst = f.pixels.current.address;
                }
                images.push(Image::all(bb.raw_indirect, Usage::ComputeStorageReadWrite));
                (
                    "Gi12Resolve",
                    pipes.gi_resolve,
                    [t.width.div_ceil(8), t.height.div_ceil(8), 1],
                )
            }
        };
        let push_constants = bytemuck::bytes_of(&pc).to_vec();
        let cmd = if matches!(self, Trace | Bounce) {
            let queue = if matches!(self, Bounce) {
                bounces
            } else {
                work
            };
            crate::dispatch::indirect(queue, pipeline, push_constants, ray_query)
        } else {
            GpuCommand::Compute {
                pipeline,
                push_constants,
                groups,
            }
        };
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        Ok(())
    }
}
