//! Persistent surface lighting. The provider owns placement, allocation and
//! light transport. Consumers only see the resolved read-only directory.
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer, GpuCommand, GpuSystemGraph, LightingCacheFrame, RdgBufferUsage as Access,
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
const CACHE_BYTES: u64 = 32 + SLOTS * 8 + ROWS * (32 + 32 + 4);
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
    direct: u32,
    normal: u32,
    albedo: u32,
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
    let f = &scene.frame_bufs[env.frame_slot];
    // Bound update work independently of final-gather resolution.
    let (cols, rows) = (t.width.div_ceil(8), t.height.div_ceil(8));
    let phases = cols.div_ceil((16_384 / rows).max(1));
    let paths = cols.div_ceil(phases) * rows;
    let cache = env.compute_buffer(rdg, "WorldCache", CACHE_BYTES)?;
    if cache.fresh {
        cache.clear(rdg, "InitializeWorldCache");
    }
    let vertices = env.compute_buffer(rdg, "WorldVertices", u64::from(paths * WC_VERTICES) * 48)?;
    let sums = env.compute_buffer(rdg, "WorldLightSums", ROWS * 32)?;
    let push = WorldUpdate {
        camera: f.camera_buf.device_address,
        cache: cache.address,
        vertices: vertices.address,
        sums: sums.address,
        vis: t.vis64_buf.device_address,
        tlas: scene.rays.surface(),
        bindings: scene.rays.bindings,
        feedback: f.feedback_buf.device_address,
        direct: rdg.image_info(bb.raw_direct).sampled_slot,
        normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
        albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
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
    fn uses_surface_queries(
        &self,
        options: &engine_render_core::RenderOptions,
        _scene: &engine_render_core::GpuSceneCache,
    ) -> bool {
        matches!(self, Self::Trace | Self::Direct)
            && options.indirect == engine_render_core::IndirectMode::Gi12
            && options.radiance_cache != engine_render_core::RadianceMode::Off
    }

    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.uses_world_cache()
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
            push,
        } = if matches!(self, Prepare) {
            prepare(env, rdg, bb)?
        } else {
            *bb.get_custom::<Work>()
                .context("missing world cache resources")?
        };
        let scene = &env.gpu_scene;
        let t = &scene.targets;
        let f = &scene.frame_bufs[env.frame_slot];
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
            scene.secondary_reads(rdg, env.frame_slot, &mut buffers);
        } else if matches!(self, Retire | Trace | Propagate) {
            buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
        }
        if matches!(self, Retire | Trace | Publish) {
            buffers.push((rdg.track_buffer(f.feedback_buf.handle), Both));
        }
        let rows = [WC_CAPACITY.div_ceil(128), 1, 1];
        let hits = [(push.paths * WC_VERTICES).div_ceil(64), 1, 1];
        let (name, pipeline, groups) = match self {
            Prepare => ("PrepareWorldCache", p.wc_begin, [1, 1, 1]),
            Retire => {
                buffers.push((sums.id, Write));
                ("RetireWorldCache", p.wc_retire, rows)
            }
            Trace => {
                buffers.push((vertices.id, Write));
                for b in [&t.vis64_buf, &t.surface_buf] {
                    buffers.push((rdg.track_buffer(b.handle), Read));
                }
                if !ray {
                    buffers.push((rdg.track_buffer(scene.material_table_buf.handle), Read));
                }
                for i in [
                    bb.raw_direct,
                    bb.gbuf_normal,
                    bb.gbuf_albedo,
                    bb.motion_vectors,
                ] {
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
                ("PublishWorldCache", p.wc_resolve, rows)
            }
        };
        let push_constants = bytemuck::bytes_of(&push).to_vec();
        let cmd = if ray {
            GpuCommand::RayQuery {
                pipeline,
                push_constants,
                groups,
            }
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
