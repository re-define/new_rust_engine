//! Persistent surface lighting. The provider owns placement, allocation and
//! light transport. Consumers only see the resolved read-only directory.
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::dispatch::{dispatch_64, dispatch_groups};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DispatchSize,
    DispatchSize::Groups,
    GpuSystemGraph, LightingCacheFrame, RdgBufferId, RdgBufferUsage as Access,
    RdgImageAccess as Image, RdgQueue, RdgUsage, RenderBlackboard, RenderContext, RenderSystem,
    SurfaceMode,
    layout::draw_flags::{
        WC_BOUNCES, WC_CAPACITY, WC_HEADER_BYTES, WC_PROBE_STEPS, WC_SLOT_BITS, WC_TILE,
    },
};

#[derive(Clone, Copy)]
pub(crate) enum LightingCache {
    Prepare,
    Retire,
    Defrag,
    Trace,
    Direct,
    Propagate,
    Publish,
}

const ROWS: u64 = WC_CAPACITY as u64;
const SLOTS: u64 = 1 << WC_SLOT_BITS;
// Stamp + allocator, keys + row indices, surface + radiance + free list.
const CACHE_BYTES: u64 = WC_HEADER_BYTES as u64
    + SLOTS * 8
    + ROWS * (lighting_stride::WC_SURFACE + lighting_stride::WC_LIGHT + 4);
const _: () = assert!(WC_PROBE_STEPS == 4 && SLOTS < 1 << 28 && WC_BOUNCES == 2);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct WorldUpdate {
    camera: u64,
    cache: u64,
    vertices: u64,
    sums: u64,
    vis: u64,
    tlas: u64,
    bindings: u64,
    feedback: u64,
    exitance: u64,
    exposure: u64,
    gbuf: u32,
    motion: u32,
    paths: u32,
    noise: u32,
    sky: u32,
    brdf: u32,
    reflections: u32,
    _pad: u32,
}
engine_render_core::assert_push_abi!(WorldUpdate =>
    crate::pipelines::shaders::WC_BEGIN_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_RETIRE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_DEFRAG_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_PROPAGATE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_RESOLVE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_PLACE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_DIRECT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_PLACE_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_FIXED_PLACE_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_NO_VM_PLACE_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::WC_DIRECT_RT_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy)]
struct Work {
    cache: ComputeBuffer,
    vertices: ComputeBuffer,
    sums: ComputeBuffer,
    push: WorldUpdate,
}

impl engine_render_core::BlackboardSlot for Work {
    type Product = engine_render_core::prod::WorldAllocator;
    type Value = Self;
}

fn prepare(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
) -> Result<Work> {
    let scene = &env.gpu_scene;
    let t = &scene.viewport.targets;
    let f = env.frame_buffers();
    // One blue-noise path per tile. A G-buffer seed is not a material
    // vertex. The final slot is reserved for a cache or sky continuation.
    let paths = t
        .width
        .div_ceil(WC_TILE)
        .checked_mul(t.height.div_ceil(WC_TILE))
        .filter(|&n| n <= u32::MAX / WC_BOUNCES)
        .with_context(|| {
            format!(
                "WorldCache vertex count exceeds u32 for {}x{}",
                t.width, t.height
            )
        })?;
    let cache = env.compute_buffer_bytes(rdg, engine_render_core::buf::WORLD_CACHE, CACHE_BYTES)?;
    if cache.fresh {
        cache.clear(rdg, "InitializeWorldCache");
    }
    let vertices = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::WORLD_VERTICES,
        u64::from(paths * WC_BOUNCES),
    )?;
    // The second vertex supplies continuation light only. Reserve one sum
    // and inverse row per path, plus one election slot per persistent row.
    let sums = env.transient_queue_bytes(
        rdg,
        engine_render_core::buf::WORLD_LIGHT_SUMS,
        16 + u64::from(paths) * (lighting_stride::WC_SUM + 4) + ROWS * 4,
    )?;
    let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
    let push = WorldUpdate {
        camera: f.camera_buf.device_address,
        cache: cache.address,
        vertices: vertices.address,
        sums: sums.address,
        vis: t.vis64_buf.device_address,
        tlas: scene.world.rays.surface(),
        bindings: scene.world.rays.bindings,
        feedback: f.feedback_buf.device_address,
        exitance: 0,
        gbuf: bb.gbuffer_slots(rdg),
        motion: rdg.image_info(bb.motion_vectors).sampled_slot,
        paths,
        exposure: 0,
        noise: scene.shared.lighting_luts.blue_noise,
        sky: rdg.image_info(sky.prefilter).sampled_slot,
        brdf: scene.shared.lighting_luts.brdf,
        reflections: u32::from(env.config.options.reflections == SurfaceMode::Hybrid),
        _pad: 0,
    };
    let work = Work {
        cache,
        vertices,
        sums,
        push,
    };
    bb.insert_slot::<Work>(work);
    Ok(work)
}

struct CachePassIo {
    images: Vec<Image>,
    buffers: Vec<(RdgBufferId, Access)>,
}

