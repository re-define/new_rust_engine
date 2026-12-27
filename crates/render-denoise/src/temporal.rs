//! Shadow visibility and reflected highlights have independent histories.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DenoiseMode, FilteredShadow, GpuCommand, GpuSystemGraph, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage as Access, RenderBlackboard, RenderConfig,
    RenderContext, RenderRequests, RenderSystem, SpecularSignal, SurfaceMode,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Push {
    camera: u64,
    vis: u64,
    previous: u64,
    current: u64,
    source: u64,
    paths: [u64; 2],
    motion: u32,
    normal: u32,
    image: u32,
    _pad: u32,
}
engine_render_core::assert_push_abi!(Push =>
    crate::pipelines::shaders::TEMPORAL_SHADOW_COMP_PUSH_BYTES,
    crate::pipelines::shaders::TEMPORAL_SPECULAR_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy)]
pub(crate) enum Temporal {
    Shadow,
    Reflection,
}

impl Temporal {
    fn enabled(&self, c: &RenderConfig) -> bool {
        match self {
            Self::Shadow => c.denoiser() != DenoiseMode::Off && c.shadows_enabled(),
            Self::Reflection => {
                c.denoiser() != DenoiseMode::Off && c.options.reflections != SurfaceMode::Off
            }
        }
    }
}

impl RenderSystem for Temporal {
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        // A stationary receiver can be shadowed by a moving off-screen caster.
        if self.enabled(r.config) {
            match self {
                Self::Shadow => {}
                Self::Reflection => r.occluder_revisions(),
            }
        }
    }

    fn is_enabled(&self, env: &RenderContext) -> bool {
        self.enabled(env.config)
            && (!matches!(self, Self::Shadow)
                || env.snapshot.scene.primary_shadow_light_idx < env.gpu_scene.world.active_light_count)
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = env.gpu_scene;
        let frame = env.frame_buffers();
        let t = &scene.viewport.targets;
        let mut images = vec![
            Image::all(bb.motion_vectors, Access::ShaderSampledRead),
            Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
        ];
        let mut buffers = vec![(
            rdg.track_buffer(t.vis64_buf.handle),
            Buffer::ComputeStorageRead,
        )];
        if !matches!(self, Self::Shadow) {
            buffers.push((
                rdg.track_buffer(frame.world_light_grid.handle),
                Buffer::ComputeStorageRead,
            ));
        }
        let pipes = crate::pipelines::DenoisePipelines::get(env)?;
        let mut paths = [0; 2];
        let (pass, pipeline, keys, source, image) = match self {
            Self::Shadow => {
                images.push(Image::all(bb.shadow_mask, Access::ShaderSampledRead));
                (
                    "TemporalShadow",
                    pipes.temporal_shadow,
                    engine_render_core::buf::SHADOW_HISTORY,
                    0,
                    rdg.image_info(bb.shadow_mask).sampled_slot,
                )
            }
            Self::Reflection => {
                let Some(&SpecularSignal {
                    samples,
                    paths: path_data,
                    ..
                }) = bb.slot::<SpecularSignal>()
                else {
                    return Ok(());
                };
                if let Some(pair) = path_data {
                    paths = pair.read_pair(&mut buffers);
                }
                buffers.push((samples.id, Buffer::ComputeStorageRead));
                (
                    "TemporalReflections",
                    pipes.temporal_specular,
                    engine_render_core::buf::REFLECTION_HISTORY,
                    samples.address,
                    0,
                )
            }
        };
        use engine_render_core::HistorySignal;
        let signal = match self {
            Self::Shadow => HistorySignal::Shadow,
            Self::Reflection => HistorySignal::Reflection,
        };
        let history = env.pixel_history_typed(rdg, signal, keys)?;
        history.declare(rdg, &mut buffers);
        let pc = Push {
            camera: frame.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            previous: history.previous_address(),
            current: history.current.address,
            source,
            paths,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            image,
            _pad: 0,
        };
        rdg.add_system(
            pass,
            RdgQueue::Graphics,
            images,
            buffers,
            GpuCommand::compute(
                pipeline,
                &pc,
                [t.width.div_ceil(8), t.height.div_ceil(8), 1],
            ),
            false,
        );
        match self {
            Self::Shadow => bb.insert_slot::<FilteredShadow>(FilteredShadow(history.current)),
            Self::Reflection => bb.insert_slot::<SpecularSignal>(SpecularSignal {
                samples: history.current,
                temporal: true,
                paths: None,
            }),
        }
        Ok(())
    }
}
