//! Reconstruct the two demodulated lobes, then add them to the exact
//! terms. Only the pre-spatial signal is eligible for reprojection.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer, DiffuseExitance, GpuCommand, GpuSystemGraph, HistorySignal, PixelHistory,
    RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage as Access,
    RenderBlackboard, RenderContext, RenderRequests, RenderSystem, layout::lighting_stride,
};

#[derive(Clone, Copy)]
pub(super) struct DirectSamples {
    pub samples: ComputeBuffer,
    pub history: PixelHistory,
    pub stride: u32,
}

pub(super) fn direct_history(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
) -> Result<Option<PixelHistory>> {
    if !env.config.filter_direct_samples() {
        return Ok(None);
    }
    env.pixel_history(
        rdg,
        HistorySignal::Direct,
        ["DirectHistoryA", "DirectHistoryB"],
        lighting_stride::DIRECT_RECORD,
    )
    .map(Some)
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FilterPush {
    camera: u64,
    vis: u64,
    previous: u64,
    current: u64,
    source: u64,
    exitance: u64,
    exposure: u64,
    gbuf: u32,
    motion: u32,
    image: u32,
    noise: u32,
    stride: u32,
    brdf: u32,
}
const _: () = assert!(size_of::<FilterPush>() == 80);

pub(crate) enum DirectFilter {
    Temporal,
    Spatial,
}
impl RenderSystem for DirectFilter {
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        if matches!(self, Self::Temporal) && r.config.filter_direct_samples() {
            if r.config.local_shadows_enabled() {
                r.occluder_revisions();
            } else {
                r.world_lights();
            }
        }
    }
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.filter_direct_samples()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
        let Some(&DirectSamples {
            samples,
            history,
            stride,
        }) = bb.get_custom::<DirectSamples>()
        else {
            // Another direct-light provider can supply complete HDR lighting.
            return Ok(());
        };
        let scene = env.gpu_scene;
        let frame = env.frame_buffers();
        let t = &scene.targets;
        let mut pc = FilterPush {
            camera: frame.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            current: history.current.address,
            gbuf: bb.gbuffer_slots(rdg),
            stride,
            noise: scene.lighting_luts.blue_noise,
            brdf: scene.lighting_luts.brdf,
            ..FilterPush::zeroed()
        };
        let mut images = vec![
            Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
            Image::all(bb.gbuf_albedo, Access::ShaderSampledRead),
        ];
        let mut buffers = vec![
            (rdg.track_buffer(t.vis64_buf.handle), Read),
            (rdg.track_buffer(t.surface_buf.handle), Read),
            (rdg.track_buffer(frame.vis_frame_buf.handle), Read),
            (rdg.track_buffer(scene.material_table_buf.handle), Read),
        ];
        if env.config.options.exposure.automatic() {
            let exp = engine_render_core::ExposureState::get(scene)?;
            buffers.push((rdg.track_buffer(exp.buffer.handle), Read));
            pc.exposure = exp.buffer.device_address;
        }
        let pipes = crate::pipelines::LightingPipelines::get(env)?;
        let (pass, pipeline) = match self {
            Self::Temporal => {
                images.push(Image::all(bb.motion_vectors, Access::ShaderSampledRead));
                buffers.extend([
                    (rdg.track_buffer(frame.world_light_grid.handle), Read),
                    (rdg.track_buffer(frame.feedback_buf.handle), Both),
                    (samples.id, Read),
                ]);
                history.declare(rdg, &mut buffers);
                pc.previous = history.previous_address();
                pc.motion = rdg.image_info(bb.motion_vectors).sampled_slot;
                pc.source = samples.address;
                ("TemporalDirect", pipes.temporal_direct)
            }
            Self::Spatial => {
                buffers.push((history.current.id, Read));
                if let Some(DiffuseExitance(output)) = bb.get_custom::<DiffuseExitance>() {
                    buffers.push((output.id, Both));
                    pc.exitance = output.address;
                }
                pc.image = rdg.image_info(bb.raw_direct).storage_slot;
                images.push(Image::all(bb.raw_direct, Access::ComputeStorageReadWrite));
                ("SpatialDirect", pipes.spatial_direct)
            }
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
        Ok(())
    }
}
