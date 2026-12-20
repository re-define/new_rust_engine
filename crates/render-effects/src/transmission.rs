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
    lighting: u32,
    normal: u32,
    albedo: u32,
    sky: u32,
    brdf: u32,
    output: u32,
    width: u32,
    height: u32,
}
const _: () = assert!(std::mem::size_of::<Push>() == 72);

pub(crate) struct Transmission;
impl RenderSystem for Transmission {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.transmission != SurfaceMode::Off && env.gpu_scene.has_transmission()
    }
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        if r.config.options.transmission == SurfaceMode::Hybrid && r.scene.has_transmission() {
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
        let targets = &scene.targets;
        let frame = env.frame_buffers();
        let tlas = if env.config.options.transmission == SurfaceMode::Hybrid {
            scene.rays.surface()
        } else {
            0
        };
        let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
        let (width, height) = (targets.width, targets.height);
        let pc = Push {
            camera: frame.camera_buf.device_address,
            visibility: targets.vis64_buf.device_address,
            tlas,
            bindings: scene.rays.bindings,
            sky_sh: sky.sky_sh_bda,
            lighting: rdg.image_info(bb.resolved_lighting).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            sky: rdg.image_info(sky.prefilter).sampled_slot,
            brdf: scene.lighting_luts.brdf,
            output: rdg.image_info(bb.reflections).storage_slot,
            width,
            height,
        };
        let mut images = vec![Image::all(bb.reflections, Access::ComputeStorageWrite)];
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
        let pipes = crate::pipelines::EffectsPipelines::get(env)?;
        let groups = [width.div_ceil(8), height.div_ceil(8), 1];
        let (name, pipeline) = if tlas != 0 {
            env.secondary_reads(rdg, &mut buffers);
            ("HybridTransmission", pipes.transmission_rt)
        } else {
            buffers.push((
                rdg.track_buffer(scene.material_table_buf.handle),
                Buffer::ComputeStorageRead,
            ));
            ("ScreenTransmission", pipes.transmission)
        };
        let cmd = DispatchSize::Groups(groups).command(pipeline, &pc, tlas != 0);
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        std::mem::swap(&mut bb.resolved_lighting, &mut bb.reflections);
        Ok(())
    }
}
