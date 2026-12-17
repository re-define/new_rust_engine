//! Optional world-space gather. The shared probe scheduler publishes a
//! field atlas. Interpolate per 2x2 footprint, then resolve at full size.
use crate::{gi::diffuse_guide, radiance::FieldAtlas};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer,
    DispatchSize::Groups,
    GpuSystemGraph, HistorySignal, IndirectMode, LightingCacheFrame, RadianceMode,
    RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage, RenderBlackboard,
    RenderContext, RenderRequests, RenderSystem,
    layout::{
        draw_flags::{FIELD_GATHER_STRIDE, FIELD_MARK_STRIDE},
        lighting_stride,
    },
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
    history: u32,
}
const _: () =
    assert!(size_of::<FieldPush>() == 80 && FIELD_GATHER_STRIDE == 2 && FIELD_MARK_STRIDE == 4);

#[derive(Clone, Copy)]
struct FieldSamples(ComputeBuffer);

#[derive(Clone, Copy)]
pub enum IrradianceField {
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
        env.config.options.indirect == IndirectMode::Irradiance && env.gpu_scene.rays.surface() != 0
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Buffer::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        let atlas = *bb
            .get_custom::<FieldAtlas>()
            .context("irradiance atlas publication")?;
        if matches!(self, Self::Integrate | Self::Occlusion) {
            atlas.finish(env, rdg, matches!(self, Self::Occlusion));
            return Ok(());
        }
        let scene = &env.gpu_scene;
        let t = &scene.targets;
        let pipes = &scene.pipelines;
        let f = env.frame_buffers();
        let mut pc = FieldPush {
            camera: f.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            data: atlas.data.address,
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
            (atlas.data.id, Read),
            (rdg.track_buffer(t.vis64_buf.handle), Read),
            (rdg.track_buffer(t.surface_buf.handle), Read),
            (rdg.track_buffer(scene.material_table_buf.handle), Read),
        ];
        let (name, kernel, w, h) = if matches!(self, Self::Interpolate) {
            let w = t.width.div_ceil(FIELD_GATHER_STRIDE);
            let h = t.height.div_ceil(FIELD_GATHER_STRIDE);
            let samples = env.compute_buffer(
                rdg,
                "IrradianceSamples",
                u64::from(w) * u64::from(h) * lighting_stride::FIELD_SAMPLE,
            )?;
            pc.samples = samples.address;
            buffers.push((samples.id, Write));
            bb.insert_custom(FieldSamples(samples));
            ("IrradianceInterpolate", pipes.field_interpolate, w, h)
        } else {
            let samples = bb
                .get_custom::<FieldSamples>()
                .context("irradiance interpolation")?
                .0;
            pc.samples = samples.address;
            pc.indirect = rdg.image_info(bb.raw_indirect).storage_slot;
            buffers.extend([
                (samples.id, Read),
                (rdg.track_buffer(f.world_light_grid.handle), Read),
                (rdg.track_buffer(f.feedback_buf.handle), Both),
            ]);
            if let Some(world) = bb.get_custom::<LightingCacheFrame>() {
                pc.cache = world.cache.address;
                buffers.push((world.cache.id, Read));
            }
            pc.guide = diffuse_guide(env, rdg, bb, &mut buffers)?;
            if env.config.integrate_probes() {
                let pixels = env.pixel_history(
                    rdg,
                    HistorySignal::Indirect,
                    ["FieldPixelsA", "FieldPixelsB"],
                    16,
                )?;
                pixels.declare(rdg, &mut buffers);
                pc.history_src = pixels.previous_address();
                pc.history_dst = pixels.current.address;
                pc.history = 1 + u32::from(pixels.previous.is_some());
            }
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
