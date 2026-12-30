//! Optional world-space gather. The shared probe scheduler publishes a
//! field atlas. Interpolate per 2x2 footprint, then resolve at full size.
use crate::{gi::diffuse_guide, radiance::FieldAtlas};
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer,
    DispatchSize::Groups,
    GpuSystemGraph, HistorySignal, IndirectMode, LightingCacheFrame, RadianceMode,
    RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage, RenderBlackboard,
    RenderContext, RenderRequests, RenderSystem,
    layout::draw_flags::{FIELD_GATHER_STRIDE, FIELD_MARK_STRIDE},
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FieldPush {
    camera: u64,
    vis: u64,
    data: u64,
    samples: u64,
    cache: u64,
    history_src: u64,
    history_dst: u64,
    guide: u64,
    gbuf: u32,
    motion: u32,
    indirect: u32,
    noise: u32,
}
engine_render_core::assert_push_abi!(FieldPush =>
    crate::pipelines::shaders::FIELD_INTERPOLATE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_RESOLVE_COMP_PUSH_BYTES,
);
const _: () = assert!(FIELD_GATHER_STRIDE == 2 && FIELD_MARK_STRIDE == 4);

#[derive(Clone, Copy)]
struct FieldSamples(ComputeBuffer);

impl engine_render_core::BlackboardSlot for FieldSamples {
    type Product = engine_render_core::prod::FieldSamples;
    type Value = Self;
}

#[derive(Clone, Copy)]
pub(crate) enum IrradianceField {
    Integrate,
    Occlusion,
    Interpolate,
    Resolve,
}
impl RenderSystem for IrradianceField {
    fn request_resources(&self, requests: &mut RenderRequests<'_>) {
        if matches!(self, Self::Integrate)
            && requests.config.options.indirect == IndirectMode::Irradiance
        {
            requests.surface_queries();
            requests.occluder_revisions();
            requests.diffuse_exitance();
            // This provider owns its own probe volume. Only request the
            // shared surface layer. Reflections may request a second volume.
            if matches!(
                requests.config.options.radiance_cache,
                RadianceMode::Auto | RadianceMode::World
            ) {
                requests.lighting_cache(RadianceMode::World);
            }
        }
    }

    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.indirect == IndirectMode::Irradiance
            && env.gpu_scene.world.rays.surface() != 0
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Buffer::{ComputeStorageRead as Read, ComputeStorageWrite as Write};
        let atlas = *bb.require_slot::<FieldAtlas>()?;
        if matches!(self, Self::Integrate | Self::Occlusion) {
            atlas.finish(env, rdg, matches!(self, Self::Occlusion))?;
            return Ok(());
        }
        let scene = &env.gpu_scene;
        let t = &scene.viewport.targets;
        let pipes = crate::pipelines::IrradianceFieldPipelines::get(env)?;
        let f = env.frame_buffers();
        let mut pc = FieldPush {
            camera: f.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            data: atlas.data.address,
            noise: scene.shared.lighting_luts.blue_noise,
            gbuf: bb.gbuffer_slots(rdg),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            ..FieldPush::zeroed()
        };
        let mut images = vec![
            Image::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead),
            Image::all(bb.gbuf_albedo, RdgUsage::ShaderSampledRead),
            Image::all(bb.motion_vectors, RdgUsage::ShaderSampledRead),
        ];
        let mut buffers = vec![
            (rdg.track_buffer(f.camera_buf.handle), Read),
            (rdg.track_buffer(f.vis_frame_buf.handle), Read),
            (atlas.data.id, Read),
            (rdg.track_buffer(t.vis64_buf.handle), Read),
            (rdg.track_buffer(t.surface_buf.handle), Read),
            (
                rdg.track_buffer(scene.world.material_table_buf.handle),
                Read,
            ),
        ];
        let (name, kernel, w, h) = if matches!(self, Self::Interpolate) {
            let w = t.width.div_ceil(FIELD_GATHER_STRIDE);
            let h = t.height.div_ceil(FIELD_GATHER_STRIDE);
            let samples = env.transient_buffer_typed(
                rdg,
                engine_render_core::buf::IRRADIANCE_SAMPLES,
                u64::from(w) * u64::from(h),
            )?;
            pc.samples = samples.address;
            buffers.push((samples.id, Write));
            bb.insert_slot::<FieldSamples>(FieldSamples(samples));
            ("IrradianceInterpolate", pipes.field_interpolate, w, h)
        } else {
            let samples = bb.require_slot::<FieldSamples>()?.0;
            pc.samples = samples.address;
            pc.indirect = rdg.image_info(bb.raw_indirect).storage_slot;
            buffers.extend([
                (samples.id, Read),
                (rdg.track_buffer(f.world_light_grid.handle), Read),
                (
                    rdg.track_buffer(f.feedback_buf.handle),
                    Buffer::ComputeAtomicOverlap,
                ),
            ]);
            if let Some(world) = bb.slot::<LightingCacheFrame>() {
                pc.cache = world.cache.address;
                buffers.push((world.cache.id, Read));
                buffers.push(crate::sky_sh_read(env, rdg, bb)?);
            }
            pc.guide = diffuse_guide(env, rdg, bb, &mut buffers)?;
            let pixels = env.pixel_history_typed(
                rdg,
                HistorySignal::Indirect,
                engine_render_core::buf::FIELD_PIXELS,
            )?;
            pixels.declare(rdg, &mut buffers);
            pc.history_src = pixels.previous_address();
            pc.history_dst = pixels.current.address;
            images.push(Image::all(
                bb.raw_indirect,
                RdgUsage::ComputeStorageReadWrite,
            ));
            ("IrradianceResolve", pipes.field_resolve, t.width, t.height)
        };
        let cmd = Groups([w.div_ceil(8), h.div_ceil(8), 1]).command(kernel, &pc, false);
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        Ok(())
    }
}
