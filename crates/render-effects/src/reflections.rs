//! A screen trace and optional surface queries produce an independent specular
//! signal. The receiver only replaces the part of the sky that was actually hit.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DispatchSize, GpuSystemGraph, RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue,
    RdgUsage as Access, ReflectionCache, RenderBlackboard, RenderContext, RenderRequests,
    RenderSystem, SkySpecular, SpecularSignal, SurfaceMode,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Push {
    camera: u64,
    visibility: u64,
    environment: u64,
    signal: u64,
    tlas: u64,
    bindings: u64,
    sky_sh: u64,
    cache: u64,
    directional: u64,
    previous: u64,
    current: u64,
    work: u64,
    hits: u64,
    lighting: u32,
    gbuf: u32,
    luts: u32,
    temporal: u32,
    output_motion: u32,
    width_height: u32,
}
engine_render_core::assert_push_abi!(Push =>
    crate::pipelines::shaders::REFLECTIONS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RESTIR_REFLECTIONS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_CLASSIFY_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_COMPOSITE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_RT_TRACE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RESTIR_REFLECTIONS_RT_TRACE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_RT_SHADE_COMP_PUSH_BYTES,
);

pub(crate) enum Reflections {
    Trace,
    Composite,
}
impl Reflections {
    fn trace_surfaces(&self, mode: SurfaceMode) -> bool {
        matches!(self, Self::Trace) && mode == SurfaceMode::Hybrid
    }
}
impl RenderSystem for Reflections {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.reflections != SurfaceMode::Off
    }
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        if self.trace_surfaces(r.config.options.reflections)
            && r.surface_queries()
            && r.config.options.reflection_cache == ReflectionCache::Request
        {
            r.lighting_cache(r.config.options.radiance_cache);
        }
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = &env.gpu_scene;
        let targets = &scene.viewport.targets;
        let frame = env.frame_buffers();
        let (w, h) = (targets.width, targets.height);
        let pixels = u64::from(w) * u64::from(h);
        let paths = if matches!(self, Self::Trace) && env.config.options.reflection_resampling {
            Some(env.sparse_history_typed(
                rdg,
                engine_render_core::HistorySignal::Reflection,
                engine_render_core::buf::SPECULAR_PATH,
                pixels,
                "ResetSpecularPath",
            )?)
        } else {
            None
        };
        let signal = match self {
            Self::Trace => {
                let buffer = env.transient_buffer_typed(
                    rdg,
                    engine_render_core::buf::SPECULAR_SIGNAL,
                    pixels,
                )?;
                bb.insert_slot::<SpecularSignal>(SpecularSignal {
                    samples: buffer,
                    temporal: false,
                    paths,
                });
                buffer
            }
            Self::Composite => {
                bb.require_slot::<SpecularSignal>()?.samples
            }
        };
        let env_specular = bb.require_slot::<SkySpecular>()?.0;
        let tlas = if self.trace_surfaces(env.config.options.reflections) {
            scene.world.rays.surface()
        } else {
            0
        };
        let (cache, directional) =
            if tlas != 0 && env.config.options.reflection_cache != ReflectionCache::Off {
                (
                    bb.slot::<engine_render_core::LightingCacheFrame>()
                        .map(|f| f.cache),
                    bb.slot::<engine_render_core::DirectionalCache>().map(|f| f.0),
                )
            } else {
                (None, None)
            };
        let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
        let normal = rdg.image_info(bb.gbuf_normal).sampled_slot;
        let albedo = rdg.image_info(bb.gbuf_albedo).sampled_slot;
        let sky_slot = rdg.image_info(sky.prefilter).sampled_slot;
        let brdf_slot = scene.shared.lighting_luts.brdf;
        let output_slot = rdg.image_info(bb.resolved_lighting).storage_slot;
        let motion_slot = rdg.image_info(bb.motion_vectors).sampled_slot;
        debug_assert!(w < 65536 && h < 65536);
        debug_assert!(normal < 65536 && albedo < 65536 && sky_slot < 65536 && brdf_slot < 65536);
        debug_assert!(output_slot < 65536 && motion_slot < 65536);
        let mut pc = Push {
            directional: directional.map_or(0, |b| b.address),
            cache: cache.map_or(0, |c| c.address),
            camera: frame.camera_buf.device_address,
            visibility: targets.vis64_buf.device_address,
            environment: env_specular.address,
            signal: signal.address,
            tlas,
            bindings: scene.world.rays.bindings,
            sky_sh: sky.sky_sh_bda,
            previous: paths.map_or(0, |p| p.previous_address()),
            current: paths.map_or(0, |p| p.current.address),
            work: 0,
            hits: 0,
            lighting: rdg.image_info(bb.resolved_lighting).sampled_slot,
            gbuf: bb.gbuffer_slots(rdg),
            luts: (sky_slot << 16) | (brdf_slot & 0xffff),
            temporal: u32::from(bb.slot::<SpecularSignal>().is_some_and(|s| s.temporal)),
            output_motion: (motion_slot << 16) | (output_slot & 0xffff),
            width_height: (h << 16) | (w & 0xffff),
        };
        let groups = [w.div_ceil(8), h.div_ceil(8), 1];
        let pipes = crate::pipelines::ReflectionsPipelines::get(env)?;

        // Wavefront 3-stage pipeline for hardware-raytraced reflections:
        // 1) Classify active pixels + zero inactive slots (no RayQuery/shading VGPRs)
        // 2) Trace compacted active warps (resolves SSR, directional cache, on-screen hits, misses)
        // 3) Shade compacted off-screen hardware hits (100% active lanes for material VM + lights)
        if matches!(self, Self::Trace) && tlas != 0 {
            let work = env.transient_queue_bytes(
                rdg,
                engine_render_core::buf::REFLECTION_WORK,
                16 + pixels * 4,
            )?;
            let hits = env.transient_queue_bytes(
                rdg,
                engine_render_core::buf::REFLECTION_HITS,
                16 + pixels * engine_render_core::layout::lighting_stride::REFL_PENDING_HIT,
            )?;
            pc.work = work.address;
            pc.hits = hits.address;

            env.reset_indirect_queues(rdg, "ResetReflectionQueues", RdgQueue::Graphics, &[work, hits])?;

            // Stage 1: Classify active pixels into `work` and zero inactive `signal` entries.
            let classify_images = vec![
                Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
                Image::all(bb.gbuf_albedo, Access::ShaderSampledRead),
            ];
            let classify_buffers = vec![
                (signal.id, Buffer::ComputeStorageWrite),
                (work.id, Buffer::ComputeStorageReadWrite),
                (
                    rdg.track_buffer(targets.vis64_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (
                    rdg.track_buffer(targets.surface_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (
                    rdg.track_buffer(scene.world.material_table_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
            ];
            rdg.add_system(
                "ReflectionClassify",
                RdgQueue::Graphics,
                classify_images,
                classify_buffers,
                DispatchSize::Groups(groups).command(pipes.reflections_classify, &pc, false),
                false,
            );

            // Stage 2: Trace compacted active rays (no hitSurfaceMotion / outgoingRadiance).
            let mut trace_images = vec![
                Image::all(bb.resolved_lighting, Access::ShaderSampledRead),
                Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
                Image::all(bb.gbuf_albedo, Access::ShaderSampledRead),
                Image::all(sky.prefilter, Access::ShaderSampledRead),
            ];
            let mut trace_buffers = vec![
                (env_specular.id, Buffer::ComputeStorageRead),
                (work.id, Buffer::ComputeStorageRead),
                (hits.id, Buffer::ComputeStorageReadWrite),
                (signal.id, Buffer::ComputeStorageReadWrite),
                (
                    rdg.track_buffer(targets.vis64_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (
                    rdg.track_buffer(targets.surface_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
            ];
            if let Some(paths) = paths {
                paths.declare(rdg, &mut trace_buffers);
                trace_images.push(Image::all(bb.motion_vectors, Access::ShaderSampledRead));
            }
            if let Some(dir_cache) = directional {
                trace_buffers.push((dir_cache.id, Buffer::ComputeStorageRead));
            }
            if paths.is_some() || directional.is_some() {
                trace_buffers.push((
                    rdg.track_buffer(frame.feedback_buf.handle),
                    Buffer::ComputeAtomicOverlap,
                ));
            }
            env.secondary_reads(rdg, &mut trace_buffers);
            let (trace_name, trace_pipe) = if paths.is_some() {
                (
                    "ResampledHybridReflections",
                    pipes.resampled_reflections_rt_trace,
                )
            } else {
                ("HybridReflections", pipes.reflections_rt_trace)
            };
            rdg.add_system(
                trace_name,
                RdgQueue::Graphics,
                trace_images,
                trace_buffers,
                DispatchSize::indirect(work.id).command(trace_pipe, &pc, true),
                false,
            );

            // Stage 3: Shade compacted off-screen hardware hits.
            let mut shade_images = vec![
                Image::all(bb.resolved_lighting, Access::ShaderSampledRead),
                Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
                Image::all(bb.gbuf_albedo, Access::ShaderSampledRead),
                Image::all(sky.prefilter, Access::ShaderSampledRead),
            ];
            env.read_clouds(bb, &mut shade_images);
            let mut shade_buffers = vec![
                (env_specular.id, Buffer::ComputeStorageRead),
                (hits.id, Buffer::ComputeStorageRead),
                (signal.id, Buffer::ComputeStorageReadWrite),
                (
                    rdg.track_buffer(sky.sky_sh_handle),
                    Buffer::ComputeStorageRead,
                ),
                (
                    rdg.track_buffer(targets.vis64_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (
                    rdg.track_buffer(targets.surface_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
            ];
            if let Some(paths) = paths {
                shade_buffers.push((paths.current.id, Buffer::ComputeStorageReadWrite));
            }
            if let Some(world_cache) = cache {
                shade_buffers.push((world_cache.id, Buffer::ComputeStorageRead));
                shade_buffers.push((
                    rdg.track_buffer(frame.feedback_buf.handle),
                    Buffer::ComputeAtomicOverlap,
                ));
            }
            env.secondary_reads(rdg, &mut shade_buffers);
            rdg.add_system(
                "HybridReflectionsShade",
                RdgQueue::Graphics,
                shade_images,
                shade_buffers,
                DispatchSize::indirect(hits.id).command(pipes.reflections_rt_shade, &pc, true),
                false,
            );
            return Ok(());
        }

        let mut images = if matches!(self, Self::Composite) {
            vec![Image::all(
                bb.resolved_lighting,
                Access::ComputeStorageReadWrite,
            )]
        } else {
            vec![Image::all(bb.resolved_lighting, Access::ShaderSampledRead)]
        };
        let mut buffers = vec![(env_specular.id, Buffer::ComputeStorageRead)];
        let (name, pipeline) = match self {
            Self::Trace => {
                env.read_clouds(bb, &mut images);
                if let Some(paths) = paths {
                    paths.declare(rdg, &mut buffers);
                    images.push(Image::all(bb.motion_vectors, Access::ShaderSampledRead));
                    buffers.push((
                        rdg.track_buffer(frame.vis_frame_buf.handle),
                        Buffer::ComputeStorageRead,
                    ));
                }
                buffers.push((
                    rdg.track_buffer(sky.sky_sh_handle),
                    Buffer::ComputeStorageRead,
                ));
                for image in [bb.gbuf_normal, bb.gbuf_albedo, sky.prefilter] {
                    images.push(Image::all(image, Access::ShaderSampledRead));
                }
                buffers.push((signal.id, Buffer::ComputeStorageWrite));
                for buffer in [&targets.vis64_buf, &targets.surface_buf] {
                    buffers.push((rdg.track_buffer(buffer.handle), Buffer::ComputeStorageRead));
                }
                if paths.is_some() {
                    buffers.push((
                        rdg.track_buffer(frame.feedback_buf.handle),
                        Buffer::ComputeStorageReadWrite,
                    ));
                }
                buffers.push((
                    rdg.track_buffer(scene.world.material_table_buf.handle),
                    Buffer::ComputeStorageRead,
                ));
                if paths.is_some() {
                    ("ResampledScreenReflections", pipes.resampled_reflections)
                } else {
                    ("ScreenReflections", pipes.reflections)
                }
            }
            Self::Composite => {
                buffers.push((signal.id, Buffer::ComputeStorageRead));
                ("ReflectionComposite", pipes.reflections_composite)
            }
        };
        let cmd = DispatchSize::Groups(groups).command(pipeline, &pc, false);
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        Ok(())
    }
}
