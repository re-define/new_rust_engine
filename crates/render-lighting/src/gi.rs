//! Directional screen gather. Placement, visibility, filtering and
//! integration are independent graph nodes and have separate timings.
mod resample;
pub use resample::{ProbeRayPhases, ProbeRayQueue, ResampleProbeRays};

use crate::dispatch::dispatch_groups;
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DirectionalCache, DispatchSize,
    DispatchSize::Groups,
    GpuSystemGraph, IndirectMode, LightingCacheFrame, PixelHistory, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage as Usage, RenderBlackboard, RenderContext,
    RenderRequests, RenderSystem, ScreenProbeSeeds,
    layout::draw_flags::{PROBE_SPACING, PROBE_TRACE_SIDE},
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
    exitance: u64,
    indirect: u32,
    gbuf: u32,
    noise: u32,
    history: u32,
    motion: u32,
    phase: u32,
}
const _: () = assert!(size_of::<GiPush>() == 128);
const RAYS: u32 = PROBE_TRACE_SIDE * PROBE_TRACE_SIDE;
const _: () = assert!(PROBE_SPACING == 16 && RAYS == 64);

#[derive(Clone, Copy)]
struct Filter {
    filtered: ComputeBuffer,
    pixels: PixelHistory,
}

/// Optional distribution column. Other seed providers may omit it. Each
/// entry contains three-band diffuse moments for one receiver footprint.
#[derive(Clone, Copy)]
pub struct ScreenBrdf(pub ComputeBuffer);

#[derive(Clone, Copy)]
struct GiResources {
    seeds: ScreenProbeSeeds,
    brdf: ComputeBuffer,
    directions: ComputeBuffer,
    previous: Option<ComputeBuffer>,
    filter: Option<Filter>,
    scratch: ComputeBuffer,
    work: ComputeBuffer,
    bounces: ComputeBuffer,
    rays: ComputeBuffer,
}

#[derive(Clone, Copy)]
pub enum Gi12 {
    Prepare,
    Place,
    Mark,
    Spawn,
    ProjectBrdf,
    Schedule,
    Trace,
    Bounce,
    Scatter,
    Filter1,
    Filter2,
    Filter3,
    Integrate,
    Resolve,
}

pub(crate) fn diffuse_guide(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    buffers: &mut Vec<(engine_render_core::RdgBufferId, Buffer)>,
) -> Result<u64> {
    if !env.lighting.diffuse_hit_guide {
        return Ok(0);
    }
    let t = &env.gpu_scene.targets;
    let guide = env.compute_buffer(
        rdg,
        "DiffuseHitGuide",
        u64::from(t.width) * u64::from(t.height) * 4,
    )?;
    buffers.push((guide.id, Buffer::ComputeStorageWrite));
    bb.insert_custom(engine_render_core::DiffuseSignal(guide));
    Ok(guide.address)
}

