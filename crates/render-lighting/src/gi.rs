//! Directional screen gather. Placement, visibility, filtering and
//! integration are independent graph nodes and have separate timings.
mod resolve;
mod wavefront;

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::dispatch::dispatch_groups;
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DirectionalCache,
    DispatchSize::Groups,
    GpuSystemGraph, IndirectMode, LightingCacheFrame, PixelHistory, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage as Usage, RenderBlackboard, RenderContext,
    RenderRequests, RenderSystem, ScreenProbeSeeds,
    layout::draw_flags::{PROBE_SPACING, PROBE_TRACE_SIDE},
};
use resolve::ResolveStage;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct GiPush {
    pub(super) camera: u64,
    pub(super) vis: u64,
    pub(super) tlas: u64,
    pub(super) probes: u64,
    pub(super) scratch: u64,
    pub(super) cache: u64,
    pub(super) work: u64,
    pub(super) ray_lights: u64,
    pub(super) directional: u64,
    pub(super) history_src: u64,
    pub(super) history_dst: u64,
    pub(super) bindings: u64,
    pub(super) exitance: u64,
    pub(super) indirect: u32,
    pub(super) gbuf: u32,
    pub(super) noise: u32,
    pub(super) sky: u32,
    pub(super) motion: u32,
    pub(super) phase: u32,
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
    crate::pipelines::shaders::GI_BIN_COUNT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_BIN_PREFIX_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_BIN_SCATTER_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_EVAL_FAR_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_PRIMARY_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_PRIMARY_FIXED_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_PRIMARY_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_RESUME_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_RESUME_FIXED_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_RESUME_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_BOUNCE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_BOUNCE_FIXED_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_BOUNCE_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_DECODE_HITS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_DECODE_HITS_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_FIXED_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_SHADE_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_FIXED_SHADE_RT_COMP_PUSH_BYTES,
);
pub(super) const RAYS: u32 = PROBE_TRACE_SIDE * PROBE_TRACE_SIDE;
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
pub(super) struct GiResources {
    pub(super) seeds: ScreenProbeSeeds,
    pub(super) brdf: ComputeBuffer,
    pub(super) atlas: PixelHistory,
    pub(super) filtered: ComputeBuffer,
    pub(super) pixels: PixelHistory,
    pub(super) scratch: ComputeBuffer,
    pub(super) work: ComputeBuffer,
    pub(super) bounces: ComputeBuffer,
    pub(super) shade_jobs: ComputeBuffer,
    pub(super) rays: ComputeBuffer,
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

#[derive(Clone, Copy)]
enum PlacementStage {
    Place,
    Mark,
    Spawn,
    ProjectBrdf,
    Schedule,
}

fn record_placement(
    stage: PlacementStage,
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    res: GiResources,
    mut pc: GiPush,
) -> Result<()> {
    use Buffer::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Both, ComputeStorageWrite as Write,
    };
    use PlacementStage::*;
    let GiResources {
        seeds,
        brdf,
        atlas,
        pixels,
        scratch,
        work,
        bounces,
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
    if matches!(stage, Place | Mark | ProjectBrdf) {
        if matches!(stage, ProjectBrdf) {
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
    if matches!(stage, Mark | Spawn | Schedule) {
        buffers.extend([
            (
                rdg.track_buffer(fb.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ),
            (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
        ]);
    }
    let (name, pipeline, size, queue) = match stage {
        Place => {
            pc.scratch = bounces.address;
            buffers.extend([(probes.id, Write), (work.id, Write), (bounces.id, Write)]);
            let tiles = [
                t.width.div_ceil(PROBE_SPACING * 8),
                t.height.div_ceil(PROBE_SPACING * 8),
                1,
            ];
            (
                "GiPlaceUniform",
                pipes.gi_place,
                Groups(tiles),
                RdgQueue::AsyncCompute,
            )
        }
        Mark | Spawn => {
            // Mark and spawn process eight uniform tiles per 64-lane group.
            let tile_count = t.width.div_ceil(PROBE_SPACING) * t.height.div_ceil(PROBE_SPACING);
            let adaptive = Groups(dispatch_groups(tile_count.div_ceil(8)));
            if matches!(stage, Mark) {
                buffers.extend([(probes.id, Read), (scratch.id, Write)]);
                (
                    "GiMarkAdaptive",
                    pipes.gi_mark,
                    adaptive,
                    RdgQueue::AsyncCompute,
                )
            } else {
                buffers.extend([(scratch.id, Read), (probes.id, Both)]);
                (
                    "GiSpawnAdaptive",
                    pipes.gi_spawn,
                    adaptive,
                    RdgQueue::AsyncCompute,
                )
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
                RdgQueue::AsyncCompute,
            )
        }
        Schedule => {
            pc.ray_lights = brdf.address;
            images.push(Image::all(bb.motion_vectors, Usage::ShaderSampledRead));
            buffers.extend([
                (rdg.track_buffer(fb.world_light_grid.handle), Read),
                (brdf.id, Read),
                (probes.id, Both),
                (work.id, Both),
            ]);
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
                RdgQueue::Graphics,
            )
        }
    };
    let cmd = size.command(pipeline, &pc, false);
    rdg.add_system(name, queue, images, buffers, cmd, false);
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
        use Gi12::*;
        enum ActiveStage {
            Placement(PlacementStage),
            Trace { bounce: bool },
            Resolve(ResolveStage),
        }
        let stage = match *self {
            Prepare => return prepare(env, rdg, bb),
            Place => ActiveStage::Placement(PlacementStage::Place),
            Mark => ActiveStage::Placement(PlacementStage::Mark),
            Spawn => ActiveStage::Placement(PlacementStage::Spawn),
            ProjectBrdf => ActiveStage::Placement(PlacementStage::ProjectBrdf),
            Schedule => ActiveStage::Placement(PlacementStage::Schedule),
            Trace => ActiveStage::Trace { bounce: false },
            Bounce => ActiveStage::Trace { bounce: true },
            Scatter => ActiveStage::Resolve(ResolveStage::Scatter),
            Filter1 => ActiveStage::Resolve(ResolveStage::Filter1),
            Filter2 => ActiveStage::Resolve(ResolveStage::Filter2),
            Filter3 => ActiveStage::Resolve(ResolveStage::Filter3),
            Resolve => ActiveStage::Resolve(ResolveStage::Resolve),
        };
        let res = *bb.require_slot::<GiResources>()?;
        let pc = res.base_push(env, rdg, bb);
        match stage {
            ActiveStage::Placement(s) => record_placement(s, env, rdg, bb, res, pc),
            ActiveStage::Trace { bounce } => wavefront::record_trace(bounce, env, rdg, bb, res, pc),
            ActiveStage::Resolve(s) => resolve::record_resolve(s, env, rdg, bb, res, pc),
        }
    }
}
