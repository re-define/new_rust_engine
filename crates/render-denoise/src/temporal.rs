//! Shadow visibility and reflected highlights have independent histories.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DenoiseMode, FilteredShadow, GpuCommand, GpuSystemGraph, HistorySignal,
    RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage as Access,
    RenderBlackboard, RenderConfig, RenderContext, RenderRequests, RenderSystem, SpecularSignal,
    SurfaceMode,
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
        if c.denoiser() == DenoiseMode::Off {
            return false;
        }
        match self {
            Self::Shadow => c.shadows_enabled(),
            Self::Reflection => c.options.reflections != SurfaceMode::Off,
        }
    }
}

impl RenderSystem for Temporal {
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        // Off-screen moving occluders invalidate specular history even for stationary receivers.
        if matches!(self, Self::Reflection) && self.enabled(r.config) {
            r.occluder_revisions();
        }
    }

    fn is_enabled(&self, env: &RenderContext) -> bool {
        self.enabled(env.config)
            && (!matches!(self, Self::Shadow)
                || env.snapshot.scene.primary_shadow_light_idx
                    < env.gpu_scene.world.active_light_count)
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let frame = env.frame_buffers();
        let t = &env.gpu_scene.viewport.targets;
        let mut images = Vec::with_capacity(3);
        images.extend([
            Image::all(bb.motion_vectors, Access::ShaderSampledRead),
            Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
        ]);
        let mut buffers = Vec::with_capacity(8);
        buffers.extend(crate::receiver_buffers(env, rdg));
        let pipes = crate::pipelines::DenoisePipelines::get(env)?;
        let mut pc = Push {
            camera: frame.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            ..Push::zeroed()
        };
        let (pass, pipeline, history) = match self {
            Self::Shadow => {
                images.push(Image::all(bb.shadow_mask, Access::ShaderSampledRead));
                pc.image = rdg.image_info(bb.shadow_mask).sampled_slot;
                (
                    "TemporalShadow",
                    pipes.temporal_shadow,
                    env.pixel_history_typed(
                        rdg,
                        HistorySignal::Shadow,
                        engine_render_core::buf::SHADOW_HISTORY,
                    )?,
                )
            }
            Self::Reflection => {
                let signal = bb.require_slot::<SpecularSignal>()?;
                debug_assert!(
                    !signal.temporal,
                    "reflection filter consumes raw uint2 samples"
                );
                buffers.push((
                    rdg.track_buffer(frame.world_light_grid.handle),
                    Buffer::ComputeStorageRead,
                ));
                buffers.push((signal.samples.id, Buffer::ComputeStorageRead));
                pc.source = signal.samples.address;
                if let Some(pair) = signal.paths {
                    pc.paths = pair.read_pair(&mut buffers);
                }
                (
                    "TemporalReflections",
                    pipes.temporal_specular,
                    env.pixel_history_typed(
                        rdg,
                        HistorySignal::Reflection,
                        engine_render_core::buf::REFLECTION_HISTORY,
                    )?,
                )
            }
        };
        history.declare(rdg, &mut buffers);
        pc.previous = history.previous_address();
        pc.current = history.current.address;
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine_render_core::{RenderOptions, ShadowMode, reconstruction::ReconstructionMode};

    #[test]
    fn changing_reconstruction_transfers_both_histories_without_coupling_their_switches() {
        let mut config = RenderConfig {
            options: RenderOptions {
                shadow: ShadowMode::Vsm,
                reflections: SurfaceMode::Screen,
                denoise: DenoiseMode::RelaxAtrous,
                ..Default::default()
            },
            ..Default::default()
        };
        let enabled =
            |c: &RenderConfig| [Temporal::Shadow.enabled(c), Temporal::Reflection.enabled(c)];
        config.options.reconstruction.mode = ReconstructionMode::SuperResolution;
        assert_eq!(enabled(&config), [true, true]);
        config.options.reconstruction.mode = ReconstructionMode::RayReconstruction;
        assert_eq!(enabled(&config), [false, false]);
        config.options.reconstruction.mode = ReconstructionMode::Native;
        config.options.shadow = ShadowMode::Off;
        assert_eq!(enabled(&config), [false, true]);
        config.options.shadow = ShadowMode::Mega;
        config.options.reflections = SurfaceMode::Off;
        assert_eq!(enabled(&config), [true, false]);
        config.options.denoise = DenoiseMode::Off;
        assert_eq!(enabled(&config), [false, false]);
    }
}
