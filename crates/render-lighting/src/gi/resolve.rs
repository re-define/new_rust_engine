//! Gi12 post-trace directional scatter, 3-pass spatial/SH filter, and screen resolve.
use super::{GiPush, GiResources, diffuse_guide};
use anyhow::Result;
use engine_render_core::dispatch::dispatch_groups;
use engine_render_core::{
    DispatchSize::Groups, GpuSystemGraph, LightingCacheFrame, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage as Usage, RenderBlackboard, RenderContext,
    ScreenProbeSeeds,
};

#[derive(Clone, Copy)]
pub(super) enum ResolveStage {
    Scatter,
    Filter1,
    Filter2,
    Filter3,
    Resolve,
}

pub(super) fn record_resolve(
    stage: ResolveStage,
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    res: GiResources,
    mut pc: GiPush,
) -> Result<()> {
    use Buffer::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Both, ComputeStorageWrite as Write,
    };
    use ResolveStage::*;
    let GiResources {
        seeds: ScreenProbeSeeds {
            samples: probes,
            count,
        },
        atlas,
        filtered,
        pixels,
        scratch,
        work,
        rays,
        ..
    } = res;
    let scene = &env.gpu_scene;
    let fb = env.frame_buffers();
    let t = &scene.viewport.targets;
    let pipes = crate::pipelines::Gi12Pipelines::get(env)?;
    let mut images = Vec::new();
    let mut buffers = vec![(rdg.track_buffer(fb.camera_buf.handle), Read)];

    let (name, pipeline, size, queue) = match stage {
        Scatter => {
            pc.history_dst = filtered.address;
            // The scatter shader needs only the preceding exposure for
            // its radiance cap. Persistent samples stay scene-linear.
            pc.scratch = env.read_exposure(rdg, &mut buffers)?;
            buffers.extend([
                (
                    rdg.track_buffer(fb.feedback_buf.handle),
                    Buffer::ComputeAtomicOverlap,
                ),
                (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
                (probes.id, Read),
                (work.id, Read),
                (rays.id, Read),
                (filtered.id, Write),
            ]);
            (
                "GiScatterDirections",
                pipes.gi_scatter,
                Groups(dispatch_groups(count)),
                RdgQueue::AsyncCompute,
            )
        }
        Filter1 | Filter2 => {
            let (name, phase, src, out) = match stage {
                Filter1 => ("Gi12Filter1", 1, filtered, scratch),
                _ => ("Gi12Filter2", 2, scratch, filtered),
            };
            pc.history_src = src.address;
            pc.history_dst = out.address;
            pc.phase = phase;
            buffers.extend([(probes.id, Read), (src.id, Read), (out.id, Write)]);
            (
                name,
                pipes.gi_filter,
                Groups(dispatch_groups(count)),
                RdgQueue::AsyncCompute,
            )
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
                RdgQueue::AsyncCompute,
            )
        }
        Resolve => {
            images.extend([
                Image::all(bb.motion_vectors, Usage::ShaderSampledRead),
                Image::all(bb.gbuf_normal, Usage::ShaderSampledRead),
                Image::all(bb.gbuf_albedo, Usage::ShaderSampledRead),
                Image::all(bb.raw_indirect, Usage::ComputeStorageReadWrite),
            ]);
            buffers.extend([
                (rdg.track_buffer(t.vis64_buf.handle), Read),
                (rdg.track_buffer(t.surface_buf.handle), Read),
                (
                    rdg.track_buffer(scene.world.material_table_buf.handle),
                    Read,
                ),
                (
                    rdg.track_buffer(fb.feedback_buf.handle),
                    Buffer::ComputeAtomicOverlap,
                ),
                (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
                (rdg.track_buffer(fb.world_light_grid.handle), Read),
            ]);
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
            (
                "Gi12Resolve",
                pipes.gi_resolve,
                Groups([t.width.div_ceil(8), t.height.div_ceil(8), 1]),
                RdgQueue::Graphics,
            )
        }
    };
    let cmd = size.command(pipeline, &pc, false);
    rdg.add_system(name, queue, images, buffers, cmd, false);
    Ok(())
}
