//! Gi12 ray tracing: coherent spatial/octahedral ray binning + 3-stage wavefront
//! hardware tracing (Trace -> EvalFar/Resume -> DecodeHits -> ShadeHits), plus
//! screen-only and ScreenFirst hybrid fallback paths.
use super::{GiPush, GiResources, ProbeLayout, RAYS};
use crate::pipelines::Gi12Pipelines;
use anyhow::{Context, Result};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DirectionalCache, DispatchSize, DispatchSize::Groups, GpuSystemGraph,
    LightingCacheFrame, RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue,
    RdgUsage as Usage, RenderBlackboard, RenderContext,
};

struct TraceContext<'a> {
    pipes: &'a Gi12Pipelines,
    res: GiResources,
    pc: GiPush,
}

#[derive(Clone, Copy)]
struct PrimaryQueues {
    pending_hits: ComputeBuffer,
    far_miss: ComputeBuffer,
    resume: ComputeBuffer,
}

pub(super) fn enabled(env: &RenderContext) -> bool {
    env.gpu_scene.world.rays.surface() != 0 && !env.config.options.rays.screen_first(true)
}

pub(super) fn record_trace(
    is_bounce: bool,
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    res: GiResources,
    mut pc: GiPush,
) -> Result<()> {
    let pipes = Gi12Pipelines::get(env)?;
    pc.scratch = res.bounces.address;
    pc.phase = u32::from(is_bounce);
    let ctx = TraceContext {
        pipes: &pipes,
        res,
        pc,
    };
    if enabled(env) {
        ctx.record_wavefront(is_bounce, env, rdg, bb)
    } else {
        ctx.record_monolithic(is_bounce, pc.tlas != 0, env, rdg, bb)
    }
}

