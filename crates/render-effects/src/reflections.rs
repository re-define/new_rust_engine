//! A screen trace and optional surface queries produce an independent specular
//! signal. The receiver only replaces the part of the sky that was actually hit.
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue,
    RdgUsage as Access, RenderBlackboard, RenderContext, RenderOptions, RenderSystem, SkySpecular,
    SpecularSignal, SurfaceMode,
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

pub enum Reflections {
    Trace,
    Composite,
}
impl RenderSystem for Reflections {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.reflections != SurfaceMode::Off
    }
    fn uses_surface_queries(
        &self,
        options: &RenderOptions,
        _scene: &engine_render_core::GpuSceneCache,
    ) -> bool {
        matches!(self, Self::Trace) && options.reflections == SurfaceMode::Hybrid
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = &env.gpu_scene;
        let targets = &scene.targets;
        let frame = &scene.frame_bufs[env.frame_slot];
        let (w, h) = (targets.width, targets.height);
        let paths = if matches!(self, Self::Trace) && env.config.options.restir.reflection {
            Some(env.sparse_history(
                rdg,
                ["SpecularPathA", "SpecularPathB"],
                u64::from(w) * u64::from(h) * 32,
                ["ResetSpecularPath", "ResetPreviousSpecularPath"],
            )?)
        } else {
            None
        };
        let signal = match self {
            Self::Trace => {
                let buffer =
                    env.compute_buffer(rdg, "SpecularSignal", u64::from(w) * u64::from(h) * 8)?;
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
        let tlas = if self.uses_surface_queries(&env.config.options, scene) {
            scene.rays.surface()
        } else {
            0
        };
        let cache = bb.get_custom::<engine_render_core::LightingCacheFrame>();
        let directional = bb
            .get_custom::<engine_render_core::DirectionalCache>()
            .map(|f| f.0);
        let pc = Push {
            directional: directional.map_or(0, |b| b.address),
            cache: cache.map_or(0, |c| c.cache.address),
            camera: frame.camera_buf.device_address,
            visibility: targets.vis64_buf.device_address,
            environment: env_specular.address,
            signal: signal.address,
            tlas,
            bindings: scene.rays.bindings,
            sky_sh: scene.sky_sh_buf.device_address,
            lighting: rdg.image_info(bb.resolved_lighting).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            sky: rdg.image_info(bb.sky_prefilter).sampled_slot,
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
        let push_constants = bytemuck::bytes_of(&pc).to_vec();
        let mut images = vec![Image::all(bb.resolved_lighting, Access::ShaderSampledRead)];
        let mut buffers = vec![(env_specular.id, Buffer::ComputeStorageRead)];
        let (name, cmd) = match self {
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
                    rdg.track_buffer(scene.sky_sh_buf.handle),
                    Buffer::ComputeStorageRead,
                ));
                for image in [bb.gbuf_normal, bb.gbuf_albedo, bb.sky_prefilter] {
                    images.push(Image::all(image, Access::ShaderSampledRead));
                }
                buffers.push((signal.id, Buffer::ComputeStorageWrite));
                for buffer in [&targets.vis64_buf, &targets.surface_buf] {
                    buffers.push((rdg.track_buffer(buffer.handle), Buffer::ComputeStorageRead));
                }
                if tlas != 0 && (cache.is_some() || directional.is_some()) {
                    if let Some(cache) = cache {
                        buffers.push((cache.cache.id, Buffer::ComputeStorageRead));
                    }
                    if let Some(b) = directional {
                        buffers.push((b.id, Buffer::ComputeStorageRead));
                    }
                }
                if paths.is_some() || (tlas != 0 && (cache.is_some() || directional.is_some())) {
                    buffers.push((
                        rdg.track_buffer(frame.feedback_buf.handle),
                        Buffer::ComputeStorageReadWrite,
                    ));
                }
                if tlas != 0 {
                    scene.secondary_reads(rdg, env.frame_slot, &mut buffers);

                    (
                        if paths.is_some() {
                            "ResampledHybridReflections"
                        } else {
                            "HybridReflections"
                        },
                        GpuCommand::RayQuery {
                            pipeline: if paths.is_some() {
                                scene.pipelines.resampled_reflections_rt
                            } else {
                                scene.pipelines.reflections_rt
                            },
                            push_constants,
                            groups,
                        },
                    )
                } else {
                    buffers.push((
                        rdg.track_buffer(scene.material_table_buf.handle),
                        Buffer::ComputeStorageRead,
                    ));
                    (
                        if paths.is_some() {
                            "ResampledScreenReflections"
                        } else {
                            "ScreenReflections"
                        },
                        GpuCommand::Compute {
                            pipeline: if paths.is_some() {
                                scene.pipelines.resampled_reflections
                            } else {
                                scene.pipelines.reflections
                            },
                            push_constants,
                            groups,
                        },
                    )
                }
            }
            Self::Composite => {
                buffers.push((signal.id, Buffer::ComputeStorageRead));
                images.push(Image::all(bb.reflections, Access::ComputeStorageWrite));
                std::mem::swap(&mut bb.resolved_lighting, &mut bb.reflections);
                (
                    "ReflectionComposite",
                    GpuCommand::Compute {
                        pipeline: scene.pipelines.reflections_composite,
                        push_constants,
                        groups,
                    },
                )
            }
        };
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        Ok(())
    }
}
