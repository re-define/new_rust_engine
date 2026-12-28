//! Refract the already lit first surface. A sheet and its background have
//! different velocities, so mark the result reactive for the final TAA pass.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DispatchSize, GpuSystemGraph, RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue,
    RdgUsage as Access, RenderBlackboard, RenderContext, RenderRequests, RenderSystem, SurfaceMode,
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

#[derive(Clone, Copy)]
struct TransmissionWorkState {
    work: engine_render_core::ComputeBuffer,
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

        // Stage 1 (decoupled AsyncCompute): Compact clear-medium glass pixels from GBuffer + Vis64
        // concurrently with Direct Lighting & GI (zero ResolvedLighting dependency!).
        if matches!(self, Self::Classify) {
            let work = env.transient_queue_bytes(
                rdg,
                engine_render_core::buf::TRANSMISSION_WORK,
                16 + u64::from(width) * u64::from(height) * 4,
            )?;
            let pc = Push {
                camera: frame.camera_buf.device_address,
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
                DispatchSize::Groups(groups).command(pipes.transmission_classify, &pc, false),
                false,
            );
            bb.insert_custom(TransmissionWorkState { work });
            return Ok(());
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
            output: if tlas != 0 {
                rdg.image_info(bb.resolved_lighting).storage_slot
            } else {
                rdg.image_info(bb.require_slot::<engine_render_core::ReflectionScratchSlot>()?.0)
                    .storage_slot
            },
            width,
            height,
        };
        if tlas != 0 {
            let work = bb
                .get_custom::<TransmissionWorkState>()
                .expect("TransmissionClassify must run before Transmission in hybrid mode")
                .work;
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
                (work.id, Buffer::ComputeStorageRead),
                (
                    rdg.track_buffer(targets.vis64_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (
                    rdg.track_buffer(targets.surface_buf.handle),
                    Buffer::ComputeStorageRead,
                ),
                (
                    rdg.track_buffer(sky.sky_sh_handle),
                    Buffer::ComputeStorageRead,
                ),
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

        let refl_scratch = bb
            .require_slot::<engine_render_core::ReflectionScratchSlot>()?
            .0;
        let mut images = vec![Image::all(refl_scratch, Access::ComputeStorageWrite)];
        for input in [
            bb.resolved_lighting,
            bb.gbuf_normal,
            bb.gbuf_albedo,
            sky.prefilter,
        ] {
            images.push(Image::all(input, Access::ShaderSampledRead));
        }
        let mut buffers = vec![];
        for b in [&targets.vis64_buf, &targets.surface_buf] {
            buffers.push((rdg.track_buffer(b.handle), Buffer::ComputeStorageRead));
        }
        env.read_clouds(bb, &mut images);
        buffers.push((
            rdg.track_buffer(sky.sky_sh_handle),
            Buffer::ComputeStorageRead,
        ));
        buffers.push((
            rdg.track_buffer(scene.world.material_table_buf.handle),
            Buffer::ComputeStorageRead,
        ));
        let cmd = DispatchSize::Groups(groups).command(pipes.transmission, &pc, false);
        rdg.add_system(
            "ScreenTransmission",
            RdgQueue::Graphics,
            images,
            buffers,
            cmd,
            false,
        );
        let prev = bb.resolved_lighting;
        bb.resolved_lighting = refl_scratch;
        if let Some(slot) = bb.slot_mut::<engine_render_core::ReflectionScratchSlot>() {
            slot.0 = prev;
        }
        Ok(())
    }
}
