//! Screen-visible radiance for glossy surfaces before atmospheric compositing.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage, ReflectionMode,
    RenderBlackboard, RenderContext, RenderSystem,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Push {
    camera: u64,
    visibility: u64,
    lighting: u32,
    normal: u32,
    albedo: u32,
    sky: u32,
    brdf: u32,
    output: u32,
    width: u32,
    height: u32,
}
const _: () = assert!(std::mem::size_of::<Push>() == 48);

pub struct ScreenReflections;
impl RenderSystem for ScreenReflections {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        if env.config.options.reflections == ReflectionMode::Off {
            return Ok(());
        }
        let scene = &env.gpu_scene;
        let targets = &scene.targets;
        let frame = &scene.frame_bufs[env.frame_slot % engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT];
        let visibility = rdg.track_buffer(targets.vis64_buf.handle);
        let pc = Push {
            camera: frame.camera_buf.device_address,
            visibility: targets.vis64_buf.device_address,
            lighting: rdg.image_info(bb.resolved_lighting).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            sky: rdg.image_info(bb.sky_prefilter).sampled_slot,
            brdf: scene.brdf_lut_slot,
            output: rdg.image_info(bb.reflections).storage_slot,
            width: targets.width,
            height: targets.height,
        };
        rdg.add_system(
            "ScreenReflectionsPass",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::all(bb.resolved_lighting, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(bb.gbuf_albedo, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(bb.sky_prefilter, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(bb.reflections, RdgUsage::ComputeStorageWrite),
            ],
            vec![(visibility, RdgBufferUsage::ComputeStorageRead)],
            GpuCommand::Compute {
                pipeline: scene.pipelines.reflections,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [pc.width.div_ceil(8), pc.height.div_ceil(8), 1],
            },
            false,
        );
        // A disabled provider leaves the denoised source in place. All following
        // systems consume the resolved lighting handle through the blackboard.
        bb.resolved_lighting = bb.reflections;
        Ok(())
    }
}
