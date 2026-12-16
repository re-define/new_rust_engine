//! Lighting systems operate independently on render resources. Every lookup,
//! filter, cull and shading kernel declares its own GPU read/write set.

mod cache;
mod gi;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};

pub use cache::LightingCache;
pub use gi::{Gi12, GiResources};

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

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct LightGridPush {
    camera_bda: u64,
    lights_bda: u64,
    light_grid_bda: u64,
    light_count: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<LightGridPush>() == 32);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct LightingPush {
    camera_bda: u64,
    samples_bda: u64,
    light_grid_bda: u64,
    environment: u64,
    filtered_shadow: u64,
    gbuf_albedo_slot: u32,
    gbuf_normal_slot: u32,
    shadow_mask_slot: u32,
    gtao_slot: u32,
    sky_prefilter_slot: u32,
    brdf_lut_slot: u32,
    ltc_mat_slot: u32,
    ltc_amp_slot: u32,
    out_direct_slot: u32,
    out_indirect_slot: u32,
    motion: u32,
    _pad: u32,
    tlas: u64,
    samples: u32,
    shadows: u32,
    guide: [u64; 2],
    cutouts: u64,
}
const _: () = assert!(std::mem::size_of::<LightingPush>() == 128);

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

pub struct LightGrid;
impl RenderSystem for LightGrid {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        _bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
        let cam_bda = fb.camera_buf.device_address;
        let light_grid_buf = rdg.track_buffer(fb.light_grid_buf.handle);
        let lg_pc = LightGridPush {
            camera_bda: cam_bda,
            lights_bda: fb.lights_buf.device_address,
            light_grid_bda: fb.light_grid_buf.device_address,
            light_count: env.gpu_scene.active_light_count,
            _pad0: 0,
        };
        rdg.add_system(
            "ClusteredLightGridCullPass",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(light_grid_buf, RdgBufferUsage::ComputeStorageWrite)],
            GpuCommand::Compute {
                pipeline: env.gpu_scene.pipelines.light_grid_cull,
                push_constants: bytemuck::bytes_of(&lg_pc).to_vec(),
                groups: engine_render_core::layout::LIGHT_GRID,
            },
            false,
        );

        Ok(())
    }
}

/// View-frustum froxels cannot supply lights for a hit behind the eye.
pub struct WorldLightGrid;
impl RenderSystem for WorldLightGrid {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.gpu_scene.rays.surface() != 0
            || env.config.options.indirect == engine_render_core::IndirectMode::Gi12
            || env.config.options.denoise != engine_render_core::DenoiseMode::Off
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        _bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
        let cam_bda = fb.camera_buf.device_address;
        let grid = rdg.track_buffer(fb.world_light_grid.handle);
        rdg.fill_buffer("WorldLightGridReset", grid, 0);
        let count = env.snapshot.scene.secondary_lights.len() as u32;
        if count > 0 {
            let lights = rdg.track_buffer(fb.world_lights.handle);
            let push = [cam_bda, u64::from(count)];
            rdg.add_system(
                "WorldLightGrid",
                RdgQueue::Graphics,
                vec![],
                vec![
                    (lights, RdgBufferUsage::ComputeStorageRead),
                    (grid, RdgBufferUsage::ComputeStorageReadWrite),
                ],
                GpuCommand::Compute {
                    pipeline: env.gpu_scene.pipelines.world_light_grid,
                    push_constants: bytemuck::cast_slice(&push).to_vec(),
                    groups: [count, 1, 1],
                },
                false,
            );
        }
        Ok(())
    }
}

