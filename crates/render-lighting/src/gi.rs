//! Directional screen gather. Placement, visibility, filtering and
//! integration are independent graph nodes and have separate timings.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::dispatch::dispatch_groups;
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
    sky: u32,
    motion: u32,
    phase: u32,
}
engine_render_core::assert_push_abi!(GiPush =>
    crate::pipelines::shaders::GI_PLACE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_MARK_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_SPAWN_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_BRDF_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_SCHEDULE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_SCATTER_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_FILTER_INTEGRATE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_FILTER_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_RESOLVE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_FIXED_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_SHADE_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_FIXED_SHADE_RT_COMP_PUSH_BYTES,
);
const RAYS: u32 = PROBE_TRACE_SIDE * PROBE_TRACE_SIDE;
const _: () = assert!(PROBE_SPACING == 16 && RAYS == 64);

/// Optional distribution column. Other seed providers may omit it. Each
/// entry contains three-band diffuse moments for one receiver footprint.
#[derive(Clone, Copy)]
pub(crate) struct ScreenBrdf(pub(crate) ComputeBuffer);

impl engine_render_core::BlackboardSlot for ScreenBrdf {
    type Product = engine_render_core::prod::GiSeeds;
    type Value = Self;
}

#[derive(Clone, Copy)]
struct GiResources {
    seeds: ScreenProbeSeeds,
    brdf: ComputeBuffer,
    atlas: PixelHistory,
    filtered: ComputeBuffer,
    pixels: PixelHistory,
    scratch: ComputeBuffer,
    work: ComputeBuffer,
    bounces: ComputeBuffer,
    shade_jobs: ComputeBuffer,
    rays: ComputeBuffer,
}

impl engine_render_core::BlackboardSlot for GiResources {
    type Product = engine_render_core::prod::GiResources;
    type Value = Self;
}

#[derive(Clone, Copy)]
pub(crate) enum Gi12 {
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
    Resolve,
}

pub(crate) fn diffuse_guide(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    buffers: &mut Vec<(engine_render_core::RdgBufferId, Buffer)>,
) -> Result<u64> {
    if !env.has_demand::<engine_render_core::demand::DiffuseHitGuideDemand>() {
        return Ok(0);
    }
    let t = &env.gpu_scene.viewport.targets;
    let guide = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::DIFFUSE_HIT_GUIDE,
        u64::from(t.width) * u64::from(t.height),
    )?;
    buffers.push((guide.id, Buffer::ComputeStorageWrite));
    bb.insert_slot::<engine_render_core::DiffuseSignal>(engine_render_core::DiffuseSignal(guide));
    Ok(guide.address)
}

