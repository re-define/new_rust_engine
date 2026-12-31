//! Shadow visibility and reflected highlights have independent histories.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DenoiseMode, FilteredShadow, GpuCommand, GpuSystemGraph, HistorySignal, RdgBufferId,
    RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage as Access,
    RenderBlackboard, RenderConfig, RenderContext, RenderRequests, RenderSystem, SpecularSignal,
    SurfaceMode, buf,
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

impl Push {
    fn bind_reflection(
        &mut self,
        signal: &SpecularSignal,
        light_grid: RdgBufferId,
        buffers: &mut Vec<(RdgBufferId, Buffer)>,
    ) -> Result<()> {
        // A replacement producer can publish a filtered signal in the same slot.
        // cs_specular indexes the source as uint2, never as a uint4 history.
        anyhow::ensure!(
            !signal.temporal,
            "TemporalReflections requires raw uint2 samples, received filtered SpecularSignal"
        );
        buffers.extend([
            (light_grid, Buffer::ComputeStorageRead),
            (signal.samples.id, Buffer::ComputeStorageRead),
        ]);
        self.source = signal.samples.address;
        self.paths = signal.paths.map_or([0; 2], |pair| pair.read_pair(buffers));
        Ok(())
    }
}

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
        // historyLighting uses the structural revision of the receiver's world cell.
        if matches!(self, Self::Reflection) && self.enabled(r.config) {
            r.occluder_revisions();
        }
    }

    fn is_enabled(&self, env: &RenderContext) -> bool {
        if !self.enabled(env.config) {
            return false;
        }
        match self {
            Self::Shadow => {
                env.snapshot.scene.primary_shadow_light_idx < env.gpu_scene.world.active_light_count
            }
            Self::Reflection => true,
        }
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
        let (pass, pipeline, history_signal, history_keys) = match self {
            Self::Shadow => {
                images.push(Image::all(bb.shadow_mask, Access::ShaderSampledRead));
                pc.image = rdg.image_info(bb.shadow_mask).sampled_slot;
                (
                    "TemporalShadow",
                    pipes.temporal_shadow,
                    HistorySignal::Shadow,
                    buf::SHADOW_HISTORY,
                )
            }
            Self::Reflection => {
                pc.bind_reflection(
                    bb.require_slot::<SpecularSignal>()?,
                    rdg.track_buffer(frame.world_light_grid.handle),
                    &mut buffers,
                )?;
                (
                    "TemporalReflections",
                    pipes.temporal_specular,
                    HistorySignal::Reflection,
                    buf::REFLECTION_HISTORY,
                )
            }
        };
        let history = env.pixel_history_typed(rdg, history_signal, history_keys)?;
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
    use engine_render_core::{
        ComputeBuffer, PixelHistory, RenderOptions, ShadowMode, reconstruction::ReconstructionMode,
    };
    use engine_rhi::BufferHandle;

    #[test]
    fn reflection_binding_tracks_live_paths_and_rejects_filtered_samples() -> Result<()> {
        let mut rdg = GpuSystemGraph::new();
        let [grid, raw, old, current] = [1, 2, 3, 4].map(|handle| ComputeBuffer {
            id: rdg.track_buffer(BufferHandle::from_raw(handle)),
            address: handle * 256,
            fresh: false,
        });
        let mut pc = Push::zeroed();
        let mut buffers = Vec::new();
        let mut signal = SpecularSignal {
            samples: raw,
            temporal: false,
            paths: Some(PixelHistory {
                previous: Some(old),
                current,
            }),
        };
        pc.bind_reflection(&signal, grid.id, &mut buffers)?;
        assert_eq!(pc.source, raw.address);
        assert_eq!(pc.paths, [old.address, current.address]);
        let read = |b: ComputeBuffer| (b.id, Buffer::ComputeStorageRead);
        assert_eq!(buffers, [grid, raw, old, current].map(read));

        buffers.clear();
        signal.paths = Some(PixelHistory {
            previous: None,
            current,
        });
        pc.bind_reflection(&signal, grid.id, &mut buffers)?;
        assert_eq!(pc.paths, [0, current.address]);
        assert_eq!(buffers, [grid, raw, current].map(read));

        buffers.clear();
        signal.paths = None;
        pc.bind_reflection(&signal, grid.id, &mut buffers)?;
        assert_eq!(pc.paths, [0; 2]);
        assert_eq!(buffers, [grid, raw].map(read));

        signal.temporal = true;
        signal.samples = current;
        let error = pc
            .bind_reflection(&signal, grid.id, &mut buffers)
            .unwrap_err();
        assert!(error.to_string().contains("TemporalReflections"));
        assert_eq!(pc.source, raw.address);
        assert_eq!(buffers, [grid, raw].map(read));
        Ok(())
    }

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
