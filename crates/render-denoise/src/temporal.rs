//! Separate histories keep noisy direct lighting, primary visibility and
//! reflected highlights from borrowing each other's response or lifetime.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DenoiseMode, DiffuseExitance, FilteredShadow, GpuCommand, GpuSystemGraph,
    RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage as Access,
    RenderBlackboard, RenderConfig, RenderContext, RenderRequests, RenderSystem, SpecularSignal,
    StochasticDirect, SurfaceMode,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Push {
    camera: u64,
    vis: u64,
    previous: u64,
    current: u64,
    source: u64,
    visibility: [u64; 2],
    paths: [u64; 2],
    exitance: u64,
    motion: u32,
    normal: u32,
    image: u32,
    noise: u32,
    sample_stride: u32,
    _pad: u32,
}
const _: () = assert!(std::mem::size_of::<Push>() == 104);

#[derive(Clone, Copy)]
pub enum Temporal {
    Shadow,
    Direct,
    Reflection,
}

impl Temporal {
    fn enabled(&self, c: &RenderConfig) -> bool {
        c.denoiser() != DenoiseMode::Off
            && match self {
                Self::Shadow => c.shadows_enabled(),
                Self::Direct => c.filter_direct_samples(),
                Self::Reflection => c.options.reflections != SurfaceMode::Off,
            }
    }
}

impl RenderSystem for Temporal {
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        // A stationary receiver can be shadowed by a moving off-screen caster.
        if self.enabled(r.config) {
            match self {
                Self::Shadow => {}
                Self::Direct if !r.config.local_shadows_enabled() => r.world_lights(),
                Self::Direct | Self::Reflection => r.occluder_revisions(),
            }
        }
    }

    fn is_enabled(&self, env: &RenderContext) -> bool {
        self.enabled(env.config)
            && (!matches!(self, Self::Shadow)
                || env.snapshot.scene.primary_shadow_light_idx < env.gpu_scene.active_light_count)
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = env.gpu_scene;
        let frame = env.frame_buffers();
        let t = &scene.targets;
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
        let mut visibility = [0; 2];
        let mut paths = [0; 2];
        let mut sample_stride = 1;
        let (pass, pipeline, names, source, image) = match self {
            Self::Shadow => {
                images.push(Image::all(bb.shadow_mask, Access::ShaderSampledRead));
                (
                    "TemporalShadow",
                    scene.pipelines.temporal_shadow,
                    ["ShadowHistoryA", "ShadowHistoryB"],
                    0,
                    rdg.image_info(bb.shadow_mask).sampled_slot,
                )
            }
            Self::Direct => {
                let Some(&StochasticDirect {
                    samples,
                    sample_stride: spacing,
                    visibility: tiles,
                }) = bb.get_custom::<StochasticDirect>()
                else {
                    return Ok(());
                };
                sample_stride = spacing;
                if let Some(tiles) = tiles {
                    visibility = tiles.read_pair(&mut buffers);
                }
                buffers.push((samples.id, Buffer::ComputeStorageRead));
                (
                    "TemporalDirect",
                    scene.pipelines.temporal_direct,
                    ["DirectHistoryA", "DirectHistoryB"],
                    samples.address,
                    0,
                )
            }
            Self::Reflection => {
                let Some(&SpecularSignal {
                    samples,
                    paths: path_data,
                    ..
                }) = bb.get_custom::<SpecularSignal>()
                else {
                    return Ok(());
                };
                if let Some(pair) = path_data {
                    paths = pair.read_pair(&mut buffers);
                }
                buffers.push((samples.id, Buffer::ComputeStorageRead));
                (
                    "TemporalReflections",
                    scene.pipelines.temporal_specular,
                    ["ReflectionHistoryA", "ReflectionHistoryB"],
                    samples.address,
                    0,
                )
            }
        };
        let record_bytes = if matches!(self, Self::Direct) {
            lighting_stride::DIRECT_RECORD
        } else {
            16
        };
        use engine_render_core::HistorySignal;
        let signal = match self {
            Self::Shadow => HistorySignal::Shadow,
            Self::Direct => HistorySignal::Direct,
            Self::Reflection => HistorySignal::Reflection,
        };
        let history = env.pixel_history(rdg, signal, names, record_bytes)?;
        history.declare(rdg, &mut buffers);
        let pc = Push {
            camera: frame.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            previous: history.previous_address(),
            current: history.current.address,
            source,
            visibility,
            paths,
            exitance: 0,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            image,
            sample_stride,
            _pad: 0,
            noise: scene.lighting_luts.blue_noise,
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
            Self::Shadow => bb.insert_custom(FilteredShadow(history.current)),
            Self::Direct => bb.insert_custom(DirectHistory(history.current)),
            Self::Reflection => bb.insert_custom(SpecularSignal {
                samples: history.current,
                temporal: true,
                paths: None,
            }),
        }
        Ok(())
    }
}

/// Temporal history holds resolved lobes before spatial filtering. Only
/// the spatial stage applies the correction to the renderer's HDR image.
struct DirectHistory(ComputeBuffer);
pub struct SpatialDirect;
impl RenderSystem for SpatialDirect {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.filter_direct_samples()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let (Some(DirectHistory(record)), Some(StochasticDirect { samples, .. })) = (
            bb.get_custom::<DirectHistory>(),
            bb.get_custom::<StochasticDirect>(),
        ) else {
            return Ok(());
        };
        let scene = env.gpu_scene;
        let t = &scene.targets;
        let exitance = bb.get_custom::<DiffuseExitance>();
        let pc = Push {
            camera: env.frame_buffers().camera_buf.device_address,
            exitance: exitance.map_or(0, |s| s.0.address),
            vis: t.vis64_buf.device_address,
            source: samples.address,
            current: record.address,
            image: rdg.image_info(bb.raw_direct).storage_slot,
            noise: scene.lighting_luts.blue_noise,
            ..Push::zeroed()
        };
        let visibility = rdg.track_buffer(t.vis64_buf.handle);
        let mut buffers = vec![
            (record.id, Buffer::ComputeStorageRead),
            (samples.id, Buffer::ComputeStorageRead),
            (visibility, Buffer::ComputeStorageRead),
        ];
        if let Some(s) = exitance {
            buffers.push((s.0.id, Buffer::ComputeStorageReadWrite));
        }
        rdg.add_system(
            "SpatialDirect",
            RdgQueue::Graphics,
            vec![Image::all(bb.raw_direct, Access::ComputeStorageReadWrite)],
            buffers,
            GpuCommand::compute(
                scene.pipelines.spatial_direct,
                &pc,
                [t.width.div_ceil(8), t.height.div_ceil(8), 1],
            ),
            false,
        );
        Ok(())
    }
}