fn prepare(env: &RenderContext, rdg: &mut GpuSystemGraph, bb: &mut RenderBlackboard) -> Result<()> {
    let t = &env.gpu_scene.targets;
    let tiles = t.width.div_ceil(PROBE_SPACING) * t.height.div_ceil(PROBE_SPACING);
    let count = tiles + tiles.div_ceil(2);
    anyhow::ensure!(
        count <= 1 << 23,
        "screen probe index exceeds packed ray format"
    );
    let slots = u64::from(count);
    // Two optional indices per tile. Reprojection reads the previous
    // directory, never the newly ranked assignment of that pool.
    let directory = u64::from(tiles) * 8;
    let samples =
        env.compute_buffer(rdg, "GiProbes", slots * lighting_stride::PROBE + directory)?;
    let brdf = env.compute_buffer(rdg, "GiBrdf", slots * lighting_stride::PROBE_SH)?;
    let bytes = 16 + slots * lighting_stride::DIRECTION_TILE + directory;
    // Reprojecting a proposal requires a direction atlas, but should not
    // implicitly enable temporal accumulation or allocate pixel histories.
    let (directions, previous) =
        if env.config.integrate_probes() || env.config.options.restir.indirect {
            let atlas = env.compute_history(
                rdg,
                engine_render_core::HistorySignal::Indirect,
                ["GiAtlasA", "GiAtlasB"],
                bytes,
            )?;
            (atlas.current, atlas.previous)
        } else {
            (env.compute_buffer(rdg, "GiAtlasA", bytes)?, None)
        };
    let filter = if env.config.integrate_probes() {
        Some(Filter {
            filtered: env.compute_buffer(rdg, "GiFiltered", bytes)?,
            pixels: env.pixel_history(
                rdg,
                engine_render_core::HistorySignal::Indirect,
                ["GiPixelsA", "GiPixelsB"],
                16,
            )?,
        })
    } else {
        None
    };
    // Candidate storage retires before filtering. At most the bottom-right
    // 8x8 block can have odd area, including partially populated viewports.
    let scratch = env.compute_buffer(rdg, "GiScratch", bytes)?;
    let jobs = slots * u64::from(RAYS);
    let work = env.compute_queue(rdg, "GiRayQueue", 16 + jobs * 4)?;
    // Only a cache miss with a diffuse receiver can enqueue a second
    // ray. The worst case is one 24-byte job per primary ray.
    let bounces = env.compute_queue(
        rdg,
        "GiBounceQueue",
        16 + jobs * lighting_stride::BOUNCE_JOB,
    )?;
    let rays = env.compute_buffer(rdg, "GiRayLights", jobs * 8)?;
    bb.insert_custom(GiResources {
        seeds: ScreenProbeSeeds { samples, count },
        brdf,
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
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        if r.config.options.indirect == IndirectMode::Gi12 {
            if matches!(self, Self::Trace | Self::Bounce) {
                r.surface_queries();
                r.diffuse_exitance();
            }
            if matches!(self, Self::Trace | Self::Schedule | Self::Resolve) {
                r.lighting_cache(r.config.options.radiance_cache);
            }
            if matches!(
                self,
                Self::Schedule | Self::Trace | Self::Bounce | Self::Scatter | Self::Resolve
            ) {
                r.occluder_revisions();
            }
        }
    }
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.indirect == IndirectMode::Gi12
            && (!matches!(self, Self::Filter1 | Self::Filter2 | Self::Filter3)
                || env.config.integrate_probes())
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
            brdf,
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
        let fb = env.frame_buffers();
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
            exitance: 0,
            indirect: rdg.image_info(bb.raw_indirect).storage_slot,
            gbuf: bb.gbuffer_slots(rdg),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            noise: scene.lighting_luts.blue_noise,
            history: match self {
                Schedule | Scatter if filter.is_some() || env.config.options.restir.indirect => {
                    1 + u32::from(previous.is_some())
                }
                Resolve => filter.map_or(0, |f| 1 + u32::from(f.pixels.previous.is_some())),
                _ => 0,
            },
            phase: 0,
        };
        let mut images = vec![];
        let mut buffers = vec![];
        let ray_query = matches!(self, Trace | Bounce) && pc.tlas != 0;
        if matches!(self, Place | Mark | ProjectBrdf | Trace | Bounce | Resolve) {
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
        if matches!(
            self,
            Mark | Spawn | Schedule | Trace | Bounce | Scatter | Resolve
        ) {
            buffers.push((rdg.track_buffer(fb.feedback_buf.handle), Both));
            if ray_query {
                env.secondary_reads(rdg, &mut buffers);
            } else {
                buffers.push((rdg.track_buffer(fb.vis_frame_buf.handle), Read));
                if !matches!(self, Mark | Spawn) {
                    buffers.push((rdg.track_buffer(fb.world_light_grid.handle), Read));
                }
            }
        }
        if matches!(self, Schedule) {
            pc.ray_lights = brdf.address;
            images.push(Image::all(bb.motion_vectors, Usage::ShaderSampledRead));
            buffers.push((brdf.id, Read));
        }
        if matches!(self, Schedule | Trace)
            && let Some(f) = far
        {
            buffers.push((f.id, Read));
        }
        if (matches!(self, Schedule) || (matches!(self, Scatter) && filter.is_some()))
            && let Some(atlas) = previous
        {
            pc.history_src = atlas.address;
            buffers.push((atlas.id, Read));
        }

        let (name, pipeline, size) = match self {
            Prepare => unreachable!(),
            Place => {
                pc.scratch = bounces.address;
                buffers.extend([(probes.id, Write), (work.id, Write), (bounces.id, Write)]);
                ("GiPlaceUniform", pipes.gi_place, Groups(tiles))
            }
            Mark => {
                buffers.extend([(probes.id, Read), (scratch.id, Write)]);
                (
                    "GiMarkAdaptive",
                    pipes.gi_mark,
                    Groups([
                        t.width.div_ceil(PROBE_SPACING * 2),
                        t.height.div_ceil(PROBE_SPACING * 2),
                        1,
                    ]),
                )
            }
            Spawn => {
                buffers.extend([(scratch.id, Read), (probes.id, Both)]);
                ("GiSpawnAdaptive", pipes.gi_spawn, Groups(tiles))
            }
            ProjectBrdf => {
                pc.ray_lights = brdf.address;
                buffers.extend([(probes.id, Read), (brdf.id, Write)]);
                bb.insert_custom(seeds);
                bb.insert_custom(ScreenBrdf(brdf));
                (
                    "GiProjectBrdf",
                    pipes.gi_brdf,
                    Groups(dispatch_groups(count)),
                )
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
                (
                    "GiScheduleRays",
                    pipes.gi_schedule,
                    Groups(dispatch_groups(count)),
                )
            }
            Trace | Bounce => {
                pc.scratch = bounces.address;
                pc.phase = u32::from(matches!(self, Bounce));
                env.read_clouds(bb, &mut images);
                pc.exitance = bb.read_exitance(&mut buffers)?;
                if let Some(c) = cache {
                    buffers.push((c.id, Read));
                }
                let (label, queue) = if matches!(self, Bounce) {
                    buffers.extend([(bounces.id, Read), (work.id, Read), (rays.id, Both)]);
                    ("GiTraceBounces", bounces.id)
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
                    ("Gi12TraceProbes", work.id)
                };
                (
                    label,
                    if ray_query {
                        pipes.gi_rt
                    } else {
                        pipes.gi_trace
                    },
                    DispatchSize::indirect(queue),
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
                if pc.history != 0 {
                    rdg.mark_external_buffer_output(directions.id);
                }
                (
                    "GiScatterDirections",
                    pipes.gi_scatter,
                    Groups(dispatch_groups(count)),
                )
            }
            Filter1 | Filter2 | Filter3 => {
                // Preserve the pre-spatial atlas for next frame. Integration
                // reclaims scratch only after the last direction read.
                let final_atlas = filter
                    .context("direction filter requires allocated history")?
                    .filtered;
                let (name, phase, src, out) = match self {
                    Filter1 => ("Gi12Filter1", 1, directions, final_atlas),
                    Filter2 => ("Gi12Filter2", 2, final_atlas, scratch),
                    _ => ("Gi12Filter3", 3, scratch, final_atlas),
                };
                pc.history_src = src.address;
                pc.history_dst = out.address;
                pc.phase = phase;
                buffers.extend([(probes.id, Read), (src.id, Read), (out.id, Write)]);
                (name, pipes.gi_filter, Groups(dispatch_groups(count)))
            }
            Integrate => {
                let atlas = filter.map_or(directions, |f| f.filtered);
                pc.history_src = atlas.address;
                buffers.extend([(probes.id, Both), (atlas.id, Read), (scratch.id, Write)]);
                (
                    "GiIntegrate",
                    pipes.gi_integrate,
                    Groups(dispatch_groups(count)),
                )
            }
            Resolve => {
                if let Some(c) = cache {
                    buffers.push((c.id, Read));
                }
                buffers.extend([(probes.id, Read), (scratch.id, Read)]);
                pc.ray_lights = diffuse_guide(env, rdg, bb, &mut buffers)?;
                if let Some(f) = filter {
                    f.pixels.declare(rdg, &mut buffers);
                    pc.history_src = f.pixels.previous_address();
                    pc.history_dst = f.pixels.current.address;
                }
                images.push(Image::all(bb.raw_indirect, Usage::ComputeStorageReadWrite));
                (
                    "Gi12Resolve",
                    pipes.gi_resolve,
                    Groups([t.width.div_ceil(8), t.height.div_ceil(8), 1]),
                )
            }
        };
        let cmd = size.command(pipeline, &pc, ray_query);
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        Ok(())
    }
}
