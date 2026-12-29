//! Lighting systems operate independently on render resources. Every lookup,
//! filter, cull and shading kernel declares its own GPU read/write set.

mod pipelines;
mod schedule;
pub use schedule::{add_direct_systems, add_environment_systems, add_indirect_systems};
mod cache;
mod direct;
mod gi;
mod light_grid;
pub use light_grid::{LIGHT_GRID_CULL_SPIRV, LightGrid, LightGridPush};
mod irradiance;
mod radiance;
mod world_grid;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};

use cache::LightingCache;
pub use direct::DirectLighting;
use direct::FilterLightVisibility;
use gi::{Gi12, ScreenBrdf};
use irradiance::IrradianceField;
use radiance::ProbeUpdate;
use world_grid::{WorldLightGrid, WorldOccluders};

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
engine_render_core::assert_push_abi!(SkyLutPush =>
    pipelines::shaders::SKY_TRANSMITTANCE_COMP_PUSH_BYTES,
    pipelines::shaders::SKY_MULTISCATTER_COMP_PUSH_BYTES,
    pipelines::shaders::CLOUD_FIELD_COMP_PUSH_BYTES,
    pipelines::shaders::SKY_VIEW_COMP_PUSH_BYTES,
    pipelines::shaders::SKY_AERIAL_COMP_PUSH_BYTES,
    pipelines::shaders::SKY_IBL_SH_COMP_PUSH_BYTES,
    pipelines::shaders::SKY_IBL_PREFILTER_COMP_PUSH_BYTES,
);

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
engine_render_core::assert_push_abi!(GtaoPush =>
    pipelines::shaders::GTAO_COMP_PUSH_BYTES,
    pipelines::shaders::GTAO_BLUR_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy)]
pub(crate) enum SkyLut {
    Clouds,
    Transmittance,
    MultiScatter,
    View,
    Aerial,
    Irradiance,
    Prefilter,
}
impl SkyLut {
    fn cloud_coverage_bits(config: &engine_render_core::RenderConfig) -> u32 {
        match config.options.clouds {
            engine_render_core::CloudMode::Clear => 0.0f32.to_bits(),
            engine_render_core::CloudMode::Overcast => 1.0f32.to_bits(),
            engine_render_core::CloudMode::Scene => config.atmosphere.cloud_layer[2].to_bits(),
        }
    }

    // Clear-sky integration still reads the ground altitude and the night glow.
    fn clear_atmosphere_bits(a: &engine_render_core::GpuAtmosphereParams) -> [u32; 5] {
        [
            a.atmosphere_globals[0],
            a.horizon_haze[3],
            a.aerial_and_airglow[0],
            a.aerial_and_airglow[1],
            a.aerial_and_airglow[2],
        ]
        .map(f32::to_bits)
    }

    fn mark_recorded(self, env: &RenderContext) -> Result<()> {
        use SkyLut::*;
        let state = || engine_render_core::SkyState::get(env.gpu_scene);
        match self {
            Clouds => {
                state()?.dynamic_cache.lock().unwrap().cloud_field_coverage =
                    Some(Self::cloud_coverage_bits(env.config));
            }
            Transmittance => state()?.mark_transmittance_baked(),
            MultiScatter => state()?.mark_multiscatter_baked(),
            Prefilter => {
                let sky_state = state()?;
                let key = Self::dirty_key(env);
                let mut cache = sky_state.dynamic_cache.lock().unwrap();
                if cache.last_key != Some(key) {
                    cache.last_key = Some(key);
                    cache.prefilter_remaining_bands =
                        if env.config.clouds_enabled() { 4 } else { 3 };
                } else {
                    cache.prefilter_remaining_bands =
                        cache.prefilter_remaining_bands.saturating_sub(1);
                }
            }
            View | Aerial | Irradiance => {}
        }
        Ok(())
    }

