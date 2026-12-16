//! Candidate lists and per-receiver direct lighting. Guide allocation and
//! visibility history publication are independent render systems.
use crate::WorldVisibility;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};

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
    flags: u32,
    tlas: u64,
    world: u64,
    guide: [u64; 2],
    cutouts: u64,
}
const _: () = assert!(std::mem::size_of::<LightingPush>() == 128);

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
        let visibility = if mega {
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
                if env.config.options.light_guide != engine_render_core::LightGuideMode::Off {
                    guide[0] = old.address;
                }
            }
            new.clear(rdg, "ResetLightVisibility");
            buffers.push((new.id, RdgBufferUsage::ComputeStorageReadWrite));
            rdg.mark_external_buffer_output(new.id);
            guide[1] = new.address;
            Some(engine_render_core::PixelHistory {
                previous: old,
                current: new,
            })
        } else {
            None
        };
        let mut samples_bda = 0;
        if env.config.filter_direct_samples() {
            let samples =
                env.compute_buffer(rdg, "StochasticDirect", u64::from(w) * u64::from(h) * 4)?;
            buffers.push((samples.id, RdgBufferUsage::ComputeStorageWrite));
            samples_bda = samples.address;
            bb.insert_custom(engine_render_core::StochasticDirect {
                samples,
                visibility,
            });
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
            // Bits 0 and 1 select shadow tests, 2 enables the four streams.
            flags: u32::from(env.config.shadows_enabled())
                | (u32::from(env.config.local_shadows_enabled()) << 1)
                | (u32::from(mega) << 2),
            world: bb.get_custom::<WorldVisibility>().map_or(0, |guide| {
                buffers.push((guide.0.id, RdgBufferUsage::ComputeStorageReadWrite));
                buffers.push((
                    rdg.track_buffer(fb.world_light_grid.handle),
                    RdgBufferUsage::ComputeStorageRead,
                ));
                guide.0.address
            }),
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
            brdf_lut_slot: env.gpu_scene.lighting_luts.brdf,
            ltc_mat_slot: env.gpu_scene.lighting_luts.ltc_matrix,
            ltc_amp_slot: env.gpu_scene.lighting_luts.ltc_amplitude,
            out_direct_slot: rdg.image_info(bb.raw_direct).storage_slot,
            out_indirect_slot: rdg.image_info(bb.raw_indirect).storage_slot,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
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
