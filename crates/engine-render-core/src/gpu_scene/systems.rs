//! CPU systems consuming a frame's immutable render component columns.
use super::batches::IndexedBatches;
use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct ViewKey {
    size: [u32; 2],
    projection: [u32; 3],
    options: crate::RenderOptions,
    taa: bool,
    shadows: bool,
    surface_epoch: u32,
    atmosphere: u32,
}
use crate::GeometryTuning;
use crate::snapshot::CameraPacket;

/// Both mesh paths use the same caster policy, independent of CPU activity.
pub(super) fn draw_flags(cast: bool, far: bool, static_wind: bool) -> u32 {
    let mut flags = if static_wind {
        INST_FLAG_VSM_STATIC_SKIN
    } else {
        0
    };
    if cast {
        flags |= INST_FLAG_CAST_SHADOW_NEAR;
        if far {
            flags |= INST_FLAG_CAST_SHADOW_FAR;
        }
    }
    flags
}

impl GpuSceneCache {
    /// The render thread already waited for the retired slot's timeline value.
    pub(crate) fn receive_feedback(&mut self, slot: usize) -> Result<()> {
        if self.frame_bufs[slot].feedback_frame_id.is_some() {
            if let Ok(bytes) = self.frame_bufs[slot].feedback_readback_buf.read_mapped()
                && bytes.len() >= std::mem::size_of::<GpuFeedbackPacket>()
            {
                self.last_gpu_feedback = *bytemuck::from_bytes::<GpuFeedbackPacket>(
                    &bytes[..std::mem::size_of::<GpuFeedbackPacket>()],
                );
            }
            let args_bytes = std::mem::size_of_val(&self.last_cluster_args);
            if let Ok(cbytes) = self.frame_bufs[slot]
                .cluster_args_readback_buf
                .read_mapped()
                && cbytes.len() >= args_bytes
            {
                self.last_cluster_args
                    .copy_from_slice(bytemuck::cast_slice(&cbytes[..args_bytes]));
            }
            let fb = &self.frame_bufs[slot];
            self.svt_feedback_probe_failures = crate::paging::read_feedback(
                fb.svt_feedback_readback_buf.read_mapped()?,
                &mut self.last_svt_requests,
            );
            self.geom_feedback_probe_failures = crate::paging::read_feedback(
                fb.geom_feedback_readback_buf.read_mapped()?,
                &mut self.last_geom_feedback_requests,
            );
            self.last_geom_page_used_bits = [0u32; GeometryStreamingSystem::USED_BITS_WORDS];
            let used_bytes = GeometryStreamingSystem::USED_BITS_WORDS * 4;
            if let Ok(ubytes) = self.frame_bufs[slot]
                .geom_page_used_bits_readback_buf
                .read_mapped()
                && ubytes.len() >= used_bytes
            {
                self.last_geom_page_used_bits
                    .copy_from_slice(bytemuck::cast_slice(&ubytes[..used_bytes]));
            }
        }

        Ok(())
    }

    pub(crate) fn write_lights(&mut self, slot: usize, snapshot: &RenderSnapshot) -> Result<()> {
        let count = snapshot.scene.lights.len().min(Self::MAX_LIGHTS);
        self.active_light_count = count as u32;
        self.light_load = snapshot.scene.light_load;
        if !snapshot.scene.secondary_lights.is_empty() {
            self.frame_bufs[slot]
                .world_lights
                .write_mapped(0, bytemuck::cast_slice(&snapshot.scene.secondary_lights))?;
        }
        if count > 0 {
            self.frame_bufs[slot]
                .lights_buf
                .write_mapped(0, bytemuck::cast_slice(&snapshot.scene.lights[..count]))?;
        }
        Ok(())
    }