fn prepare(env: &RenderContext, rdg: &mut GpuSystemGraph, bb: &mut RenderBlackboard) -> Result<()> {
    let t = &env.gpu_scene.viewport.targets;
    let tiles = t.width.div_ceil(PROBE_SPACING) * t.height.div_ceil(PROBE_SPACING);
    let count = tiles + tiles / 2;
    anyhow::ensure!(
        count <= 1 << 23,
        "screen probe index exceeds packed ray format"
    );
    let slots = u64::from(count);
    // One contiguous span per tile and a single adaptive allocation head.
    let directory = u64::from(tiles) * 8 + 4;
    let samples = env.transient_buffer_bytes(
        rdg,
        engine_render_core::buf::GI_PROBES,
        slots * lighting_stride::PROBE + directory,
    )?;
    let brdf = env.transient_buffer_typed(rdg, engine_render_core::buf::GI_BRDF, slots)?;
    let bytes = 16 + slots * lighting_stride::DIRECTION_TILE;
    // The filtered directional atlas guides the next distribution.
    // Only the pixel history accumulates lighting across frames.
    let atlas = env.compute_history_bytes(
        rdg,
        engine_render_core::HistorySignal::Indirect,
        engine_render_core::buf::GI_ATLAS,
        bytes,
    )?;
    let filtered = env.transient_buffer_bytes(rdg, engine_render_core::buf::GI_FILTERED, bytes)?;
    let pixels = env.pixel_history_typed(
        rdg,
        engine_render_core::HistorySignal::Indirect,
        engine_render_core::buf::GI_PIXELS,
    )?;
    // Eight adaptive candidates per tile retire before directional filtering.
    let scratch = env.transient_buffer_bytes(rdg, engine_render_core::buf::GI_SCRATCH, bytes)?;
    let jobs = slots * u64::from(RAYS);
    let work =
        env.transient_queue_bytes(rdg, engine_render_core::buf::GI_RAY_QUEUE, 16 + jobs * 4)?;
    // Only a cache miss with a diffuse receiver can enqueue a second
    // ray. The worst case is one 24-byte job per primary ray.
    let bounces = env.transient_queue_bytes(
        rdg,
        engine_render_core::buf::GI_BOUNCE_QUEUE,
        16 + jobs * lighting_stride::BOUNCE_JOB,
    )?;
    let shade_jobs = env.transient_queue_bytes(
        rdg,
        engine_render_core::buf::GI_SHADE_QUEUE,
        16 + jobs * lighting_stride::GI_SHADE_JOB,
    )?;
    let rays = env.transient_buffer_typed(rdg, engine_render_core::buf::GI_RAY_LIGHTS, jobs)?;
    bb.insert_slot::<GiResources>(GiResources {
        seeds: ScreenProbeSeeds { samples, count },
        brdf,
        atlas,
        filtered,
        pixels,
        scratch,
        work,
        bounces,
        shade_jobs,
        rays,
    });
    Ok(())
}

impl GiResources {
    fn base_push(
        &self,
        env: &RenderContext,
        rdg: &GpuSystemGraph,
        bb: &RenderBlackboard,
    ) -> GiPush {
        let scene = &env.gpu_scene;
        let fb = env.frame_buffers();
        let t = &scene.viewport.targets;
        let far = bb.slot::<DirectionalCache>().map(|f| f.0);
        let cache = bb.slot::<LightingCacheFrame>().map(|f| f.cache);
        GiPush {
            camera: fb.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            tlas: scene.world.rays.surface(),
            probes: self.seeds.samples.address,
            scratch: self.scratch.address,
            work: self.work.address,
            ray_lights: self.rays.address,
            cache: cache.map_or(0, |b| b.address),
            directional: far.map_or(0, |b| b.address),
            bindings: scene.world.rays.bindings,
            history_src: 0,
            history_dst: 0,
            exitance: 0,
            indirect: rdg.image_info(bb.raw_indirect).storage_slot,
            gbuf: bb.gbuffer_slots(rdg),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            noise: scene.shared.lighting_luts.blue_noise,
            sky: u32::MAX,
            phase: 0,
        }
    }
}

