//! Reconstruct the two demodulated lobes, then add them to the exact
//! terms. Only the pre-spatial signal is eligible for reprojection.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer, DiffuseExitance, GpuCommand, GpuSystemGraph, HistorySignal, PixelHistory,
    RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage as Access,
    RenderBlackboard, RenderContext, RenderRequests, RenderSystem, buf,
};

#[derive(Clone, Copy)]
pub(super) struct DirectSamples {
    pub samples: Option<ComputeBuffer>,
    pub history: PixelHistory,
    pub stride: u32,
    pub has_local: bool,
}

impl engine_render_core::BlackboardSlot for DirectSamples {
    type Product = engine_render_core::prod::StochasticDirect;
    type Value = Self;
}

pub(super) fn direct_history(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
) -> Result<Option<PixelHistory>> {
    if !env.config.filter_direct_samples() {
        return Ok(None);
    }
    env.pixel_history_typed(rdg, HistorySignal::Direct, buf::DIRECT_HISTORY)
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
    io_slot: u32,
    stride: u32,
    brdf: u32,
}
engine_render_core::assert_push_abi!(FilterPush =>
    crate::pipelines::shaders::TEMPORAL_DIRECT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::SPATIAL_DIRECT_COMP_PUSH_BYTES,
);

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
            has_local,
        }) = bb.slot::<DirectSamples>()
        else {
            // Another direct-light provider can supply complete HDR lighting.
            return Ok(());
        };
        let scene = env.gpu_scene;
        let frame = env.frame_buffers();
        let t = &scene.viewport.targets;
        let mut pc = FilterPush {
            camera: frame.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            current: history.current.address,
            gbuf: bb.gbuffer_slots(rdg),
            stride,
            brdf: scene.shared.lighting_luts.brdf,
            ..FilterPush::zeroed()
        };
        let mut images = vec![
            Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
            Image::all(bb.gbuf_albedo, Access::ShaderSampledRead),
        ];
        let mut buffers = vec![
            (rdg.track_buffer(frame.camera_buf.handle), Read),
            (rdg.track_buffer(t.vis64_buf.handle), Read),
            (rdg.track_buffer(t.surface_buf.handle), Read),
            (rdg.track_buffer(frame.vis_frame_buf.handle), Read),
            (
                rdg.track_buffer(scene.world.material_table_buf.handle),
                Read,
            ),
        ];
        pc.exposure = env.read_exposure(rdg, &mut buffers)?;
        let pipes = crate::pipelines::DirectPipelines::get(env)?;
        let groups = if has_local {
            [t.width.div_ceil(8), t.height.div_ceil(8), 1]
        } else {
            [1, 1, 1]
        };
        let (pass, pipeline) = match self {
            Self::Temporal => {
                images.push(Image::all(bb.motion_vectors, Access::ShaderSampledRead));
                buffers.extend([
                    (rdg.track_buffer(frame.world_light_grid.handle), Read),
                    (
                        rdg.track_buffer(frame.feedback_buf.handle),
                        Buffer::ComputeAtomicOverlap,
                    ),
                ]);
                if let Some(samples) = samples {
                    buffers.push((samples.id, Read));
                    pc.source = samples.address;
                }
                history.declare(rdg, &mut buffers);
                pc.previous = history.previous_address();
                pc.io_slot = rdg.image_info(bb.motion_vectors).sampled_slot;
                ("TemporalDirect", pipes.temporal_direct)
            }
            Self::Spatial => {
                buffers.push((history.current.id, Read));
                if let Some(DiffuseExitance(output)) = bb.slot::<DiffuseExitance>() {
                    buffers.push((output.id, Both));
                    pc.exitance = output.address;
                }
                pc.io_slot = rdg.image_info(bb.raw_direct).storage_slot;
                if !has_local {
                    pc.stride = 0;
                }
                images.push(Image::all(bb.raw_direct, Access::ComputeStorageReadWrite));
                ("SpatialDirect", pipes.spatial_direct)
            }
        };
        rdg.add_system(
            pass,
            RdgQueue::Graphics,
            images,
            buffers,
            GpuCommand::compute(pipeline, &pc, groups),
            false,
        );
        Ok(())
    }
}
