//! Per-frame GPU camera, shadow clipmap, atmosphere, and visibility frame uniform staging.

use super::*;
use crate::GeometryTuning;
use crate::snapshot::CameraPacket;

impl GpuSceneCache {
    pub(crate) fn write_view(
        &mut self,
        slot: usize,
        snapshot: &RenderSnapshot,
        config: &crate::RenderConfig,
        rays: crate::config::RayDemand,
        lighting: crate::LightingDemand,
    ) -> Result<()> {
        let budgets = config.page_budgets;
        let cam_wp = snapshot.camera.world_pos;
        let scene_origin_delta = (cam_wp - self.world.scene_origin).as_vec3();
        let cam = &snapshot.camera;
        let view = cam.view_matrix();
        let proj = cam.proj_matrix_reverse_z();
        let vp = proj * view;
        let inv_vp = vp.inverse();
        let lights = &snapshot.scene.lights;
        let key = if snapshot.scene.primary_shadow_light_idx != u32::MAX {
            snapshot.scene.primary_shadow_light_idx
        } else {
            lights
                .iter()
                .position(|light| light.dir_and_type[3] == 0.)
                .map_or(u32::MAX, |i| i as u32)
        };
        let primary = lights.get(key as usize);
        let shadow = crate::snapshot::ShadowView::new(cam, primary);
        let sky = crate::SkyState::get_from(
            &self.shared.device,
            &self.shared.bindless,
            &self.shared.features,
        )?;
        let atmosphere =
            config.atmosphere_frame(cam_wp, snapshot.time.game_end_s, sky.cloud_field_s, key)?;
        let weather_revision = atmosphere.revision();
        let frustum_planes = cam.frustum_planes();
        let light_count = self.world.active_light_count;
        let cell = f64::from(crate::layout::draw_flags::WORLD_LIGHT_CELL);
        let anchor = (cam_wp / cell).floor();
        let sky_revision = self.viewport.key_history.update(primary, weather_revision);

        let inputs = crate::history::Inputs::new(
            config,
            rays,
            lighting,
            self.world.surfaces.edits,
            weather_revision,
        );
        let previous = self.viewport.view_history.advance(cam, snapshot.time, inputs);
        let camera_flags = previous.flags;
        self.viewport.reset_reconstruction =
            camera_flags & crate::layout::draw_flags::CAMERA_FLAG_RESET_DISPLAY != 0;
        let mesh_table_bda = self.world.mesh_table_buf.device_address;
        let instances_gpu_bda = self.world.instances_gpu_buf.device_address;
        let skins_gpu_bda = self.slots.frame_bufs[slot].skins_gpu_buf.device_address;
        let stats = self.world.geom_streaming.stats;
        let demand = stats.active_used_pages + stats.feedback_requests;
        self.slots.geometry_error_scale = self
            .slots
            .geometry_quality
            .update(demand as f32 / GeometryStreamingSystem::MAX_STREAMING_PAGES as f32);
        let pressure = self.slots.last_gpu_feedback.shadow_pressure();
        let shadow_scale =
            self.slots.shadow_quality.update(pressure) * self.slots.geometry_error_scale;
        let gpu_cam = GpuCamera {
            view: view.to_cols_array_2d(),
            proj: proj.to_cols_array_2d(),
            view_proj: vp.to_cols_array_2d(),
            inv_view_proj: inv_vp.to_cols_array_2d(),
            prev_view_proj: snapshot.prev_view_proj.to_cols_array_2d(),
            shadow_direction_radius: shadow.direction_radius.to_array(),
            shadow_view_proj_far: shadow.far_projection().to_cols_array_2d(),
            frustum_planes,
            camera_world_pos: [
                cam.world_pos.x as f32,
                cam.world_pos.y as f32,
                cam.world_pos.z as f32,
                snapshot.time.game_end_s as f32,
            ],
            sun_dir_and_hour: [
                cam.sun_toward_sky.x,
                cam.sun_toward_sky.y,
                cam.sun_toward_sky.z,
                cam.hour_of_day,
            ],
            moon_dir_and_wind: [
                cam.moon_toward_sky.x,
                cam.moon_toward_sky.y,
                cam.moon_toward_sky.z,
                cam.wind_strength,
            ],
            camera_response: [
                config.options.exposure.gain_ev(cam.exposure_ev)?,
                0.24,
                0.55,
                0.,
            ],
            screen_and_counts: [
                self.viewport.targets.width,
                self.viewport.targets.height,
                light_count,
                snapshot.time.frame_id as u32,
            ],
            jitter_and_flags: [
                cam.jitter_ndc[0],
                cam.jitter_ndc[1],
                config.taa_blend,
                config.denoiser() as u32 as f32,
            ],
            scene_origin_delta: [
                scene_origin_delta.x,
                scene_origin_delta.y,
                scene_origin_delta.z,
                self.world.max_scene_bvh_depth as f32,
            ],
            shadow_cascade_params: [100.0, 720.0, 0.16 * shadow_scale, 1.80 * shadow_scale],
            mesh_table_bda,
            prev_models_bda: self.slots.frame_bufs[slot].prev_models_buf.device_address,
            svt_page_table_bda: self.world.vt.page_table_bda(),
            primary_shadow_light_idx: snapshot.scene.primary_shadow_light_idx,
            camera_flags,
            geom_root_table_bda: self.slots.frame_bufs[slot].camera_buf.device_address
                + std::mem::offset_of!(CameraPacket, root_addresses) as u64,
            geom_stream_pool_bda: self.slots.frame_bufs[slot].camera_buf.device_address
                + std::mem::offset_of!(CameraPacket, stream_addresses) as u64,
            feedback_mask: crate::paging::FEEDBACK_MASK,
            shadow_streaming: u32::from(
                config.shadows_enabled() && !rays.primary && budgets.shadow_geometry_installs > 0,
            ),
            geom_feedback_bda: self.slots.frame_bufs[slot].geom_feedback_buf.device_address,
            geom_page_used_bits_bda: self.slots.frame_bufs[slot]
                .geom_page_used_bits_buf
                .device_address,
            assembly_transforms_bda: self.world.assembly_transforms_buf.device_address,
            cull_materials_bda: self.world.material_table_buf.device_address,
            world_lights: self.slots.frame_bufs[slot].world_lights.device_address,
            world_light_grid: self.slots.frame_bufs[slot].world_light_grid.device_address,
            cache_anchor: anchor.as_ivec3().to_array(),
            cache_fraction: (cam_wp - anchor * cell).as_vec3().to_array(),
            sky_revision,
            surface_epoch: self.world.surfaces.edits,
            primary_lights: self.slots.frame_bufs[slot].lights_buf.device_address,
            sky_sh: sky.sky_sh_buf.device_address,
            previous_eye: previous.eye.extend(0.).to_array(),
            previous_jitter: previous.jitter,
            atmosphere_bda: self.slots.frame_bufs[slot].atmosphere_buf.device_address,
            rvt_table_bda: if snapshot.scene.rvt.is_empty() {
                0
            } else {
                self.slots.frame_bufs[slot].rvt_table_buf.device_address
            },
            tess_offsets_bda: self.shared.tess_table.offsets_buf.device_address,
            tess_verts_indices_bda: self.shared.tess_table.verts_and_indices_buf.device_address,
            tess_pad: 0,
            expansion_groups: config
                .geometry
                .expansion_groups
                .min(GeometryTuning::MAX_EXPANSION_GROUPS),
            culling_flags: config.geometry.bits(),
            surface_bda: self.viewport.targets.surface_buf.device_address,
            vis_frame_bda: self.slots.frame_bufs[slot].vis_frame_buf.device_address,
            cull_limits: [
                crate::GeometryStreamingSystem::BASE_ERROR_PX * self.slots.geometry_error_scale,
                config
                    .geometry
                    .software_triangle_px
                    .clamp(0., GeometryTuning::MAX_TRIANGLE_PX),
                config
                    .geometry
                    .software_brick_px
                    .clamp(0., GeometryTuning::MAX_BRICK_PX),
                cam.near.max(0.05),
            ],
        };

        let mut gpu_vsm = shadow.clipmaps();
        for level in &mut gpu_vsm.levels {
            level[3] ^= shadow_scale.to_bits() as i32;
        }
        gpu_vsm.limits[3] = budgets.shadow_updates.min(gpu_vsm.limits[2]);
        let vis64_bda = self.viewport.targets.vis64_buf.device_address;
        let shading_mask_bda = self.viewport.targets.shading_mask_buf.device_address;
        let vt_table_bda = self.world.vt.table_bda();
        let mat_table_bda = self.world.material_table_buf.device_address;
        let mut ws = config.world_surface;
        ws.weather_and_globals[2] = self.world.vt.stats.residency_mip_bias;
        // Displacement uses the render clock, which can pause or scrub independently of simulation.
        ws.weather_and_globals[3] =
            if camera_flags & crate::layout::draw_flags::CAMERA_FLAG_CAMERA_CUT != 0 {
                0.0
            } else {
                snapshot.time.input.dt()
            };
        let fb = &mut self.slots.frame_bufs[slot];
        fb.world_surface_buf
            .write_mapped(0, bytemuck::bytes_of(&ws))?;
        fb.atmosphere_buf
            .write_mapped(0, bytemuck::bytes_of(&atmosphere))?;
        fb.stylized_buf
            .write_mapped(0, bytemuck::bytes_of(&config.stylized))?;
        let world_surface_bda = fb.world_surface_buf.device_address;
        let gpu_vis_frame = GpuVisFrameDesc {
            camera_bda: fb.camera_buf.device_address,
            vis64_bda,
            instances_bda: instances_gpu_bda,
            materials_bda: mat_table_bda,
            skin_mats_bda: skins_gpu_bda,
            vt_table_bda,
            feedback_bda: fb.feedback_buf.device_address,
            vis_tri_p1_bda: fb.cluster_vis_pass1_buf.device_address,
            vis_tri_p2_bda: fb.cluster_vis_pass2_buf.device_address,
            vis_brick_p1_bda: fb.brick_vis_pass1_buf.device_address,
            vis_brick_p2_bda: fb.brick_vis_pass2_buf.device_address,
            soft_brick_p1_bda: fb.brick_soft_pass1_buf.device_address,
            soft_brick_p2_bda: fb.brick_soft_pass2_buf.device_address,
            trad_vis_p1_bda: fb.visible_main_buf.device_address,
            trad_vis_p2_bda: fb.visible_pass2_buf.device_address,
            mat_pixel_list_bda: self.viewport.targets.mat_pixel_list_buf.device_address,
            mat_bin_meta_bda: fb.mat_bin_meta_buf.device_address,
            mat_args_bda: fb.mat_args_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            shading_mask_bda,
            world_surface_bda,
            svt_feedback_bda: fb.svt_feedback_buf.device_address,
            soft_tri_p1_bda: fb.cluster_soft_tri_pass1_buf.device_address,
            soft_tri_p2_bda: fb.cluster_soft_tri_pass2_buf.device_address,
            nearest_depth_bda: if config.options.rays.screen_first(rays.surface)
                && self.world.active_instance_count > 0
            {
                self.viewport.targets.hiz_pyramid_buf.device_address
                    + 4 * u64::from(self.viewport.targets.hiz_layout.nearest_offset)
            } else {
                0
            },
        };
        fb.vis_frame_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_vis_frame))?;
        fb.camera_buf.write_mapped(
            0,
            bytemuck::bytes_of(&CameraPacket {
                camera: gpu_cam,
                root_addresses: self.world.geom_streaming.root_addresses(),
                stream_addresses: self.world.geom_streaming.stream_addresses(),
            }),
        )?;
        fb.vsm_frame_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_vsm))?;
        Ok(())
    }
}