fn record_trace(
    is_bounce: bool,
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    res: GiResources,
    mut pc: GiPush,
) -> Result<()> {
    use Buffer::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Both, ComputeStorageWrite as Write,
    };
    let scene = &env.gpu_scene;
    let fb = env.frame_buffers();
    let t = &scene.viewport.targets;
    let pipes = crate::pipelines::Gi12Pipelines::get(env)?;
    let ray_query = pc.tlas != 0;
    let mut images = vec![
        Image::all(bb.motion_vectors, Usage::ShaderSampledRead),
        Image::all(bb.gbuf_normal, Usage::ShaderSampledRead),
        Image::all(bb.gbuf_albedo, Usage::ShaderSampledRead),
    ];
    let mut buffers = vec![
        (rdg.track_buffer(fb.camera_buf.handle), Read),
        (rdg.track_buffer(t.vis64_buf.handle), Read),
        (rdg.track_buffer(t.surface_buf.handle), Read),
        (
            rdg.track_buffer(fb.feedback_buf.handle),
            Buffer::ComputeAtomicOverlap,
        ),
    ];
    if ray_query {
        env.secondary_reads(rdg, &mut buffers);
    } else {
        buffers.extend([
            (
                rdg.track_buffer(scene.world.material_table_buf.handle),
                Read,
            ),
            (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
            (rdg.track_buffer(fb.world_light_grid.handle), Read),
        ]);
    }
    if !is_bounce && env.config.options.rays.screen_first(ray_query) {
        buffers.push((rdg.track_buffer(t.hiz_pyramid_buf.handle), Read));
    }
    if !is_bounce && let Some(far) = bb.slot::<DirectionalCache>() {
        buffers.push((far.0.id, Read));
    }
    pc.scratch = res.bounces.address;
    pc.phase = u32::from(is_bounce);
    env.read_clouds(bb, &mut images);
    pc.exitance = bb.read_exitance(&mut buffers)?;
    if let Some(cache) = bb.slot::<LightingCacheFrame>() {
        buffers.push((cache.cache.id, Read));
    }
    if is_bounce && ray_query {
        let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
        pc.sky = rdg.image_info(sky.prefilter).sampled_slot;
        images.push(Image::all(sky.prefilter, Usage::ShaderSampledRead));
    }
    let (label, queue) = if is_bounce {
        buffers.extend([
            (res.bounces.id, Read),
            (res.work.id, Read),
            (res.rays.id, Both),
        ]);
        ("GiTraceBounces", res.bounces.id)
    } else {
        buffers.extend([
            (res.seeds.samples.id, Read),
            (res.work.id, Read),
            (res.rays.id, Write),
            (res.bounces.id, Both),
        ]);
        ("Gi12TraceProbes", res.work.id)
    };
    if !ray_query {
        rdg.add_system(
            label,
            RdgQueue::Graphics,
            images,
            buffers,
            DispatchSize::indirect(queue).command(pipes.gi_trace, &pc, false),
            false,
        );
        return Ok(());
    }
    // Wavefront split: Stage A traces + decodes + WorldCache + enqueues bounces
    // (0 nested shadowRay VGPRs); Stage B shades only the ~31% uncached diffuse hits.
    pc.history_dst = res.shade_jobs.address;
    env.reset_indirect_queues(
        rdg,
        if is_bounce {
            "ResetGiBounceShade"
        } else {
            "ResetGiPrimaryShade"
        },
        RdgQueue::Graphics,
        &[res.shade_jobs],
    )?;
    buffers.push((res.shade_jobs.id, Both));
    let (trace_pipe, shade_pipe) = if scene.world.rays.fixed_opaque_surfaces() {
        (pipes.gi_fixed_rt, pipes.gi_fixed_shade_rt)
    } else {
        (pipes.gi_rt, pipes.gi_shade_rt)
    };
    rdg.add_system(
        label,
        RdgQueue::Graphics,
        images,
        buffers,
        DispatchSize::indirect(queue).command(trace_pipe, &pc, true),
        false,
    );

    let mut shade_imgs = Vec::new();
    env.read_clouds(bb, &mut shade_imgs);
    let mut shade_bufs = vec![
        (rdg.track_buffer(fb.camera_buf.handle), Read),
        (rdg.track_buffer(fb.atmosphere_buf.handle), Read),
        crate::sky_sh_read(env, rdg, bb)?,
        (res.shade_jobs.id, Read),
        (res.rays.id, Both),
        (
            rdg.track_buffer(fb.feedback_buf.handle),
            Buffer::ComputeAtomicOverlap,
        ),
    ];
    env.secondary_reads(rdg, &mut shade_bufs);
    let shade_name = if is_bounce {
        "GiBounceShadeHits"
    } else {
        "Gi12ShadeHits"
    };
    rdg.add_system(
        shade_name,
        RdgQueue::Graphics,
        shade_imgs,
        shade_bufs,
        DispatchSize::indirect(res.shade_jobs.id).command(shade_pipe, &pc, true),
        false,
    );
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
                Self::ProjectBrdf | Self::Schedule | Self::Trace | Self::Bounce | Self::Resolve
            ) {
                r.occluder_revisions();
            }
        }
    }
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.indirect == IndirectMode::Gi12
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
        let res = *bb.require_slot::<GiResources>()?;
        let mut pc = res.base_push(env, rdg, bb);
        if matches!(self, Trace | Bounce) {
            return record_trace(matches!(self, Bounce), env, rdg, bb, res, pc);
        }
        let GiResources {
            seeds,
            brdf,
            atlas,
            filtered,
            pixels,
            scratch,
            work,
            bounces,
            rays,
            ..
        } = res;
        let ScreenProbeSeeds {
            samples: probes,
            count,
        } = seeds;
        let scene = &env.gpu_scene;
        let fb = env.frame_buffers();
        let t = &scene.viewport.targets;
        let pipes = crate::pipelines::Gi12Pipelines::get(env)?;
        let mut images = Vec::new();
        let mut buffers = vec![(rdg.track_buffer(fb.camera_buf.handle), Read)];
        if matches!(self, Place | Mark | ProjectBrdf | Resolve) {
            if !matches!(self, Place | Mark) {
                images.push(Image::all(bb.motion_vectors, Usage::ShaderSampledRead));
            }
            images.extend([
                Image::all(bb.gbuf_normal, Usage::ShaderSampledRead),
                Image::all(bb.gbuf_albedo, Usage::ShaderSampledRead),
            ]);
            buffers.extend([
                (rdg.track_buffer(t.vis64_buf.handle), Read),
                (rdg.track_buffer(t.surface_buf.handle), Read),
                (
                    rdg.track_buffer(scene.world.material_table_buf.handle),
                    Read,
                ),
            ]);
        }
        if matches!(self, Mark | Spawn | Schedule | Scatter | Resolve) {
            buffers.extend([
                (
                    rdg.track_buffer(fb.feedback_buf.handle),
                    Buffer::ComputeAtomicOverlap,
                ),
                (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
            ]);
            if matches!(self, Schedule | Resolve) {
                buffers.push((rdg.track_buffer(fb.world_light_grid.handle), Read));
            }
        }

        let (name, pipeline, size) = match self {
            Prepare | Trace | Bounce => unreachable!(),
            Place => {
                pc.scratch = bounces.address;
                buffers.extend([(probes.id, Write), (work.id, Write), (bounces.id, Write)]);
                let tiles = [
                    t.width.div_ceil(PROBE_SPACING * 8),
                    t.height.div_ceil(PROBE_SPACING * 8),
                    1,
                ];
                ("GiPlaceUniform", pipes.gi_place, Groups(tiles))
            }
            Mark | Spawn => {
                // Mark and spawn process eight uniform tiles per 64-lane group.
                let tile_count = t.width.div_ceil(PROBE_SPACING) * t.height.div_ceil(PROBE_SPACING);
                let adaptive = dispatch_groups(tile_count.div_ceil(8));
                if matches!(self, Mark) {
                    buffers.extend([(probes.id, Read), (scratch.id, Write)]);
                    ("GiMarkAdaptive", pipes.gi_mark, Groups(adaptive))
                } else {
                    buffers.extend([(scratch.id, Read), (probes.id, Both)]);
                    ("GiSpawnAdaptive", pipes.gi_spawn, Groups(adaptive))
                }
            }
            ProjectBrdf => {
                pc.ray_lights = brdf.address;
                buffers.extend([(probes.id, Both), (brdf.id, Write)]);
                if let Some(old) = pixels.previous {
                    pc.history_src = old.address;
                    buffers.push((old.id, Read));
                    buffers.push((rdg.track_buffer(fb.world_light_grid.handle), Read));
                }
                bb.insert_slot::<ScreenProbeSeeds>(seeds);
                bb.insert_slot::<ScreenBrdf>(ScreenBrdf(brdf));
                (
                    "GiProjectBrdf",
                    pipes.gi_brdf,
                    Groups(dispatch_groups(count)),
                )
            }
            Schedule => {
                pc.ray_lights = brdf.address;
                images.push(Image::all(bb.motion_vectors, Usage::ShaderSampledRead));
                buffers.extend([(brdf.id, Read), (probes.id, Both), (work.id, Both)]);
                if let Some(far) = bb.slot::<DirectionalCache>() {
                    buffers.push((far.0.id, Read));
                }
                if let Some(prev) = atlas.previous {
                    pc.history_src = prev.address;
                    buffers.push((prev.id, Read));
                }
                (
                    "GiScheduleRays",
                    pipes.gi_schedule,
                    Groups(dispatch_groups(count)),
                )
            }
            Scatter => {
                pc.history_dst = filtered.address;
                // The scatter shader needs only the preceding exposure for
                // its radiance cap. Persistent samples stay scene-linear.
                pc.scratch = env.read_exposure(rdg, &mut buffers)?;
                buffers.extend([
                    (probes.id, Read),
                    (work.id, Read),
                    (rays.id, Read),
                    (filtered.id, Write),
                ]);
                (
                    "GiScatterDirections",
                    pipes.gi_scatter,
                    Groups(dispatch_groups(count)),
                )
            }
            Filter1 | Filter2 => {
                let (name, phase, src, out) = match self {
                    Filter1 => ("Gi12Filter1", 1, filtered, scratch),
                    _ => ("Gi12Filter2", 2, scratch, filtered),
                };
                pc.history_src = src.address;
                pc.history_dst = out.address;
                pc.phase = phase;
                buffers.extend([(probes.id, Read), (src.id, Read), (out.id, Write)]);
                (name, pipes.gi_filter, Groups(dispatch_groups(count)))
            }
            Filter3 => {
                // Fused Filter3 + SH integration in registers (zero 6 MB `directions` round-trip).
                let directions = atlas.current;
                rdg.mark_external_buffer_output(directions.id);
                pc.history_src = filtered.address;
                pc.history_dst = directions.address;
                pc.phase = 3;
                buffers.extend([
                    (probes.id, Both),
                    (filtered.id, Read),
                    (directions.id, Write),
                    (scratch.id, Write),
                ]);
                (
                    "Gi12Filter3",
                    pipes.gi_filter_integrate,
                    Groups(dispatch_groups(count)),
                )
            }
            Resolve => {
                if let Some(cache) = bb.slot::<LightingCacheFrame>().map(|f| f.cache) {
                    // Only a WorldCache populated by hardware rays can include sky misses.
                    if pc.tlas != 0 {
                        buffers.push(crate::sky_sh_read(env, rdg, bb)?);
                    }
                    buffers.push((cache.id, Read));
                }
                buffers.extend([(probes.id, Read), (scratch.id, Read)]);
                pc.ray_lights = diffuse_guide(env, rdg, bb, &mut buffers)?;
                pixels.declare(rdg, &mut buffers);
                pc.history_src = pixels.previous_address();
                pc.history_dst = pixels.current.address;
                images.push(Image::all(bb.raw_indirect, Usage::ComputeStorageReadWrite));
                (
                    "Gi12Resolve",
                    pipes.gi_resolve,
                    Groups([t.width.div_ceil(8), t.height.div_ceil(8), 1]),
                )
            }
        };
        let cmd = size.command(pipeline, &pc, false);
        let queue = if matches!(self, Schedule | Resolve) {
            RdgQueue::Graphics
        } else {
            RdgQueue::AsyncCompute
        };
        rdg.add_system(name, queue, images, buffers, cmd, false);
        Ok(())
    }
}
