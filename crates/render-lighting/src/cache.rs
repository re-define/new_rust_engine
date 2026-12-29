//! Persistent surface lighting. The provider owns placement, allocation and
//! light transport. Consumers only see the resolved read-only directory.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::dispatch::{dispatch_64, dispatch_groups};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DispatchSize,
    DispatchSize::Groups,
    GpuSystemGraph, LightingCacheFrame, RdgBufferUsage as Access, RdgImageAccess as Image,
    RdgQueue, RdgUsage, RenderBlackboard, RenderContext, RenderSystem, SurfaceMode,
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
const _: () = assert!(WC_PROBE_STEPS == 4 && SLOTS < 1 << 28 && WC_BOUNCES >= 2 && WC_BOUNCES <= 8);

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
    let paths = t.width.div_ceil(WC_TILE) * t.height.div_ceil(WC_TILE);
    let cache = env.compute_buffer_bytes(rdg, engine_render_core::buf::WORLD_CACHE, CACHE_BYTES)?;
    if cache.fresh {
        cache.clear(rdg, "InitializeWorldCache");
    }
    let count = u64::from(paths * WC_BOUNCES);
    let vertices =
        env.transient_buffer_typed(rdg, engine_render_core::buf::WORLD_VERTICES, count)?;
    // Per-vertex sums, a row-to-vertex election table and its sparse inverse.
    let sums = env.transient_queue_bytes(
        rdg,
        engine_render_core::buf::WORLD_LIGHT_SUMS,
        16 + count * lighting_stride::WC_SUM + ROWS * 4 + count * 4,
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
        let Work {
            cache,
            vertices,
            sums,
            mut push,
        } = if matches!(self, Prepare) {
            prepare(env, rdg, bb)?
        } else {
            *bb.require_slot::<Work>()?
        };
        let scene = &env.gpu_scene;
        let t = &scene.viewport.targets;
        let f = env.frame_buffers();
        let p = crate::pipelines::WorldCachePipelines::get(env)?;
        let mut buffers = vec![(
            cache.id,
            if matches!(self, Propagate) {
                Read
            } else {
                Both
            },
        )];
        buffers.push((rdg.track_buffer(f.camera_buf.handle), Read));
        let mut images = Vec::new();
        let ray = matches!(self, Trace | Direct) && push.tlas != 0;
        if matches!(self, Trace) && !ray && env.config.options.rays.screen_first(false) {
            buffers.push((rdg.track_buffer(t.hiz_pyramid_buf.handle), Read));
        }
        if ray {
            env.secondary_reads(rdg, &mut buffers);
        } else if matches!(self, Retire | Trace | Propagate) {
            buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
        }
        if matches!(self, Retire | Trace | Propagate | Publish) || (matches!(self, Direct) && ray) {
            buffers.push((
                rdg.track_buffer(f.feedback_buf.handle),
                Access::ComputeAtomicOverlap,
            ));
        }
        let count = push.paths * WC_BOUNCES;
        let hits = Groups(dispatch_64(count));
        let (name, pipeline, size) = match self {
            Prepare => {
                push.exposure = env.read_exposure(rdg, &mut buffers)?;
                buffers.push((sums.id, Write));
                ("PrepareWorldCache", p.wc_begin, Groups([1; 3]))
            }
            Retire => {
                buffers.push((sums.id, Both));
                (
                    "RetireWorldCache",
                    p.wc_retire,
                    DispatchSize::indirect(sums.id),
                )
            }
            Defrag => ("DefragWorldCache", p.wc_defrag, Groups([1; 3])),
            Trace => {
                push.exitance = bb.read_exitance(&mut buffers)?;
                buffers.extend([(vertices.id, Write), (sums.id, Both)]);
                if ray {
                    let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
                    images.push(Image::all(sky.prefilter, RdgUsage::ShaderSampledRead));
                }
                for b in [&t.vis64_buf, &t.surface_buf] {
                    buffers.push((rdg.track_buffer(b.handle), Read));
                }
                if !ray {
                    buffers.push((rdg.track_buffer(f.vis_frame_buf.handle), Read));
                    buffers.push((
                        rdg.track_buffer(scene.world.material_table_buf.handle),
                        Read,
                    ));
                }
                for i in [bb.gbuf_normal, bb.gbuf_albedo, bb.motion_vectors] {
                    images.push(Image::all(i, RdgUsage::ShaderSampledRead));
                }
                (
                    "TraceWorldCache",
                    if ray { p.wc_place_rt } else { p.wc_place },
                    Groups([
                        t.width.div_ceil(8 * WC_TILE),
                        t.height.div_ceil(8 * WC_TILE),
                        1,
                    ]),
                )
            }
            Direct => {
                if ray {
                    env.read_clouds(bb, &mut images);
                    buffers.push((rdg.track_buffer(f.atmosphere_buf.handle), Read));
                    buffers.push(crate::sky_sh_read(env, rdg, bb)?);
                }
                buffers.push((vertices.id, Both));
                (
                    "DirectWorldCache",
                    if ray { p.wc_direct_rt } else { p.wc_direct },
                    hits,
                )
            }
            Propagate => {
                buffers.extend([(vertices.id, Read), (sums.id, Both)]);
                ("PropagateWorldCache", p.wc_propagate, hits)
            }
            Publish => {
                buffers.push((sums.id, Read));
                rdg.mark_external_buffer_output(cache.id);
                bb.insert_slot::<LightingCacheFrame>(LightingCacheFrame { cache });
                (
                    "PublishWorldCache",
                    p.wc_resolve,
                    Groups(dispatch_groups(count.div_ceil(128))),
                )
            }
        };
        let cmd = size.command(pipeline, &push, ray);
        let queue = if matches!(self, Prepare | Retire | Defrag | Propagate | Publish)
            || (matches!(self, Direct) && !ray)
        {
            RdgQueue::AsyncCompute
        } else {
            RdgQueue::Graphics
        };
        rdg.add_system(name, queue, images, buffers, cmd, false);
        Ok(())
    }
}