fn bind_trace(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    work: &mut Work,
    pipes: &crate::pipelines::WorldCachePipelines,
    io: &mut CachePassIo,
) -> Result<(&'static str, engine_rhi::PipelineHandle, DispatchSize)> {
    use Access::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Both, ComputeStorageWrite as Write,
    };
    let scene = &env.gpu_scene;
    let t = &scene.viewport.targets;
    let f = env.frame_buffers();
    let ray = work.push.tlas != 0;
    work.push.exitance = bb.read_exitance(&mut io.buffers)?;
    io.buffers
        .extend([(work.vertices.id, Write), (work.sums.id, Both)]);
    if ray {
        let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
        io.images
            .push(Image::all(sky.prefilter, RdgUsage::ShaderSampledRead));
    }
    for b in [&t.vis64_buf, &t.surface_buf] {
        io.buffers.push((rdg.track_buffer(b.handle), Read));
    }
    if !ray {
        io.buffers
            .push((rdg.track_buffer(f.vis_frame_buf.handle), Read));
        io.buffers.push((
            rdg.track_buffer(scene.world.material_table_buf.handle),
            Read,
        ));
    }
    io.images.extend(crate::gbuf_motion_reads(bb));
    let place_pipe = if !ray {
        pipes.wc_place
    } else if scene.world.rays.fixed_opaque_surfaces() {
        pipes.wc_fixed_place_rt
    } else if !scene.world.rays.has_interpreted_materials() {
        pipes.wc_no_vm_place_rt
    } else {
        pipes.wc_place_rt
    };
    Ok((
        "TraceWorldCache",
        place_pipe,
        Groups([
            t.width.div_ceil(8 * WC_TILE),
            t.height.div_ceil(8 * WC_TILE),
            1,
        ]),
    ))
}

impl RenderSystem for LightingCache {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.has_demand::<engine_render_core::demand::WorldRadianceCacheDemand>()
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Access::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        use LightingCache::*;
        let mut work = if matches!(self, Prepare) {
            prepare(env, rdg, bb)?
        } else {
            *bb.require_slot::<Work>()?
        };
        let t = &env.gpu_scene.viewport.targets;
        let f = env.frame_buffers();
        let p = crate::pipelines::WorldCachePipelines::get(env)?;
        let mut io = CachePassIo {
            images: Vec::new(),
            buffers: vec![
                (
                    work.cache.id,
                    if matches!(self, Propagate) {
                        Read
                    } else {
                        Both
                    },
                ),
                (rdg.track_buffer(f.camera_buf.handle), Read),
            ],
        };
        let ray = matches!(self, Trace | Direct) && work.push.tlas != 0;
        if matches!(self, Trace) && !ray && env.config.options.rays.screen_first(false) {
            io.buffers
                .push((rdg.track_buffer(t.hiz_pyramid_buf.handle), Read));
        }
        if ray {
            if matches!(self, Trace) {
                env.secondary_surface_reads(rdg, &mut io.images, &mut io.buffers);
            } else {
                env.secondary_reads(rdg, &mut io.buffers);
            }
        } else if matches!(self, Retire | Trace | Propagate) {
            io.buffers
                .push((rdg.track_buffer(f.world_light_grid.handle), Read));
        }
        if matches!(self, Retire | Trace | Propagate | Publish) || (matches!(self, Direct) && ray) {
            io.buffers.push((
                rdg.track_buffer(f.feedback_buf.handle),
                Access::ComputeAtomicOverlap,
            ));
        }
        let paths = work.push.paths;
        let (name, pipeline, size) = match self {
            Prepare => {
                work.push.exposure = env.read_exposure(rdg, &mut io.buffers)?;
                io.buffers.push((work.sums.id, Write));
                ("PrepareWorldCache", p.wc_begin, Groups([1; 3]))
            }
            Retire => {
                io.buffers.push((work.sums.id, Both));
                (
                    "RetireWorldCache",
                    p.wc_retire,
                    DispatchSize::indirect(work.sums.id),
                )
            }
            Defrag => ("DefragWorldCache", p.wc_defrag, Groups([1; 3])),
            Trace => bind_trace(env, rdg, bb, &mut work, &p, &mut io)?,
            Direct => {
                if ray {
                    env.read_clouds(bb, &mut io.images);
                    io.buffers
                        .push((rdg.track_buffer(f.atmosphere_buf.handle), Read));
                    io.buffers.push(crate::sky_sh_read(env, rdg, bb)?);
                }
                io.buffers.push((work.vertices.id, Both));
                (
                    "DirectWorldCache",
                    if ray { p.wc_direct_rt } else { p.wc_direct },
                    Groups(dispatch_64(paths * WC_BOUNCES)),
                )
            }
            Propagate => {
                // A rejected parent in historyFor increments viewFeedback(cam).
                io.buffers.extend([
                    (rdg.track_buffer(f.vis_frame_buf.handle), Read),
                    (work.vertices.id, Read),
                    (work.sums.id, Both),
                ]);
                (
                    "PropagateWorldCache",
                    p.wc_propagate,
                    Groups(dispatch_64(paths)),
                )
            }
            Publish => {
                io.buffers.push((work.sums.id, Read));
                rdg.mark_external_buffer_output(work.cache.id);
                bb.insert_slot::<LightingCacheFrame>(LightingCacheFrame { cache: work.cache });
                (
                    "PublishWorldCache",
                    p.wc_resolve,
                    Groups(dispatch_groups(paths.div_ceil(128))),
                )
            }
        };
        let cmd = size.command(pipeline, &work.push, ray);
        let queue = if matches!(self, Prepare | Retire | Defrag | Propagate | Publish)
            || (matches!(self, Direct) && !ray)
        {
            RdgQueue::AsyncCompute
        } else {
            RdgQueue::Graphics
        };
        rdg.add_system(name, queue, io.images, io.buffers, cmd, false);
        Ok(())
    }
}
