//! Lighting systems operate independently on render resources. Every lookup,
//! filter, cull and shading kernel declares its own GPU read/write set.

mod cache;
mod direct;
mod dispatch;
mod gi;
mod light_guide;
mod radiance;
mod world_grid;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};

pub use cache::LightingCache;
pub use direct::{
    DirectLighting, FilterLightVisibility, LightGrid, LightProposals, ResampleLocalLights,
};
pub use gi::{Gi12, ProbeRayPhases, ProbeRayQueue, ResampleProbeRays, ScreenProbeSeeds};
pub use light_guide::{LightGuide, WorldVisibility};
pub use radiance::RadianceCache;
pub use world_grid::{WorldLightGrid, WorldOccluders};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct SkyLutPush {
    camera_bda: u64,
    sky_sh_bda: u64,
    atmosphere_bda: u64,
    transmittance_s: u32,
    multiscatter_s: u32,
    skyview_s: u32,
    out_slot_u: u32,
    width: u32,
    height: u32,
}
const _: () = assert!(std::mem::size_of::<SkyLutPush>() == 48);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct GtaoPush {
    camera_bda: u64,
    vis64_bda: u64,
    gbuf_normal_slot: u32,
    in_gtao_slot: u32,
    out_gtao_slot: u32,
    half_w: u32,
    half_h: u32,
    full_w: u32,
    full_h: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<GtaoPush>() == 48);

#[derive(Clone, Copy)]
pub enum SkyLut {
    Clouds,
    Transmittance,
    MultiScatter,
    View,
    Aerial,
    Irradiance,
    Prefilter,
}
impl RenderSystem for SkyLut {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        match self {
            Self::Clouds => env.config.clouds_enabled(),
            _ => true,
        }
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use SkyLut::*;
        let p = &env.gpu_scene.pipelines;
        let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
        let (name, pipeline, output) = match self {
            Clouds => ("CloudField", p.cloud_field, Some(bb.cloud_field)),
            Transmittance => (
                "SkyAtmosphereTransmittanceLut",
                p.sky_transmittance,
                Some(bb.sky_transmittance),
            ),
            MultiScatter => (
                "SkyAtmosphereMultiScatterLut",
                p.sky_multiscatter,
                Some(bb.sky_multiscatter),
            ),
            View => ("SkyAtmosphereViewLut", p.sky_view, Some(bb.sky_view)),
            Aerial => (
                "SkyAtmosphereAerialPerspectiveLut",
                p.sky_aerial,
                Some(bb.sky_aerial),
            ),
            Irradiance => ("RealTimeSkyLightSHPass", p.sky_ibl_sh, None),
            Prefilter => (
                "RealTimeSkyLightPrefilterPass",
                p.sky_ibl_prefilter,
                Some(bb.sky_prefilter),
            ),
        };
        let mut images = Vec::with_capacity(3);
        let mut buffers = Vec::new();
        let mut input = |id, enabled| {
            if enabled {
                images.push(RdgImageAccess::all(id, RdgUsage::ShaderSampledRead));
                rdg.image_info(id).sampled_slot
            } else {
                0
            }
        };
        let transmittance_s = input(
            bb.sky_transmittance,
            matches!(self, MultiScatter | View | Aerial | Irradiance),
        );
        let multiscatter_s = input(bb.sky_multiscatter, matches!(self, View | Aerial));
        let skyview_s = input(bb.sky_view, matches!(self, Irradiance | Prefilter));
        if matches!(self, View | Aerial) {
            env.read_clouds(bb, &mut images);
        }
        if matches!(self, View | Aerial | Irradiance) {
            buffers.push((
                rdg.track_buffer(fb.lights_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
        let (out_slot_u, width, height, groups) = if let Some(id) = output {
            let usage = if matches!(self, Prefilter) {
                rdg.mark_external_output_with_usage(id, RdgUsage::ShaderSampledRead);
                RdgUsage::ComputeStorageReadWrite
            } else {
                RdgUsage::ComputeStorageWrite
            };
            images.push(RdgImageAccess::all(id, usage));
            let image = rdg.image_info(id);
            let (w, h) = (image.extent.width, image.extent.height);
            (image.storage_slot, w, h, [w.div_ceil(8), h.div_ceil(8), 1])
        } else {
            buffers.push((
                rdg.track_buffer(env.gpu_scene.sky_sh_buf.handle),
                RdgBufferUsage::ComputeStorageWrite,
            ));
            (0, 64, 1, [1; 3])
        };
        let pc = SkyLutPush {
            camera_bda: fb.camera_buf.device_address,
            sky_sh_bda: env.gpu_scene.sky_sh_buf.device_address,
            atmosphere_bda: fb.atmosphere_buf.device_address,
            transmittance_s,
            multiscatter_s,
            skyview_s,
            out_slot_u,
            width,
            height,
        };
        rdg.add_system(
            name,
            RdgQueue::AsyncCompute,
            images,
            buffers,
            GpuCommand::Compute {
                pipeline,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups,
            },
            false,
        );
        Ok(())
    }
}

pub enum Gtao {
    Sample,
    Bilateral,
}
impl RenderSystem for Gtao {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let t = &env.gpu_scene.targets;
        let mut images = vec![RdgImageAccess::all(
            bb.gbuf_normal,
            RdgUsage::ShaderSampledRead,
        )];
        let (name, pipeline, in_gtao_slot, out) = match self {
            Self::Sample => (
                "HalfResHzbGtaoPass",
                env.gpu_scene.pipelines.gtao,
                0,
                bb.gtao_raw,
            ),
            Self::Bilateral => {
                images.push(RdgImageAccess::all(
                    bb.gtao_raw,
                    RdgUsage::ShaderSampledRead,
                ));
                (
                    "HalfResGtaoBilateralBlurPass",
                    env.gpu_scene.pipelines.gtao_blur,
                    rdg.image_info(bb.gtao_raw).sampled_slot,
                    bb.gtao_filtered,
                )
            }
        };
        images.push(RdgImageAccess::all(out, RdgUsage::ComputeStorageWrite));
        let vis = rdg.track_buffer(t.vis64_buf.handle);
        let target = rdg.image_info(out);
        let (half_w, half_h) = (target.extent.width, target.extent.height);
        let pc = GtaoPush {
            camera_bda: env.gpu_scene.frame_bufs[env.frame_slot]
                .camera_buf
                .device_address,
            vis64_bda: t.vis64_buf.device_address,
            gbuf_normal_slot: rdg.image_info(bb.gbuf_normal).sampled_slot,
            in_gtao_slot,
            out_gtao_slot: target.storage_slot,
            half_w,
            half_h,
            full_w: t.width,
            full_h: t.height,
            _pad0: 0,
        };
        rdg.add_system(
            name,
            RdgQueue::AsyncCompute,
            images,
            vec![(vis, RdgBufferUsage::ComputeStorageRead)],
            GpuCommand::Compute {
                pipeline,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [half_w.div_ceil(8), half_h.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}
