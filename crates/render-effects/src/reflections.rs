//! A screen trace and optional surface queries produce an independent specular
//! signal. The receiver only replaces the part of the sky that was actually hit.
use anyhow::{Context, Result};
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
    lighting: u32,
    normal: u32,
    albedo: u32,
    temporal: u32,
    sky: u32,
    brdf: u32,
    output: u32,
    width: u32,
    height: u32,
    motion: u32,
    previous: u64,
    current: u64,
}
const _: () = assert!(std::mem::size_of::<Push>() == 128);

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
        let targets = &scene.targets;
        let frame = env.frame_buffers();
        let (w, h) = (targets.width, targets.height);
        let paths = if matches!(self, Self::Trace) && env.config.options.reflection_resampling {
            Some(env.sparse_history_typed(
                rdg,
                engine_render_core::HistorySignal::Reflection,
                engine_render_core::buf::SPECULAR_PATH,
                u64::from(w) * u64::from(h),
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
                    u64::from(w) * u64::from(h),
                )?;
                bb.insert_custom(SpecularSignal {
                    samples: buffer,
                    temporal: false,
                    paths,
                });
                buffer
            }
            Self::Composite => {
                bb.get_custom::<SpecularSignal>()
                    .context("missing reflection trace")?
                    .samples
            }
        };
        let env_specular = bb
            .get_custom::<SkySpecular>()
            .context("lighting provider must publish its SkySpecular term")?
            .0;
        let tlas = if self.trace_surfaces(env.config.options.reflections) {
            scene.rays.surface()
        } else {
            0
        };
        let (cache, directional) =
            if tlas != 0 && env.config.options.reflection_cache != ReflectionCache::Off {
                (
                    bb.get_custom::<engine_render_core::LightingCacheFrame>()
                        .map(|f| f.cache),
                    bb.get_custom::<engine_render_core::DirectionalCache>()
                        .map(|f| f.0),
                )
            } else {
                (None, None)
            };
        let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
        let pc = Push {
            directional: directional.map_or(0, |b| b.address),
            cache: cache.map_or(0, |c| c.address),
            camera: frame.camera_buf.device_address,
            visibility: targets.vis64_buf.device_address,
            environment: env_specular.address,
            signal: signal.address,
            tlas,
            bindings: scene.rays.bindings,
            sky_sh: sky.sky_sh_bda,
            lighting: rdg.image_info(bb.resolved_lighting).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            sky: rdg.image_info(sky.prefilter).sampled_slot,
            temporal: u32::from(
                bb.get_custom::<SpecularSignal>()
                    .is_some_and(|s| s.temporal),
            ),
            brdf: scene.lighting_luts.brdf,
            output: rdg.image_info(bb.reflections).storage_slot,
            width: w,
            height: h,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            previous: paths.map_or(0, |p| p.previous_address()),
            current: paths.map_or(0, |p| p.current.address),
        };
        let groups = [w.div_ceil(8), h.div_ceil(8), 1];
        let mut images = vec![Image::all(bb.resolved_lighting, Access::ShaderSampledRead)];
        let mut buffers = vec![(env_specular.id, Buffer::ComputeStorageRead)];
        let pipes = crate::pipelines::EffectsPipelines::get(env)?;
        let (name, pipeline) = match self {
            Self::Trace => {
                env.read_clouds(bb, &mut images);
                if let Some(paths) = paths {
                    paths.declare(rdg, &mut buffers);
                    images.push(Image::all(bb.motion_vectors, Access::ShaderSampledRead));
                    if tlas == 0 {
                        buffers.push((
                            rdg.track_buffer(frame.vis_frame_buf.handle),
                            Buffer::ComputeStorageRead,
                        ));
                    }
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
                for b in [cache, directional].into_iter().flatten() {
                    buffers.push((b.id, Buffer::ComputeStorageRead));
                }
                if paths.is_some() || cache.is_some() || directional.is_some() {
                    buffers.push((
                        rdg.track_buffer(frame.feedback_buf.handle),
                        Buffer::ComputeStorageReadWrite,
                    ));
                }
                if tlas != 0 {
                    env.secondary_reads(rdg, &mut buffers);
                } else {
                    buffers.push((
                        rdg.track_buffer(scene.material_table_buf.handle),
                        Buffer::ComputeStorageRead,
                    ));
                }
                match (tlas != 0, paths.is_some()) {
                    (true, true) => ("ResampledHybridReflections", pipes.resampled_reflections_rt),
                    (true, false) => ("HybridReflections", pipes.reflections_rt),
                    (false, true) => ("ResampledScreenReflections", pipes.resampled_reflections),
                    (false, false) => ("ScreenReflections", pipes.reflections),
                }
            }
            Self::Composite => {
                buffers.push((signal.id, Buffer::ComputeStorageRead));
                images.push(Image::all(bb.reflections, Access::ComputeStorageWrite));
                std::mem::swap(&mut bb.resolved_lighting, &mut bb.reflections);
                ("ReflectionComposite", pipes.reflections_composite)
            }
        };
        let cmd = DispatchSize::Groups(groups).command(pipeline, &pc, tlas != 0);
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        Ok(())
    }
}