    fn dirty_key(env: &RenderContext) -> engine_render_core::SkyLutDirtyKey {
        let cam = &env.snapshot.camera;
        let lights = &env.snapshot.scene.lights;
        let key_idx = if env.snapshot.scene.primary_shadow_light_idx != u32::MAX {
            env.snapshot.scene.primary_shadow_light_idx as usize
        } else {
            lights
                .iter()
                .position(|l| l.dir_and_type[3] == 0.0)
                .unwrap_or(usize::MAX)
        };
        let primary_light_bits = lights.get(key_idx).map_or([0u32; 8], |l| {
            [
                l.dir_and_type[0].to_bits(),
                l.dir_and_type[1].to_bits(),
                l.dir_and_type[2].to_bits(),
                l.dir_and_type[3].to_bits(),
                l.color_and_power[0].to_bits(),
                l.color_and_power[1].to_bits(),
                l.color_and_power[2].to_bits(),
                l.color_and_power[3].to_bits(),
            ]
        });
        engine_render_core::SkyLutDirtyKey {
            sun_bits: [
                cam.sun_toward_sky.x.to_bits(),
                cam.sun_toward_sky.y.to_bits(),
                cam.sun_toward_sky.z.to_bits(),
                cam.hour_of_day.to_bits(),
            ],
            moon_bits: [
                cam.moon_toward_sky.x.to_bits(),
                cam.moon_toward_sky.y.to_bits(),
                cam.moon_toward_sky.z.to_bits(),
                cam.wind_strength.to_bits(),
            ],
            cam_altitude_m: cam.world_pos.y.round() as i32,
            primary_light_bits,
            clear_atmosphere_bits: Self::clear_atmosphere_bits(&env.config.atmosphere),
            clouds_enabled: env.config.clouds_enabled(),
        }
    }
}