pub struct DirectLighting;
impl RenderSystem for DirectLighting {
    fn uses_local_visibility(&self) -> bool {
        true
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
        let cam_bda = fb.camera_buf.device_address;

        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;
        let vis64_buf = rdg.track_buffer(env.gpu_scene.targets.vis64_buf.handle);
        let sky_sh_buf = rdg.track_buffer(env.gpu_scene.sky_sh_buf.handle);
        let light_grid_buf = rdg.track_buffer(fb.light_grid_buf.handle);

        let mega = env.config.options.direct == engine_render_core::DirectMode::Mega;
        let tlas = env.gpu_scene.rays.local();
        let mut images = vec![
            RdgImageAccess::all(bb.gbuf_albedo, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(bb.gtao_filtered, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(bb.sky_prefilter, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(bb.raw_direct, RdgUsage::ComputeStorageWrite),
            RdgImageAccess::all(bb.raw_indirect, RdgUsage::ComputeStorageWrite),
        ];
        env.read_clouds(bb, &mut images);
        if env.config.shadows_enabled() {
            images.push(RdgImageAccess::all(
                bb.shadow_mask,
                RdgUsage::ShaderSampledRead,
            ));
        }
        let mut buffers = vec![
            (vis64_buf, RdgBufferUsage::ComputeStorageRead),
            (
                rdg.track_buffer(env.gpu_scene.targets.surface_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ),
            (sky_sh_buf, RdgBufferUsage::ComputeStorageRead),
            (light_grid_buf, RdgBufferUsage::ComputeStorageRead),
            (
                rdg.track_buffer(fb.feedback_buf.handle),
                RdgBufferUsage::ComputeStorageReadWrite,
            ),
        ];
        let cutouts = if tlas != 0 {
            env.gpu_scene
                .shadow_reads(rdg, env.frame_slot, &mut buffers)
        } else {
            0
        };
        if cutouts == 0 {
            buffers.push((
                rdg.track_buffer(env.gpu_scene.material_table_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
        let specular = env.compute_buffer(rdg, "SkySpecular", u64::from(w) * u64::from(h) * 4)?;
        buffers.push((specular.id, RdgBufferUsage::ComputeStorageWrite));
        if cutouts == 0 {
            buffers.push((
                rdg.track_buffer(fb.vis_frame_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
        bb.insert_custom(engine_render_core::SkySpecular(specular));
        let mut guide = [0; 2];
        let mut samples_bda = 0;
        if mega {
            images.push(RdgImageAccess::all(
                bb.motion_vectors,
                RdgUsage::ShaderSampledRead,
            ));
            let names = ["LightVisibilityA", "LightVisibilityB"];
            let ping = env.snapshot.time.frame_id as usize & 1;
            // 16-byte generation header, then tested and visible masks (128 bits each).
            let bytes = 16 + u64::from(w.div_ceil(8)) * u64::from(h.div_ceil(8)) * 32;
            let old = env.compute_buffer(rdg, names[ping ^ 1], bytes)?;
            let new = env.compute_buffer(rdg, names[ping], bytes)?;
            if !old.fresh {
                buffers.push((old.id, RdgBufferUsage::ComputeStorageRead));
                guide[0] = old.address;
            }
            new.clear(rdg, "ResetLightVisibility");
            buffers.push((new.id, RdgBufferUsage::ComputeStorageReadWrite));
            rdg.mark_external_buffer_output(new.id);
            guide[1] = new.address;
            if env.config.options.denoise != engine_render_core::DenoiseMode::Off {
                let samples =
                    env.compute_buffer(rdg, "StochasticDirect", u64::from(w) * u64::from(h) * 4)?;
                buffers.push((samples.id, RdgBufferUsage::ComputeStorageWrite));
                samples_bda = samples.address;
                bb.insert_custom(engine_render_core::StochasticDirect {
                    samples,
                    visibility: engine_render_core::PixelHistory {
                        previous: old,
                        current: new,
                    },
                });
            }
        }
        buffers.push((
            rdg.track_buffer(fb.lights_buf.handle),
            RdgBufferUsage::ComputeStorageRead,
        ));
        let filtered_shadow = bb
            .get_custom::<engine_render_core::FilteredShadow>()
            .map_or(0, |b| {
                buffers.push((b.0.id, RdgBufferUsage::ComputeStorageRead));
                b.0.address
            });
        let pc = LightingPush {
            cutouts,
            guide,
            tlas,
            // The register layout of LightSampleSet has four streams.
            samples: if mega { 4 } else { 0 },
            shadows: u32::from(env.config.shadows_enabled())
                | (u32::from(env.config.local_shadows_enabled()) << 1),
            camera_bda: cam_bda,
            samples_bda,
            light_grid_bda: fb.light_grid_buf.device_address,
            environment: specular.address,
            filtered_shadow,
            gbuf_albedo_slot: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            gbuf_normal_slot: rdg.image_info(bb.gbuf_normal).sampled_slot,
            shadow_mask_slot: rdg.image_info(bb.shadow_mask).sampled_slot,
            gtao_slot: rdg.image_info(bb.gtao_filtered).sampled_slot,
            sky_prefilter_slot: rdg.image_info(bb.sky_prefilter).sampled_slot,
            brdf_lut_slot: env.gpu_scene.brdf_lut_slot,
            ltc_mat_slot: env.gpu_scene.ltc_mat_slot,
            ltc_amp_slot: env.gpu_scene.ltc_amp_slot,
            out_direct_slot: rdg.image_info(bb.raw_direct).storage_slot,
            out_indirect_slot: rdg.image_info(bb.raw_indirect).storage_slot,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            _pad: 0,
        };

        let push_constants = bytemuck::bytes_of(&pc).to_vec();
        let groups = [w.div_ceil(8), h.div_ceil(8), 1];
        rdg.add_system(
            if mega {
                "MegaLightsDirect"
            } else {
                "ClusteredDirect"
            },
            RdgQueue::Graphics,
            images,
            buffers,
            if tlas != 0 {
                GpuCommand::RayQuery {
                    pipeline: env.gpu_scene.pipelines.lighting_rt,
                    push_constants,
                    groups,
                }
            } else {
                GpuCommand::Compute {
                    pipeline: env.gpu_scene.pipelines.lighting_direct,
                    push_constants,
                    groups,
                }
            },
            false,
        );
        Ok(())
    }
}