    /// Borrow the palette column directly. Reserve it before optional streaming
    /// uploads. Falling back to a stale slot would mix poses from different frames.
    pub(crate) fn stage_skins(
        &self,
        slot: usize,
        snapshot: &RenderSnapshot,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        copies: &mut Vec<StagingCopyCmd>,
    ) -> Result<()> {
        let matrices = &snapshot.scene.skin_matrices;
        if !matrices.is_empty() {
            let n = matrices.len().min(Self::MAX_SKIN_MATRICES);
            let alloc = staging
                .allocate_and_write(bytemuck::cast_slice(&matrices[..n]), 64)?
                .ok_or_else(|| anyhow::anyhow!("staging ring exhausted for {n} skin matrices"))?;
            copies.push(StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer: self.frame_bufs[slot].skins_gpu_buf.handle,
                dst_offset: 0,
                size: alloc.size,
            });
            staging.mark_submitted(cur_tl);
        }
        Ok(())
    }

    pub(super) fn static_binding(
        &mut self,
        page: &crate::static_scene::StaticPage,
        assets: &AssetRegistry,
    ) -> Result<Option<(MeshDrawInfo, u32)>> {
        let Some(mesh) = self.ensure_mesh_uploaded(page.mesh, page.policy, assets)? else {
            return Ok(None);
        };
        let material = if page.material.is_valid() {
            self.ensure_material_slot(
                MaterialKey {
                    base: page.material,
                    ..Default::default()
                },
                assets,
            )?
        } else {
            0
        };
        Ok(Some((mesh, material)))
    }

    pub(crate) fn sync_instances(
        &mut self,
        slot: usize,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
    ) -> Result<()> {
        // Quantizing the origin preserves bit-identical transforms on static pages.
        let cam_wp = snapshot.camera.world_pos;
        if !self.scene_origin_initialized
            || (cam_wp - self.scene_origin).abs().max_element() > 1024.0
        {
            self.scene_origin = (cam_wp / 1024.0).floor() * 1024.0;
            self.scene_origin_initialized = true;
            self.force_full_instance_sync = true;
        }
        let scene_origin = self.scene_origin;
        let forward = (snapshot.camera.target - cam_wp)
            .normalize_or_zero()
            .as_vec3();
        let focal_px =
            0.5 * snapshot.camera.height as f32 / (0.5 * snapshot.camera.fov_y_rad).tan();

        // Keep snapshot order and group only traditional draws by mesh and shadow policy.
        struct PreparedMeta<'a> {
            item: crate::RenderItem<'a>,
            dag: bool,
            mesh_idx: u32,
            mat_idx: u32,
            revision: u32,
            flags: u32,
            group: u32,
            asm_offset: u32,
            asm_count: u32,
        }
        let mut prepared: Vec<PreparedMeta> =
            Vec::with_capacity(snapshot.scene.entity_instance_count());
        let mut indexed = IndexedBatches::default();
        let mut skeletal_foliage_cnt = 0u32;
        let mut dag_inst_cnt = 0u32;
        let mut asm_inst_cnt = 0u32;
        let mut max_bvh_depth = 1u32;
        let mut tri_sum = 0u64;

        for item in snapshot.scene.instances() {
            let geometry = item.geometry();
            skeletal_foliage_cnt += u32::from(geometry.wind);
            let flags = draw_flags(
                geometry.cast_shadow,
                item.bounds().radius >= FAR_SHADOW_MIN_RADIUS_M,
                geometry.wind && !item.dynamic(),
            ) | (u32::from(geometry.coverage) << 24);

            if item.geometry().assembly.is_valid() {
                let Some(assembly) =
                    self.ensure_assembly_uploaded(item.geometry().assembly, assets)?
                else {
                    continue;
                };
                dag_inst_cnt += 1;
                asm_inst_cnt += 1;
                max_bvh_depth = max_bvh_depth.max(assembly.depth);
                tri_sum += assembly.triangles;
                prepared.push(PreparedMeta {
                    item,
                    dag: true,
                    mesh_idx: 0,
                    mat_idx: 0,
                    flags,
                    group: 0,
                    asm_offset: assembly.offset,
                    asm_count: assembly.count,
                    revision: assembly.revision,
                });
                continue;
            }

            let Some(mesh) =
                self.ensure_mesh_uploaded(item.geometry().mesh.id, item.geometry().policy, assets)?
            else {
                continue;
            };
            let key = item.surface().material;
            let mat_idx = if key.base.is_valid() {
                self.ensure_material_slot(key, assets)?
            } else {
                0
            };

            if let Some(dag) = mesh.dag {
                // Aggregate the closest projected footprint for a shared DAG. This
                // also runs on the first snapshot containing a newly published cell.
                let delta = item.bounds_center_at(cam_wp);
                let radius = item.bounds().radius;
                if delta.dot(forward) + radius > 0.0 {
                    let m = item.transform().rotation_scale;
                    let scale = m
                        .x_axis
                        .length_squared()
                        .max(m.y_axis.length_squared())
                        .max(m.z_axis.length_squared())
                        .sqrt();
                    self.geom_streaming
                        .hint_view(dag, focal_px * scale / (delta.length() - radius).max(0.25));
                }
                dag_inst_cnt += 1;
                max_bvh_depth = max_bvh_depth.max(mesh.bvh_depth);
            }
            let group = indexed.add(&mesh, flags, 1);
            tri_sum += (mesh.index_count as u64) / 3;
            prepared.push(PreparedMeta {
                item,
                dag: mesh.dag.is_some(),
                mesh_idx: mesh.mesh_idx,
                revision: mesh.revision,
                mat_idx,
                flags,
                group,
                asm_offset: 0,
                asm_count: 0,
            });
        }

        let frame = &snapshot.scene.static_frame;
        let mut blocks = Vec::with_capacity(frame.pages.len());
        let mut stats = crate::StaticBlockStats {
            switches: frame.stats.switches,
            skipped_transitions: u32::from(frame.clipped_transitions),
            fallback_pages: frame.fallback_pages,
            ..Default::default()
        };
        let wind = frame.valid_wind(snapshot.scene.skin_matrices.len());
        for (page, warm) in frame
            .pages
            .iter()
            .map(|p| (p, false))
            .chain(frame.prewarm.iter().map(|p| (p, true)))
        {
            let Some((mesh, material)) = self.static_binding(page, assets)? else {
                continue;
            };
            if let Some(dag) = mesh.dag {
                let delta = (page.center - cam_wp).as_vec3();
                if delta.dot(forward) + page.radius > 0. {
                    self.geom_streaming.hint_view(
                        dag,
                        focal_px * page.max_scale / (delta.length() - page.radius).max(0.25),
                    );
                }
            }
            if warm {
                stats.warmed_pages += 1;
                continue;
            }
            let n = page.rows.len() as u32;
            stats.pages += 1;
            stats.rows += n;
            stats.aggregated_pages += u32::from(page.is_aggregate());
            stats.merged_rows_saved += page.original_rows - n;
            let flags = draw_flags(page.cast_shadow, page.far_shadow, page.wind);
            if mesh.dag.is_some() {
                dag_inst_cnt += n;
                max_bvh_depth = max_bvh_depth.max(mesh.bvh_depth);
            } else {
                stats.indexed_rows += n;
            }
            if page.wind {
                skeletal_foliage_cnt += n;
            }
            tri_sum += u64::from(n) * u64::from(mesh.index_count / 3);
            let binding = blocks::Binding {
                mesh: mesh.mesh_idx,
                material,
                revision: mesh.revision,
                group: indexed.add(&mesh, flags, n),
                flags,
                dag: mesh.dag.is_some(),
                wind: if page.wind { wind } else { None },
                paired: false,
            };
            blocks.push(blocks::Block { page, binding });
        }
        // Give tree-cut replacements first claim on the shared overlap budget.
        // When a cold page is absent, target indices no longer match the slots.
        let complete = blocks.len() == frame.pages.len();
        for masks in [&frame.overlap, &frame.boundary].into_iter().flatten() {
            let capacity = Self::MAX_INSTANCES.saturating_sub(prepared.len() + stats.rows as usize);
            let extra = if complete {
                self.stage_overlap(masks, &mut blocks, &mut indexed, assets, capacity, wind)?
            } else {
                None
            };
            if let Some(extra) = extra {
                let rows = extra.dag_rows + extra.indexed_rows;
                stats.transition_rows += rows;
                stats.rows += rows;
                stats.indexed_rows += extra.indexed_rows;
                dag_inst_cnt += extra.dag_rows;
                max_bvh_depth = max_bvh_depth.max(extra.depth);
                tri_sum += extra.triangles;
            } else {
                stats.skipped_transitions = 1;
            }
        }
        let total = prepared.len() + stats.rows as usize;
        anyhow::ensure!(
            total <= Self::MAX_INSTANCES,
            "frame needs {total} GPU instances, capacity is {}",
            Self::MAX_INSTANCES
        );
        self.instances.assign(
            prepared.iter().map(|m| m.item.entity()),
            Self::MAX_INSTANCES,
        )?;
        indexed.finish(&mut self.draw_batches, &mut self.instances.groups)?;
        let uploaded_skin_count = snapshot
            .scene
            .skin_matrices
            .len()
            .min(Self::MAX_SKIN_MATRICES);
        let cache = &mut self.instances;
        let dynamic_prev_models = &mut cache.motion;
        let dirty_patches = &mut cache.patches;
        let old_len = cache.previous.len();
        cache.previous.resize(total, GpuDrawInstance::default());

        for (meta, &slot_idx) in prepared.iter().zip(&cache.slots) {
            let item = meta.item;
            let s_usize = slot_idx as usize;
            let (safe_skin_off, safe_prev_skin_off, safe_skin_cnt) = if item.skin().offset
                != u32::MAX
                && (item.skin().offset as usize).saturating_add(item.skin().count as usize)
                    <= uploaded_skin_count
            {
                let p_off = if item.skin().previous != u32::MAX
                    && (item.skin().previous as usize).saturating_add(item.skin().count as usize)
                        <= uploaded_skin_count
                {
                    item.skin().previous
                } else {
                    item.skin().offset
                };
                (item.skin().offset, p_off, item.skin().count)
            } else {
                (u32::MAX, u32::MAX, 0)
            };

            let prev_model_idx =
                if item.dynamic() && dynamic_prev_models.len() < Self::MAX_DYNAMIC_PREV_MODELS {
                    let pm_idx = dynamic_prev_models.len() as u32;
                    let pr = mat4_to_rows3(item.previous_model_at(cam_wp));
                    dynamic_prev_models.push(GpuPrevModel {
                        row0: pr[0],
                        row1: pr[1],
                        row2: pr[2],
                    });
                    pm_idx
                } else {
                    u32::MAX
                };

            let m_scene = item.model_at(scene_origin);
            let rows = mat4_to_rows3(m_scene);
            let bc_scene = item.bounds_center_at(scene_origin);
            let inst = GpuDrawInstance {
                model_row0: rows[0],
                model_row1: rows[1],
                model_row2: rows[2],
                bounds_sphere: [bc_scene.x, bc_scene.y, bc_scene.z, item.bounds().radius],
                tint_packed: pack_unorm8x4(item.surface().tint),
                mesh_idx: meta.mesh_idx,
                material_idx: meta.mat_idx,
                prev_model_idx,
                skin_offset: safe_skin_off,
                prev_skin_offset: safe_prev_skin_off,
                flags_and_skin: meta.flags | (safe_skin_cnt.min(255) << 16),
                draw_group: meta.group,
                assembly_transform_offset: meta.asm_offset,
                assembly_transform_count: meta.asm_count,
                // Shared by motion history and the static shadow caster signature.
                motion_key: instances::history_key(item.entity(), meta.revision),
                motion_invalid: u32::from(
                    !item.motion_valid()
                        || (item.dynamic() && prev_model_idx == u32::MAX)
                        || safe_skin_cnt.min(255) != item.skin().count
                        || safe_prev_skin_off != item.skin().previous,
                ),
            };

            if meta.dag {
                cache.dag.add(slot_idx, &inst);
            }
            if self.force_full_instance_sync
                || s_usize >= old_len
                || cache.previous[s_usize] != inst
            {
                cache.previous[s_usize] = inst;
                dirty_patches.push(GpuInstancePatch {
                    dst_slot: slot_idx,
                    _p0: 0,
                    _p1: 0,
                    _p2: 0,
                    inst,
                });
            }
        }

        blocks::sync(
            cache,
            &blocks,
            scene_origin,
            self.force_full_instance_sync,
            &mut stats,
        );
        self.static_blocks = stats;
        let dirty_patches = &cache.patches;
        let dynamic_prev_models = &cache.motion;
        self.force_full_instance_sync = false;

        self.active_instance_count = total as u32;
        self.active_dag_instance_count = dag_inst_cnt;
        self.active_assembly_instance_count = asm_inst_cnt;
        self.active_skeletal_foliage_count = skeletal_foliage_cnt;
        self.max_scene_bvh_depth = max_bvh_depth.max(1);
        self.dirty_patch_count = dirty_patches.len() as u32;

        // Culling atomically increments per-batch instance counts from zero.
        let init_indirect = &mut cache.indirect;
        init_indirect.extend(self.draw_batches.iter().map(|b| DrawIndexedIndirectCmd {
            index_count: b.index_count,
            instance_count: 0,
            first_index: 0,
            vertex_offset: 0,
            first_instance: 0,
        }));

        let indexed = self
            .draw_batches
            .iter()
            .map(|b| u64::from(b.index_count / 3) * u64::from(b.instance_count))
            .sum::<u64>();
        self.candidate_triangles = crate::streaming::TriangleCandidates {
            indexed,
            clustered: tri_sum - indexed,
        };

        let fb = &mut self.frame_bufs[slot];
        let slots = cache.dag.finish();
        debug_assert_eq!(slots.len(), dag_inst_cnt as usize);
        if !slots.is_empty() {
            fb.dag_indices_buf
                .write_mapped(0, bytemuck::cast_slice(slots))?;
        }
        if !dirty_patches.is_empty() {
            fb.dirty_patches_buf
                .write_mapped(0, bytemuck::cast_slice(dirty_patches))?;
        }
        if !dynamic_prev_models.is_empty() {
            fb.prev_models_buf
                .write_mapped(0, bytemuck::cast_slice(dynamic_prev_models))?;
        }
        if !init_indirect.is_empty() {
            fb.draw_groups_buf
                .write_mapped(0, bytemuck::cast_slice(&cache.groups))?;
            let ind_bytes = bytemuck::cast_slice(init_indirect);
            fb.indirect_main_buf.write_mapped(0, ind_bytes)?;
            fb.indirect_pass2_buf.write_mapped(0, ind_bytes)?;
            fb.indirect_near_buf.write_mapped(0, ind_bytes)?;
            fb.indirect_far_buf.write_mapped(0, ind_bytes)?;
        }
        Ok(())
    }

    pub(crate) fn write_view(
        &mut self,
        slot: usize,
        snapshot: &RenderSnapshot,
        config: &crate::RenderConfig,
        shadows_enabled: bool,
    ) -> Result<()> {
        let budgets = config.page_budgets;
        let cam_wp = snapshot.camera.world_pos;
        let scene_origin_delta = (cam_wp - self.scene_origin).as_vec3();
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
        let atmosphere = config.atmosphere_frame(
            cam_wp,
            snapshot.time.game_end_s,
            self.targets.slots.cloud_field_s,
            key,
        )?;
        let weather_revision = atmosphere.revision();
        let frustum_planes = cam.frustum_planes();
        let light_count = self.active_light_count;
        let cell = f64::from(crate::layout::draw_flags::WORLD_LIGHT_CELL);
        let anchor = (cam_wp / cell).floor();
        let sky_revision = self.key_history.update(primary, weather_revision);

        let direction = (cam.target - cam.world_pos).as_vec3().normalize_or_zero();
        let view_key = ViewKey {
            size: [cam.width, cam.height],
            projection: [
                cam.fov_y_rad.to_bits(),
                cam.aspect.to_bits(),
                cam.near.to_bits(),
            ],
            // The scene-linear signals are independent of display exposure
            // and proposal selection. Restarted reservoirs reject skipped
            // frames and the reflection history tags its ray convention.
            // Do not reset world caches, motion or other active signals.
            options: crate::RenderOptions {
                exposure: crate::CameraExposure::Auto,
                restir: crate::ResamplingOptions::default(),
                ..config.options
            },
            taa: config.enable_taa,
            shadows: config.shadows_enabled(),
            atmosphere: weather_revision,
            surface_epoch: self.surfaces.edits,
        };
        let prev_eye = (self.last_cam_world_pos - cam_wp).as_vec3();
        let prev_jitter = self.previous_jitter;
        // Changing a rendering algorithm invalidates its samples, not the
        // camera adaptation or the elapsed time for world displacement.
        let pipeline_changed = self.previous_view != Some(view_key);
        let camera_cut = snapshot.time.resets_history()
            || snapshot.time.frame_id <= 1
            || direction.dot(self.last_view_direction) < 0.7
            || snapshot.time.frame_id != self.last_frame_index.wrapping_add(1)
            || (cam_wp - self.last_cam_world_pos).length() > 25.0;
        self.previous_view = Some(view_key);
        self.previous_jitter = cam.jitter_ndc;
        self.last_view_direction = direction;
        self.last_cam_world_pos = cam_wp;
        self.last_frame_index = snapshot.time.frame_id;
        self.reset_reconstruction = camera_cut || pipeline_changed;
        let mut camera_flags = if self.reset_reconstruction {
            CAMERA_FLAG_RESET_HISTORY
        } else {
            0
        };

        if camera_cut {
            camera_flags |= crate::layout::draw_flags::CAMERA_FLAG_CAMERA_CUT;
        }
        if matches!(
            config.options.rays,
            crate::SecondaryRays::Auto | crate::SecondaryRays::Hardware
        ) && self.device.mega.is_some()
        {
            camera_flags |= crate::layout::draw_flags::CAMERA_FLAG_HARDWARE_TRACE;
        }
        if config.shadows_enabled() {
            camera_flags |= crate::layout::draw_flags::CAMERA_FLAG_SUN_SHADOW;
        }
        if config.local_shadows_enabled() {
            camera_flags |= crate::layout::draw_flags::CAMERA_FLAG_LOCAL_SHADOW;
        }
        let mesh_table_bda = self.mesh_table_buf.device_address;
        let instances_gpu_bda = self.instances_gpu_buf.device_address;
        let skins_gpu_bda = self.frame_bufs[slot].skins_gpu_buf.device_address;
        let stats = self.geom_streaming.stats;
        let demand = stats.active_used_pages + stats.feedback_requests;
        self.geometry_error_scale = self
            .geometry_quality
            .update(demand as f32 / GeometryStreamingSystem::MAX_STREAMING_PAGES as f32);
        let pressure = self.last_gpu_feedback.shadow_pressure();
        let shadow_scale = self.shadow_quality.update(pressure) * self.geometry_error_scale;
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
                self.targets.width,
                self.targets.height,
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
                self.max_scene_bvh_depth as f32,
            ],
            shadow_cascade_params: [100.0, 720.0, 0.16 * shadow_scale, 1.80 * shadow_scale],
            mesh_table_bda,
            prev_models_bda: self.frame_bufs[slot].prev_models_buf.device_address,
            svt_page_table_bda: self.vt.page_table_bda(),
            primary_shadow_light_idx: snapshot.scene.primary_shadow_light_idx,
            camera_flags,
            geom_root_table_bda: self.frame_bufs[slot].camera_buf.device_address
                + std::mem::offset_of!(CameraPacket, root_addresses) as u64,
            geom_stream_pool_bda: self.geom_streaming.stream_pool_bda(),
            feedback_mask: crate::paging::FEEDBACK_MASK,
            shadow_streaming: u32::from(shadows_enabled && budgets.shadow_geometry_installs > 0),
            geom_feedback_bda: self.frame_bufs[slot].geom_feedback_buf.device_address,
            geom_page_used_bits_bda: self.frame_bufs[slot].geom_page_used_bits_buf.device_address,
            assembly_transforms_bda: self.assembly_transforms_buf.device_address,
            cull_materials_bda: self.material_table_buf.device_address,
            world_lights: self.frame_bufs[slot].world_lights.device_address,
            world_light_grid: self.frame_bufs[slot].world_light_grid.device_address,
            cache_anchor: anchor.as_ivec3().to_array(),
            cache_fraction: (cam_wp - anchor * cell).as_vec3().to_array(),
            sky_revision,
            surface_epoch: self.surfaces.edits,
            primary_lights: self.frame_bufs[slot].lights_buf.device_address,
            sky_sh: self.sky_sh_buf.device_address,
            previous_eye: prev_eye.extend(0.).to_array(),
            previous_jitter: prev_jitter,
            atmosphere_bda: self.frame_bufs[slot].atmosphere_buf.device_address,
            expansion_groups: config
                .geometry
                .expansion_groups
                .min(GeometryTuning::MAX_EXPANSION_GROUPS),
            culling_flags: config.geometry.bits(),
            surface_bda: self.targets.surface_buf.device_address,
            vis_frame_bda: self.frame_bufs[slot].vis_frame_buf.device_address,
            cull_limits: [
                crate::GeometryStreamingSystem::BASE_ERROR_PX * self.geometry_error_scale,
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
        let vis64_bda = self.targets.vis64_buf.device_address;
        let shading_mask_bda = self.targets.shading_mask_buf.device_address;
        let vt_table_bda = self.vt.table_bda();
        let mat_table_bda = self.material_table_buf.device_address;
        let mut ws = config.world_surface;
        ws.weather_and_globals[2] = self.vt.stats.residency_mip_bias;
        // Displacement uses the render clock, which can pause or scrub independently of simulation.
        ws.weather_and_globals[3] = if camera_cut {
            0.0
        } else {
            snapshot.time.input.dt()
        };
        let fb = &mut self.frame_bufs[slot];
        fb.world_surface_buf
            .write_mapped(0, bytemuck::bytes_of(&ws))?;
        fb.atmosphere_buf
            .write_mapped(0, bytemuck::bytes_of(&atmosphere))?;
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
            mat_pixel_list_bda: self.targets.mat_pixel_list_buf.device_address,
            mat_bin_meta_bda: fb.mat_bin_meta_buf.device_address,
            mat_args_bda: fb.mat_args_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            shading_mask_bda,
            world_surface_bda,
            svt_feedback_bda: fb.svt_feedback_buf.device_address,
            soft_tri_p1_bda: fb.cluster_soft_tri_pass1_buf.device_address,
            soft_tri_p2_bda: fb.cluster_soft_tri_pass2_buf.device_address,
        };
        fb.vis_frame_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_vis_frame))?;
        fb.camera_buf.write_mapped(
            0,
            bytemuck::bytes_of(&CameraPacket {
                camera: gpu_cam,
                root_addresses: self.geom_streaming.root_addresses(),
            }),
        )?;
        fb.vsm_frame_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_vsm))?;
        Ok(())
    }
}
