//! Refract the already lit first surface. A sheet and its background have
//! different velocities, so mark the result reactive for the final TAA pass.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    BlackboardSlot, ComputeBuffer, DispatchSize, GpuSystemGraph, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage as Access, RenderBlackboard, RenderContext,
    RenderRequests, RenderSystem, SurfaceMode, prod,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Push {
    camera: u64,
    visibility: u64,
    tlas: u64,
    bindings: u64,
    sky_sh: u64,
    queue: u64,
    lighting: u32,
    normal: u32,
    albedo: u32,
    sky: u32,
    brdf: u32,
    output: u32,
    width: u32,
    height: u32,
}
engine_render_core::assert_push_abi!(Push =>
    crate::pipelines::shaders::TRANSMISSION_COMP_PUSH_BYTES,
    crate::pipelines::shaders::TRANSMISSION_CLASSIFY_COMP_PUSH_BYTES,
    crate::pipelines::shaders::TRANSMISSION_RT_COMP_PUSH_BYTES,
);

struct TransmissionWorkState;

impl BlackboardSlot for TransmissionWorkState {
    type Product = prod::TransmissionWork;
    type Value = ComputeBuffer;
}

pub(crate) enum Transmission {
    Classify,
    Trace,
}
impl RenderSystem for Transmission {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        match self {
            Self::Classify => {
                env.config.options.transmission == SurfaceMode::Hybrid
                    && env.gpu_scene.has_transmission()
                    && env.gpu_scene.world.rays.surface() != 0
            }
            Self::Trace => {
                env.config.options.transmission != SurfaceMode::Off
                    && env.gpu_scene.has_transmission()
            }
        }
    }
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        if matches!(self, Self::Trace)
            && r.config.options.transmission == SurfaceMode::Hybrid
            && r.scene.has_transmission()
        {
            r.surface_queries();
        }
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = env.gpu_scene;
        let targets = &scene.viewport.targets;
        let frame = env.frame_buffers();
        let (width, height) = (targets.width, targets.height);
        let pipes = crate::pipelines::TransmissionPipelines::get(env)?;
        let groups = [width.div_ceil(8), height.div_ceil(8), 1];

        if matches!(self, Self::Classify) {
            return classify(env, rdg, bb, pipes.transmission_classify);
        }

        let tlas = if env.config.options.transmission == SurfaceMode::Hybrid {
            scene.world.rays.surface()
        } else {
            0
        };
        let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
        let mut pc = Push {
            camera: frame.camera_buf.device_address,
            visibility: targets.vis64_buf.device_address,
            tlas,
            bindings: scene.world.rays.bindings,
            sky_sh: sky.sky_sh_bda,
            queue: 0,
            lighting: rdg.image_info(bb.resolved_lighting).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            sky: rdg.image_info(sky.prefilter).sampled_slot,
            brdf: scene.shared.lighting_luts.brdf,
            output: rdg.image_info(bb.resolved_lighting).storage_slot,
            width,
            height,
        };
        if tlas != 0 {
            let work = bb.require_slot::<TransmissionWorkState>()?;
            pc.queue = work.address;
            // In-place glass update on `bb.resolved_lighting`: opaque pixels are untouched!
            pc.lighting = u32::MAX;

            // Stage 2: Trace hardware refraction exclusively on compacted glass pixels,
            // reading opaque background pixels & writing glass pixels in-place (disjoint sets!).
            let mut trace_images = vec![Image::all(
                bb.resolved_lighting,
                Access::ComputeStorageReadWrite,
            )];
            for input in [bb.gbuf_normal, bb.gbuf_albedo, sky.prefilter] {
                trace_images.push(Image::all(input, Access::ShaderSampledRead));
            }
            env.read_clouds(bb, &mut trace_images);
            let mut trace_buffers = vec![
                (
                    rdg.track_buffer(frame.camera_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (
                    rdg.track_buffer(frame.atmosphere_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (work.id, Buffer::ComputeStorageRead),
                (
                    rdg.track_buffer(targets.vis64_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (
                    rdg.track_buffer(targets.surface_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (sky.sky_sh_id, Buffer::ComputeStorageRead),
            ];
            env.secondary_reads(rdg, &mut trace_buffers);
            rdg.add_system(
                "HybridTransmission",
                RdgQueue::Graphics,
                trace_images,
                trace_buffers,
                DispatchSize::indirect(work.id).command(pipes.transmission_rt, &pc, true),
                false,
            );
            return Ok(());
        }

        let lighting = bb.resolved_lighting;
        let scratch = bb
            .slot_mut::<engine_render_core::ReflectionScratchSlot>()
            .ok_or_else(|| anyhow::anyhow!("missing reflection scratch target for transmission"))?;
        let refl_scratch = std::mem::replace(&mut scratch.0, lighting);
        pc.output = rdg.image_info(refl_scratch).storage_slot;
        let images = vec![
            Image::all(refl_scratch, Access::ComputeStorageWrite),
            Image::all(bb.resolved_lighting, Access::ShaderSampledRead),
            Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
            Image::all(bb.gbuf_albedo, Access::ShaderSampledRead),
            Image::all(sky.prefilter, Access::ShaderSampledRead),
        ];
        let buffers = vec![
            (
                rdg.track_buffer(frame.camera_buf.handle),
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
            (
                rdg.track_buffer(scene.world.material_table_buf.handle),
                Buffer::ComputeStorageRead,
            ),
        ];
        let cmd = DispatchSize::Groups(groups).command(pipes.transmission, &pc, false);
        rdg.add_system(
            "ScreenTransmission",
            RdgQueue::Graphics,
            images,
            buffers,
            cmd,
            false,
        );
        bb.resolved_lighting = refl_scratch;
        Ok(())
    }
}

/// Compact transparent pixels on AsyncCompute independently of direct lighting.
fn classify(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    pipeline: engine_rhi::PipelineHandle,
) -> Result<()> {
    let scene = env.gpu_scene;
    let targets = &scene.viewport.targets;
    let (width, height) = (targets.width, targets.height);
    let groups = [width.div_ceil(8), height.div_ceil(8), 1];
    let work = env.transient_queue_bytes(
        rdg,
        engine_render_core::buf::TRANSMISSION_WORK,
        16 + u64::from(width) * u64::from(height) * 4,
    )?;
    let pc = Push {
        camera: env.frame_buffers().camera_buf.device_address,
        visibility: targets.vis64_buf.device_address,
        queue: work.address,
        normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
        width,
        height,
        ..Push::zeroed()
    };
    env.reset_indirect_queues(
        rdg,
        "ResetTransmissionWork",
        RdgQueue::AsyncCompute,
        &[work],
    )?;
    let classify_images = vec![Image::all(bb.gbuf_normal, Access::ShaderSampledRead)];
    let classify_buffers = vec![
        (
            rdg.track_buffer(env.frame_buffers().camera_buf.handle),
            Buffer::ComputeStorageRead,
        ),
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
        "TransmissionClassify",
        RdgQueue::AsyncCompute,
        classify_images,
        classify_buffers,
        DispatchSize::Groups(groups).command(pipeline, &pc, false),
        false,
    );
    bb.insert_slot::<TransmissionWorkState>(work);
    Ok(())
}