impl TraceContext<'_> {
    fn shade_jobs(&self) -> Result<ComputeBuffer> {
        self.res
            .shade_jobs
            .context("Gi12 hardware trace requires a hit shading queue")
    }

    /// Hardware-first path (`!screen_first`): 3-stage wavefront split + spatial/octahedral
    /// ray binning (eliminates 456 KB monolithic uber-kernel & 180-360° divergent RT warps).
    fn record_wavefront(
        &self,
        is_bounce: bool,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let jobs = u64::from(self.res.seeds.count) * u64::from(RAYS);
        let pending_hits = env.transient_queue_bytes(
            rdg,
            engine_render_core::buf::GI_PENDING_HITS,
            16 + jobs * lighting_stride::GI_PENDING_HIT,
        )?;
        if is_bounce {
            self.record_bounce_wavefront(env, rdg, bb, pending_hits)?;
        } else {
            self.record_primary_wavefront(env, rdg, bb, pending_hits)?;
        }
        self.record_shade_hits(is_bounce, env, rdg, bb)
    }

    /// Stage 0: Coherent spatial (4x4 tile) + octahedral (64 cone) counting sort.
    fn record_ray_binning(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        sorted_slots: ComputeBuffer,
    ) {
        use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
        let fb = env.frame_buffers();
        rdg.fill_buffer_range(
            "ResetGiRayBins",
            RdgQueue::Graphics,
            sorted_slots.id,
            0,
            ProbeLayout::BIN_HEADER_BYTES,
            0,
        );
        let mut bin_pc = self.pc;
        bin_pc.history_dst = sorted_slots.address;
        let bin_deps = vec![
            (rdg.track_buffer(fb.camera_buf.handle), Read),
            (self.res.seeds.samples.id, Read),
            (self.res.work.id, Read),
            (sorted_slots.id, Both),
        ];
        rdg.add_system(
            "GiBinCount",
            RdgQueue::Graphics,
            Vec::new(),
            bin_deps.clone(),
            DispatchSize::indirect(self.res.work.id).command(
                self.pipes.gi_bin_count,
                &bin_pc,
                false,
            ),
            false,
        );
        rdg.add_system(
            "GiBinPrefix",
            RdgQueue::Graphics,
            Vec::new(),
            vec![(sorted_slots.id, Both)],
            Groups([1, 1, 1]).command(self.pipes.gi_bin_prefix, &bin_pc, false),
            false,
        );
        rdg.add_system(
            "GiBinScatter",
            RdgQueue::Graphics,
            Vec::new(),
            bin_deps,
            DispatchSize::indirect(self.res.work.id).command(
                self.pipes.gi_bin_scatter,
                &bin_pc,
                false,
            ),
            false,
        );
    }

    fn record_primary_wavefront(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
        pending_hits: ComputeBuffer,
    ) -> Result<()> {
        use Buffer::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        let scene = &env.gpu_scene;
        let fb = env.frame_buffers();
        let rays = &scene.world.rays;
        let jobs = u64::from(self.res.seeds.count) * u64::from(RAYS);
        let sorted_slots = self.res.scratch;
        let far_bytes = ProbeLayout::far_queue_bytes(jobs, self.pc.directional);
        let far_miss =
            env.transient_queue_bytes(rdg, engine_render_core::buf::GI_FAR_MISS_QUEUE, far_bytes)?;
        let resume =
            env.transient_queue_bytes(rdg, engine_render_core::buf::GI_RESUME_QUEUE, far_bytes)?;
        env.reset_indirect_queues(
            rdg,
            "ResetGiPrimaryWavefront",
            RdgQueue::Graphics,
            &[pending_hits, far_miss, resume, self.shade_jobs()?],
        )?;
        self.record_ray_binning(env, rdg, sorted_slots);

        // Stage 1a: Primary RayQuery only (100% direction-coherent warps, 0 MaterialVM/WorldCache).
        let primary_pipe = rays.select_traversal_pipeline(
            self.pipes.gi_trace_primary_fixed,
            self.pipes.gi_trace_primary_no_vm,
            self.pipes.gi_trace_primary,
        );
        let mut trace_pc = self.pc;
        trace_pc.history_src = sorted_slots.address;
        trace_pc.history_dst = pending_hits.address;
        trace_pc.scratch = far_miss.address;
        let mut trace_bufs = vec![
            (rdg.track_buffer(fb.camera_buf.handle), Read),
            (self.res.seeds.samples.id, Read),
            (self.res.work.id, Read),
            (sorted_slots.id, Read),
            (self.res.rays.id, Write),
            (pending_hits.id, Both),
            (far_miss.id, Both),
            (
                rdg.track_buffer(fb.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ),
        ];
        env.secondary_reads(rdg, &mut trace_bufs);
        rdg.add_system(
            "Gi12TraceProbes",
            RdgQueue::Graphics,
            Vec::new(),
            trace_bufs,
            DispatchSize::indirect(self.res.work.id).command(primary_pipe, &trace_pc, true),
            false,
        );

        // Stage 1b/1c: Pure-compute far-field RadianceCache lookup + rare HW resume trace.
        if let Some(far) = bb.slot::<DirectionalCache>() {
            self.record_far_eval_and_resume(
                env,
                rdg,
                far.0,
                PrimaryQueues {
                    pending_hits,
                    far_miss,
                    resume,
                },
            );
        }

        self.record_decode_hits(false, env, rdg, bb, pending_hits)
    }

    fn record_far_eval_and_resume(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        far: ComputeBuffer,
        queues: PrimaryQueues,
    ) {
        use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
        let fb = env.frame_buffers();
        let mut far_pc = self.pc;
        far_pc.history_src = queues.far_miss.address;
        far_pc.scratch = queues.resume.address;
        let far_bufs = vec![
            (rdg.track_buffer(fb.camera_buf.handle), Read),
            // viewFeedback resolves the counter address through GpuVisFrameDesc.
            (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
            (rdg.track_buffer(fb.world_light_grid.handle), Read),
            (self.res.seeds.samples.id, Read),
            (self.res.work.id, Read),
            (far.id, Read),
            (queues.far_miss.id, Read),
            (queues.resume.id, Both),
            (self.res.rays.id, Both),
            (
                rdg.track_buffer(fb.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ),
        ];
        rdg.add_system(
            "Gi12EvalFar",
            RdgQueue::Graphics,
            Vec::new(),
            far_bufs,
            DispatchSize::indirect(queues.far_miss.id).command(
                self.pipes.gi_eval_far,
                &far_pc,
                false,
            ),
            false,
        );

        let resume_pipe = env.gpu_scene.world.rays.select_traversal_pipeline(
            self.pipes.gi_trace_resume_fixed,
            self.pipes.gi_trace_resume_no_vm,
            self.pipes.gi_trace_resume,
        );
        let mut resume_pc = self.pc;
        resume_pc.scratch = queues.resume.address;
        resume_pc.history_dst = queues.pending_hits.address;
        let mut resume_bufs = vec![
            (rdg.track_buffer(fb.camera_buf.handle), Read),
            (self.res.seeds.samples.id, Read),
            (self.res.work.id, Read),
            (queues.resume.id, Read),
            (queues.pending_hits.id, Both),
            (self.res.rays.id, Both),
            (
                rdg.track_buffer(fb.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ),
        ];
        env.secondary_reads(rdg, &mut resume_bufs);
        rdg.add_system(
            "Gi12TraceResume",
            RdgQueue::Graphics,
            Vec::new(),
            resume_bufs,
            DispatchSize::indirect(queues.resume.id).command(resume_pipe, &resume_pc, true),
            false,
        );
    }

    fn record_bounce_wavefront(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
        pending_hits: ComputeBuffer,
    ) -> Result<()> {
        use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
        let scene = &env.gpu_scene;
        let fb = env.frame_buffers();
        env.reset_indirect_queues(
            rdg,
            "ResetGiBounceWavefront",
            RdgQueue::Graphics,
            &[pending_hits, self.shade_jobs()?],
        )?;
        // Bounce Stage 1: Lightweight RayQuery + sky miss resolve (0 MaterialVM/WorldCache).
        let bounce_pipe = scene.world.rays.select_traversal_pipeline(
            self.pipes.gi_trace_bounce_fixed,
            self.pipes.gi_trace_bounce_no_vm,
            self.pipes.gi_trace_bounce,
        );
        let mut trace_pc = self.pc;
        trace_pc.scratch = self.res.bounces.address;
        trace_pc.history_dst = pending_hits.address;
        let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
        trace_pc.sky = rdg.image_info(sky.prefilter).sampled_slot;
        let trace_imgs = vec![Image::all(sky.prefilter, Usage::ShaderSampledRead)];
        let mut trace_bufs = vec![
            (rdg.track_buffer(fb.camera_buf.handle), Read),
            (self.res.bounces.id, Read),
            (self.res.rays.id, Both),
            (pending_hits.id, Both),
            (
                rdg.track_buffer(fb.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ),
        ];
        env.secondary_reads(rdg, &mut trace_bufs);
        rdg.add_system(
            "GiTraceBounces",
            RdgQueue::Graphics,
            trace_imgs,
            trace_bufs,
            DispatchSize::indirect(self.res.bounces.id).command(bounce_pipe, &trace_pc, true),
            false,
        );
        self.record_decode_hits(true, env, rdg, bb, pending_hits)
    }

    /// Stage 2: Pure-compute hit decode + Screen/WorldCache resolve (+ RR bounce enqueue for primary).
    fn record_decode_hits(
        &self,
        is_bounce: bool,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
        pending_hits: ComputeBuffer,
    ) -> Result<()> {
        use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
        let scene = &env.gpu_scene;
        let fb = env.frame_buffers();
        let t = &scene.viewport.targets;
        let decode_pipe = if !scene.world.rays.has_interpreted_materials() {
            self.pipes.gi_decode_hits_no_vm
        } else {
            self.pipes.gi_decode_hits
        };
        let shade_jobs = self.shade_jobs()?;
        let mut decode_pc = self.pc;
        decode_pc.history_src = pending_hits.address;
        decode_pc.history_dst = shade_jobs.address;
        decode_pc.scratch = self.res.bounces.address;
        let mut decode_bufs = vec![
            (rdg.track_buffer(fb.camera_buf.handle), Read),
            (rdg.track_buffer(t.vis64_buf.handle), Read),
            (rdg.track_buffer(t.surface_buf.handle), Read),
            (self.res.work.id, Read),
            (pending_hits.id, Read),
            (self.res.rays.id, Both),
            (shade_jobs.id, Both),
            (
                rdg.track_buffer(fb.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ),
        ];
        let label = if is_bounce {
            decode_bufs.push((self.res.bounces.id, Read));
            "GiBounceDecodeHits"
        } else {
            decode_bufs.extend([
                (self.res.seeds.samples.id, Read),
                (self.res.bounces.id, Both),
            ]);
            "Gi12DecodeHits"
        };
        decode_pc.exitance = bb.read_exitance(&mut decode_bufs)?;
        if let Some(cache) = bb.slot::<LightingCacheFrame>() {
            decode_bufs.push((cache.cache.id, Read));
        }
        let mut decode_imgs = Vec::from(crate::gbuf_motion_reads(bb));
        env.secondary_surface_reads(rdg, &mut decode_imgs, &mut decode_bufs);
        rdg.add_system(
            label,
            RdgQueue::Graphics,
            decode_imgs,
            decode_bufs,
            DispatchSize::indirect(pending_hits.id).command(decode_pipe, &decode_pc, false),
            false,
        );
        Ok(())
    }

    /// Stage 3: Compacted uncached diffuse hit lighting + shadowRay (shared by wavefront & hybrid).
    fn record_shade_hits(
        &self,
        is_bounce: bool,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
        let fb = env.frame_buffers();
        let shade_pipe = self.pipes.gi_shade_rt;
        let shade_jobs = self.shade_jobs()?;
        let mut shade_pc = self.pc;
        shade_pc.history_dst = shade_jobs.address;
        let mut shade_imgs = Vec::new();
        env.read_clouds(bb, &mut shade_imgs);
        let mut shade_bufs = vec![
            (rdg.track_buffer(fb.camera_buf.handle), Read),
            (rdg.track_buffer(fb.atmosphere_buf.handle), Read),
            crate::sky_sh_read(env, rdg, bb)?,
            (shade_jobs.id, Read),
            (self.res.rays.id, Both),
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
            DispatchSize::indirect(shade_jobs.id).command(shade_pipe, &shade_pc, true),
            false,
        );
        Ok(())
    }

    /// Pure screen-space trace (`!ray_query`) or ScreenFirst hybrid fallback (`ray_query`).
    fn record_monolithic(
        &self,
        is_bounce: bool,
        ray_query: bool,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Buffer::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        let scene = &env.gpu_scene;
        let fb = env.frame_buffers();
        let t = &scene.viewport.targets;
        let mut pc = self.pc;
        let mut images = Vec::from(crate::gbuf_motion_reads(bb));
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
            env.secondary_surface_reads(rdg, &mut images, &mut buffers);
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
                (self.res.bounces.id, Read),
                (self.res.work.id, Read),
                (self.res.rays.id, Both),
            ]);
            ("GiTraceBounces", self.res.bounces.id)
        } else {
            buffers.extend([
                (self.res.seeds.samples.id, Read),
                (self.res.work.id, Read),
                (self.res.rays.id, Write),
                (self.res.bounces.id, Both),
            ]);
            ("Gi12TraceProbes", self.res.work.id)
        };
        if !ray_query {
            rdg.add_system(
                label,
                RdgQueue::Graphics,
                images,
                buffers,
                DispatchSize::indirect(queue).command(self.pipes.gi_trace, &pc, false),
                false,
            );
            return Ok(());
        }

        // ScreenFirst hybrid fallback: fused HZB screen march + hardware resume + Stage B shade.
        let shade_jobs = self.shade_jobs()?;
        pc.history_dst = shade_jobs.address;
        env.reset_indirect_queues(
            rdg,
            if is_bounce {
                "ResetGiBounceShade"
            } else {
                "ResetGiPrimaryShade"
            },
            RdgQueue::Graphics,
            &[shade_jobs],
        )?;
        buffers.push((shade_jobs.id, Both));
        let trace_pipe = if scene.world.rays.fixed_opaque_surfaces() {
            self.pipes.gi_fixed_rt
        } else {
            self.pipes.gi_rt
        };
        rdg.add_system(
            label,
            RdgQueue::Graphics,
            images,
            buffers,
            DispatchSize::indirect(queue).command(trace_pipe, &pc, true),
            false,
        );
        self.record_shade_hits(is_bounce, env, rdg, bb)
    }
}
