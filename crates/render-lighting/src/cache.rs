//! Persistent surface lighting. The provider owns placement, allocation and
//! light transport. Consumers only see the resolved read-only directory.
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DispatchSize, GpuSystemGraph, LightingCacheFrame, RdgBufferUsage as Access,
    RdgImageAccess as Image, RdgQueue, RdgUsage, RenderBlackboard, RenderContext, RenderSystem,
    layout::draw_flags::{WC_BUCKETS, WC_CAPACITY, WC_VERTICES, WC_WAYS},
};

#[derive(Clone, Copy)]
pub enum LightingCache {
    Prepare,
    Retire,
    Trace,
    Direct,
    Propagate,
    Publish,
}

const ROWS: u64 = WC_CAPACITY as u64;
const SLOTS: u64 = (WC_BUCKETS * WC_WAYS) as u64;
// Stamp + allocator, keys + row indices, surface + radiance + free list.
const CACHE_BYTES: u64 =
    32 + SLOTS * 8 + ROWS * (lighting_stride::WC_SURFACE + lighting_stride::WC_LIGHT + 4);
const _: () = assert!(WC_BUCKETS.is_power_of_two() && WC_WAYS == 4 && SLOTS < 1 << 28);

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
    gbuf: u32,
    motion: u32,
    paths: u32,
    phases: u32,
}
const _: () = assert!(size_of::<WorldUpdate>() == 88);

#[derive(Clone, Copy)]
struct Work {
    cache: ComputeBuffer,
    vertices: ComputeBuffer,
    sums: ComputeBuffer,
    push: WorldUpdate,
}

fn prepare(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
) -> Result<Work> {
    let scene = &env.gpu_scene;
    let t = &scene.targets;
    let f = env.frame_buffers();
    // Bound update work independently of final-gather resolution.
    let (cols, rows) = (t.width.div_ceil(8), t.height.div_ceil(8));
    let phases = cols.div_ceil((16_384 / rows).max(1));
    let paths = cols.div_ceil(phases) * rows;
    let cache = env.compute_buffer(rdg, "WorldCache", CACHE_BYTES)?;
    if cache.fresh {
        cache.clear(rdg, "InitializeWorldCache");
    }
    let count = u64::from(paths * WC_VERTICES);
    let vertices = env.compute_buffer(rdg, "WorldVertices", count * lighting_stride::WC_VERTEX)?;
    // Per-vertex sums, a row-to-vertex election table and its sparse inverse.
    let sums = env.compute_buffer(
        rdg,
        "WorldLightSums",
        count * lighting_stride::WC_SUM + ROWS * 4 + count * 4,
    )?;
    let push = WorldUpdate {
        camera: f.camera_buf.device_address,
        cache: cache.address,
        vertices: vertices.address,
        sums: sums.address,
        vis: t.vis64_buf.device_address,
        tlas: scene.rays.surface(),
        bindings: scene.rays.bindings,
        feedback: f.feedback_buf.device_address,
        exitance: 0,
        gbuf: bb.gbuffer_slots(rdg),
        motion: rdg.image_info(bb.motion_vectors).sampled_slot,
        paths,
        phases,
    };
    let work = Work {
        cache,
        vertices,
        sums,
        push,
    };
    bb.insert_custom(work);
    Ok(work)
}

impl RenderSystem for LightingCache {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.lighting.world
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
            *bb.get_custom::<Work>()
                .context("missing world cache resources")?
        };
        let scene = &env.gpu_scene;
        let t = &scene.targets;
        let f = env.frame_buffers();
        let p = &scene.pipelines;
        let mut buffers = vec![(
            cache.id,
            if matches!(self, Propagate) {
                Read
            } else {
                Both
            },
        )];
        let mut images = Vec::new();
        let ray = matches!(self, Trace | Direct) && push.tlas != 0;
        if ray {
            env.secondary_reads(rdg, &mut buffers);
        } else if matches!(self, Retire | Trace | Propagate) {
            buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
        }
        if matches!(self, Retire | Trace | Publish) || (matches!(self, Direct) && ray) {
            buffers.push((rdg.track_buffer(f.feedback_buf.handle), Both));
        }
        let count = push.paths * WC_VERTICES;
        let rows = [WC_CAPACITY.max(count).div_ceil(128), 1, 1];
        let hits = [count.div_ceil(64), 1, 1];
        let (name, pipeline, groups) = match self {
            Prepare => ("PrepareWorldCache", p.wc_begin, [1, 1, 1]),
            Retire => {
                buffers.push((sums.id, Write));
                ("RetireWorldCache", p.wc_retire, rows)
            }
            Trace => {
                push.exitance = bb.read_exitance(&mut buffers)?;
                buffers.push((vertices.id, Write));
                for b in [&t.vis64_buf, &t.surface_buf] {
                    buffers.push((rdg.track_buffer(b.handle), Read));
                }
                if !ray {
                    buffers.push((rdg.track_buffer(scene.material_table_buf.handle), Read));
                }
                for i in [bb.gbuf_normal, bb.gbuf_albedo, bb.motion_vectors] {
                    images.push(Image::all(i, RdgUsage::ShaderSampledRead));
                }
                (
                    "TraceWorldCache",
                    if ray { p.wc_place_rt } else { p.wc_place },
                    [t.width.div_ceil(64 * push.phases), t.height.div_ceil(64), 1],
                )
            }
            Direct => {
                env.read_clouds(bb, &mut images);
                buffers.push((vertices.id, Both));
                (
                    "DirectWorldCache",
                    if ray { p.wc_direct_rt } else { p.wc_direct },
                    hits,
                )
            }
            Propagate => {
                env.read_clouds(bb, &mut images);
                buffers.extend([(vertices.id, Read), (sums.id, Both)]);
                ("PropagateWorldCache", p.wc_propagate, hits)
            }
            Publish => {
                buffers.push((sums.id, Read));
                rdg.mark_external_buffer_output(cache.id);
                bb.insert_custom(LightingCacheFrame { cache });
                (
                    "PublishWorldCache",
                    p.wc_resolve,
                    [count.div_ceil(128), 1, 1],
                )
            }
        };
        let cmd = DispatchSize::Groups(groups).command(pipeline, &push, ray);
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        Ok(())
    }
}