impl RenderSystem for SkyLut {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let state = env
            .gpu_scene
            .shared
            .features
            .get::<engine_render_core::SkyState>();
        match self {
            Self::Clouds => {
                if !env.config.clouds_enabled() {
                    return false;
                }
                let Some(s) = state else {
                    return true;
                };
                s.dynamic_cache.lock().unwrap().cloud_field_coverage
                    != Some(Self::cloud_coverage_bits(env.config))
            }
            Self::Transmittance => state.as_ref().is_none_or(|s| !s.transmittance_ready()),
            Self::MultiScatter => state.as_ref().is_none_or(|s| !s.multiscatter_ready()),
            Self::View | Self::Irradiance => {
                if env.config.clouds_enabled() {
                    return true;
                }
                let Some(s) = state else {
                    return true;
                };
                let key = Self::dirty_key(env);
                s.dynamic_cache.lock().unwrap().last_key != Some(key)
            }
            Self::Prefilter => {
                if env.config.clouds_enabled() {
                    return true;
                }
                let Some(s) = state else {
                    return true;
                };
                let key = Self::dirty_key(env);
                let cache = s.dynamic_cache.lock().unwrap();
                cache.last_key != Some(key) || cache.prefilter_remaining_bands > 0
            }
            Self::Aerial => true,
        }
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use SkyLut::*;
        let sky = engine_render_core::SkyState::bind_frame(env.gpu_scene, rdg, bb)?;
        let p = pipelines::SkyGtaoPipelines::get(env)?;
        let fb = env.frame_buffers();
        let (name, pipeline, output) = match self {
            Clouds => ("CloudField", p.cloud_field, Some(sky.cloud_field)),
            Transmittance => (
                "SkyAtmosphereTransmittanceLut",
                p.sky_transmittance,
                Some(sky.transmittance),
            ),
            MultiScatter => (
                "SkyAtmosphereMultiScatterLut",
                p.sky_multiscatter,
                Some(sky.multiscatter),
            ),
            View => ("SkyAtmosphereViewLut", p.sky_view, Some(sky.view)),
            Aerial => (
                "SkyAtmosphereAerialPerspectiveLut",
                p.sky_aerial,
                Some(sky.aerial),
            ),
            Irradiance => ("RealTimeSkyLightSHPass", p.sky_ibl_sh, None),
            Prefilter => (
                "RealTimeSkyLightPrefilterPass",
                p.sky_ibl_prefilter,
                Some(sky.prefilter),
            ),
        };
        let mut images = Vec::with_capacity(4);
        let mut buffers = Vec::with_capacity(4);
        if matches!(self, View | Aerial | Irradiance | Prefilter) {
            buffers.push((
                rdg.track_buffer(fb.camera_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
        if matches!(self, Clouds | View | Aerial | Irradiance) {
            buffers.push((
                rdg.track_buffer(fb.atmosphere_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
        let mut input = |id, enabled| {
            if enabled {
                images.push(RdgImageAccess::all(id, RdgUsage::ShaderSampledRead));
                rdg.image_info(id).sampled_slot
            } else {
                0
            }
        };
        let transmittance_s = input(
            sky.transmittance,
            matches!(self, MultiScatter | View | Aerial | Irradiance),
        );
        let multiscatter_s = input(sky.multiscatter, matches!(self, View | Aerial));
        let skyview_s = input(sky.view, matches!(self, Irradiance | Prefilter));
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
            // Persistent Sky LUTs carry state across frames (and survive dirty-skip frames),
            // so always publish them back in ShaderReadOnlyOptimal at frame end.
            rdg.mark_external_output_with_usage(id, RdgUsage::ShaderSampledRead);
            let usage = if matches!(self, Prefilter) {
                RdgUsage::ComputeStorageReadWrite
            } else {
                RdgUsage::ComputeStorageWrite
            };
            images.push(RdgImageAccess::all(id, usage));
            let image = rdg.image_info(id);
            let (w, h) = (image.extent.width, image.extent.height);
            (image.storage_slot, w, h, [w.div_ceil(8), h.div_ceil(8), 1])
        } else {
            let sh_buf = sky.sky_sh_id;
            rdg.mark_external_buffer_output(sh_buf);
            buffers.push((sh_buf, RdgBufferUsage::ComputeStorageWrite));
            (0, 64, 1, [1; 3])
        };
        let pc = SkyLutPush {
            camera_bda: fb.camera_buf.device_address,
            sky_sh_bda: sky.sky_sh_bda,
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
            GpuCommand::compute(pipeline, &pc, groups),
            false,
        );
        self.mark_recorded(env)
    }
}

// Both hit lighting (key irradiance) and the world-cache rescue path
// dereference camera.skySh indirectly. Keep the physical dependency explicit.
fn sky_sh_read(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
) -> Result<(engine_render_core::RdgBufferId, RdgBufferUsage)> {
    let sky = engine_render_core::SkyState::bind_frame(env.gpu_scene, rdg, bb)?;
    Ok((sky.sky_sh_id, RdgBufferUsage::ComputeStorageRead))
}

pub(crate) enum Gtao {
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
        let t = &env.gpu_scene.viewport.targets;
        let mut images = vec![RdgImageAccess::all(
            bb.gbuf_normal,
            RdgUsage::ShaderSampledRead,
        )];
        let p = pipelines::SkyGtaoPipelines::get(env)?;
        let gtao = *bb.require_slot::<engine_render_core::GtaoSlot>()?;
        let (name, pipeline, in_gtao_slot, out) = match self {
            Self::Sample => ("HalfResHzbGtaoPass", p.gtao, 0, gtao.raw),
            Self::Bilateral => {
                images.push(RdgImageAccess::all(gtao.raw, RdgUsage::ShaderSampledRead));
                (
                    "HalfResGtaoBilateralBlurPass",
                    p.gtao_blur,
                    rdg.image_info(gtao.raw).sampled_slot,
                    gtao.filtered,
                )
            }
        };
        images.push(RdgImageAccess::all(out, RdgUsage::ComputeStorageWrite));
        let vis = rdg.track_buffer(t.vis64_buf.handle);
        let fb = env.frame_buffers();
        let mut buffers = vec![
            (vis, RdgBufferUsage::ComputeStorageRead),
            (
                rdg.track_buffer(fb.camera_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ),
        ];
        if matches!(self, Self::Sample) {
            buffers.push((
                rdg.track_buffer(t.hiz_pyramid_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
            buffers.push((
                rdg.track_buffer(fb.vis_frame_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
        let target = rdg.image_info(out);
        let (half_w, half_h) = (target.extent.width, target.extent.height);
        let pc = GtaoPush {
            camera_bda: fb.camera_buf.device_address,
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
            buffers,
            GpuCommand::compute(pipeline, &pc, [half_w.div_ceil(8), half_h.div_ceil(8), 1]),
            false,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
