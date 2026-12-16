//! Refract the already lit first surface. A sheet and its background have
//! different velocities, so mark the result reactive for the final TAA pass.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSceneCache, GpuSystemGraph, RdgBufferUsage as Buffer, RdgImageAccess as Image,
    RdgQueue, RdgUsage as Access, RenderBlackboard, RenderContext, RenderOptions, RenderSystem,
    SurfaceMode,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Push {
    camera: u64,
    visibility: u64,
    tlas: u64,
    bindings: u64,
    lights: u64,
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
const _: () = assert!(std::mem::size_of::<Push>() == 80);

pub struct Transmission;
impl RenderSystem for Transmission {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.transmission != SurfaceMode::Off && env.gpu_scene.has_transmission()
    }
    fn uses_surface_queries(&self, options: &RenderOptions, scene: &GpuSceneCache) -> bool {
        options.transmission == SurfaceMode::Hybrid && scene.has_transmission()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = env.gpu_scene;
        let targets = &scene.targets;
        let frame = &scene.frame_bufs[env.frame_slot];
        let tlas = if self.uses_surface_queries(&env.config.options, scene) {
            scene.rays.surface()
        } else {
            0
        };
        let (width, height) = (targets.width, targets.height);
        let pc = Push {
            camera: frame.camera_buf.device_address,
            visibility: targets.vis64_buf.device_address,
            tlas,
            bindings: scene.rays.bindings,
            lights: frame.lights_buf.device_address,
            sky_sh: scene.sky_sh_buf.device_address,
            lighting: rdg.image_info(bb.resolved_lighting).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            sky: rdg.image_info(bb.sky_prefilter).sampled_slot,
            brdf: scene.brdf_lut_slot,
            output: rdg.image_info(bb.reflections).storage_slot,
            width,
            height,
        };
        let mut images = vec![Image::all(bb.reflections, Access::ComputeStorageWrite)];
        for input in [
            bb.resolved_lighting,
            bb.gbuf_normal,
            bb.gbuf_albedo,
            bb.sky_prefilter,
        ] {
            images.push(Image::all(input, Access::ShaderSampledRead));
        }
        let mut buffers = vec![];
        for b in [&targets.vis64_buf, &targets.surface_buf] {
            buffers.push((rdg.track_buffer(b.handle), Buffer::ComputeStorageRead));
        }
        env.read_clouds(bb, &mut images);
        buffers.push((
            rdg.track_buffer(scene.sky_sh_buf.handle),
            Buffer::ComputeStorageRead,
        ));
        let groups = [width.div_ceil(8), height.div_ceil(8), 1];
        let push_constants = bytemuck::bytes_of(&pc).to_vec();
        let (name, cmd) = if tlas != 0 {
            scene.secondary_reads(rdg, env.frame_slot, &mut buffers);

            (
                "HybridTransmission",
                GpuCommand::RayQuery {
                    pipeline: scene.pipelines.transmission_rt,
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
                "ScreenTransmission",
                GpuCommand::Compute {
                    pipeline: scene.pipelines.transmission,
                    push_constants,
                    groups,
                },
            )
        };
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        std::mem::swap(&mut bb.resolved_lighting, &mut bb.reflections);
        Ok(())
    }
}
