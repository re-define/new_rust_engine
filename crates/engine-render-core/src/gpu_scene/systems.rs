//! CPU systems consuming a frame's immutable render component columns.
use super::*;

impl GpuSceneCache {
    /// The render thread already waited for the retired slot's timeline value.
    pub(crate) fn receive_feedback(
        &mut self,
        slot: usize,
        snapshot: &RenderSnapshot,
    ) -> Result<()> {
        if snapshot.frame_index >= MAX_FRAMES_IN_FLIGHT as u64 {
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

    pub(crate) fn sync_instances(
        &mut self,
        slot: usize,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
    ) -> Result<()> {
        // 2. Chunk-quantized LWC Persistent Scene Origin (`1024m` snap -> static instances stay bit-identical!)
        let cam_wp = snapshot.camera.world_pos;
        if !self.scene_origin_initialized
            || (cam_wp - self.scene_origin).abs().max_element() > 1024.0
        {
            self.scene_origin = (cam_wp / 1024.0).floor() * 1024.0;
            self.scene_origin_initialized = true;
            self.force_full_instance_sync = true;
        }
        let scene_origin = self.scene_origin;

        // 2A. Upload referenced meshes & group traditional (non-DAG) items deterministically via `BTreeMap`
        // (eliminating per-frame O(N log N) sorting of all 28k+ snapshot items!).
        struct PreparedMeta<'a> {
            item: crate::RenderItem<'a>,
            mesh_idx: u32,
            mat_idx: u32,
            flags: u32,
            use_dag: bool,
            asm_offset: u32,
            asm_count: u32,
        }
        let mut prepared: Vec<PreparedMeta> = Vec::with_capacity(snapshot.scene.instance_count());
        type BatchKey = (AssetId, bool, bool);
        type BatchData = (vk::Buffer, vk::IndexType, u32, Vec<usize>);
        let mut trad_groups = BTreeMap::<BatchKey, BatchData>::new();
        let mut skeletal_foliage_cnt = 0u32;
        let mut voxel_foliage_cnt = 0u32;
        let mut dag_inst_cnt = 0u32;
        let mut asm_inst_cnt = 0u32;
        let mut max_bvh_depth = 1u32;
        let mut tri_sum = 0u64;

        for item in snapshot.scene.instances() {
            let mut flags = 0u32;
            if item.geometry().tags.contains(EntityTags::VOXEL_FOLIAGE) {
                flags |= INST_FLAG_FOLIAGE;
                if !item.dynamic() {
                    flags |= INST_FLAG_VSM_STATIC_SKIN;
                }
                voxel_foliage_cnt += 1;
            } else if item.geometry().tags.contains(EntityTags::WIND_ANIMATED) {
                flags |= INST_FLAG_FOLIAGE;
                if !item.dynamic() {
                    flags |= INST_FLAG_VSM_STATIC_SKIN;
                }
                skeletal_foliage_cnt += 1;
            }
            if item.geometry().tags.contains(EntityTags::WATER_EFFECT) {
                flags |= INST_FLAG_WATER;
            }
            let is_proxy = item.geometry().tags.contains(EntityTags::HLOD_PROXY);
            if is_proxy {
                flags |= INST_FLAG_HLOD_PROXY;
            }
            let cast_shadow = item.geometry().tags.contains(EntityTags::CAST_SHADOW);
            if cast_shadow {
                flags |= INST_FLAG_CAST_SHADOW_NEAR;
            }
            let far_shadow_caster =
                cast_shadow && (is_proxy || item.bounds().radius >= FAR_SHADOW_MIN_RADIUS_M);
            if far_shadow_caster {
                flags |= INST_FLAG_CAST_SHADOW_FAR;
            }

            if item.geometry().assembly.is_valid() {
                let Some((asm_offset, asm_count, asm_depth, asm_tris)) =
                    self.ensure_assembly_uploaded(item.geometry().assembly, assets)?
                else {
                    continue;
                };
                dag_inst_cnt += 1;
                asm_inst_cnt += 1;
                max_bvh_depth = max_bvh_depth.max(asm_depth);
                tri_sum += asm_tris;
                prepared.push(PreparedMeta {
                    item,
                    mesh_idx: 0,
                    mat_idx: 0,
                    flags,
                    use_dag: true,
                    asm_offset,
                    asm_count,
                });
                continue;
            }

            let Some((mesh_idx, i_buf, i_type, i_count, use_dag, mesh_bvh_depth)) =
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

            if use_dag {
                dag_inst_cnt += 1;
                max_bvh_depth = max_bvh_depth.max(mesh_bvh_depth);
            } else {
                let p_idx = prepared.len();
                trad_groups
                    .entry((item.geometry().mesh.id, cast_shadow, far_shadow_caster))
                    .or_insert_with(|| (i_buf, i_type, i_count, Vec::new()))
                    .3
                    .push(p_idx);
            }
            tri_sum += (i_count as u64) / 3;
            prepared.push(PreparedMeta {
                item,
                mesh_idx,
                mat_idx,
                flags,
                use_dag,
                asm_offset: 0,
                asm_count: 0,
            });
        }

        // Assign deterministic traditional draw batches & `visible_*` offsets
        self.draw_batches.clear();
        let mut trad_batch_map: Vec<(u32, u32)> = vec![(0, 0); prepared.len()];
        let mut trad_slot_cursor = 0u32;
        for ((_, cast_shadow, far_shadow_caster), (ib, it, ic, members)) in trad_groups {
            if self.draw_batches.len() >= Self::MAX_BATCHES {
                break;
            }
            let b_idx = self.draw_batches.len() as u32;
            let b_base = trad_slot_cursor;
            let count = members.len() as u32;
            for p_idx in members {
                trad_batch_map[p_idx] = (b_idx, b_base);
            }
            self.draw_batches.push(DrawBatch {
                batch_idx: b_idx,
                index_buffer: ib,
                index_type: it,
                index_count: ic,
                base_instance: b_base,
                instance_count: count,
                cast_shadow,
                far_shadow_caster,
            });
            trad_slot_cursor += count;
        }

        // 2B. Persistent `EntityId -> GPUScene slot` allocator with `INST_FLAG_TOMBSTONE` free-list!
        // Static entities keep identical slots across chunk streaming -> zero cascade dirty re-uploads!
        self.frame_stamp = self.frame_stamp.wrapping_add(1).max(1);
        let stamp = self.frame_stamp;
        let uploaded_skin_count = snapshot
            .scene
            .skin_matrices
            .len()
            .min(Self::MAX_SKIN_MATRICES);
        let mut dynamic_prev_models: Vec<GpuPrevModel> = Vec::with_capacity(256);
        let mut dirty_patches: Vec<GpuInstancePatch> = Vec::with_capacity(256);

        for (p_idx, meta) in prepared.iter().enumerate() {
            let item = meta.item;
            let slot_idx = if let Some(&existing) = self.entity_to_slot.get(&item.entity()) {
                existing
            } else if let Some(reused) = self.free_instance_slots.pop() {
                self.entity_to_slot.insert(item.entity(), reused);
                self.slot_to_entity[reused as usize] = Some(item.entity());
                reused
            } else if self.slot_to_entity.len() < Self::MAX_INSTANCES {
                let s = self.slot_to_entity.len() as u32;
                self.entity_to_slot.insert(item.entity(), s);
                self.slot_to_entity.push(Some(item.entity()));
                self.slot_seen_stamp.push(0);
                self.prev_instances_cpu.push(GpuDrawInstance {
                    flags_and_skin: INST_FLAG_TOMBSTONE,
                    ..Default::default()
                });
                s
            } else {
                break;
            };
            let s_usize = slot_idx as usize;
            if self.slot_seen_stamp[s_usize] == stamp {
                continue;
            }
            self.slot_seen_stamp[s_usize] = stamp;
            self.high_water_slot = self.high_water_slot.max(slot_idx + 1);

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
            let mut flags_and_skin = (meta.flags & 0xFFFF) | ((safe_skin_cnt.min(255)) << 16);
            if item.geometry().tags.contains(EntityTags::CLUSTER_LOD) {
                flags_and_skin |= INST_FLAG_CLUSTER_LOD;
            }
            let (cur_batch_idx, cur_batch_base) = if meta.use_dag {
                (0u32, 0u32)
            } else {
                trad_batch_map[p_idx]
            };
            let batch_and_base = (cur_batch_idx & 0xFFF) | ((cur_batch_base & 0xF_FFFF) << 12);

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
                flags_and_skin,
                batch_and_base,
                assembly_transform_offset: meta.asm_offset,
                assembly_transform_count: meta.asm_count,
                // Key follows the entity across GPU slot reuse, LOD and page changes.
                motion_key: item.entity().index ^ item.entity().generation.wrapping_mul(0x9e3779b9),
                motion_invalid: u32::from(
                    !item.motion_valid()
                        || (item.dynamic() && prev_model_idx == u32::MAX)
                        || safe_skin_cnt.min(255) != item.skin().count
                        || safe_prev_skin_off != item.skin().previous,
                ),
            };

            if self.force_full_instance_sync || self.prev_instances_cpu[s_usize] != inst {
                self.prev_instances_cpu[s_usize] = inst;
                dirty_patches.push(GpuInstancePatch {
                    dst_slot: slot_idx,
                    _p0: 0,
                    _p1: 0,
                    _p2: 0,
                    inst,
                });
            }
        }

        // Tombstone any entity that despawned or streamed out this frame & return its slot to the free-list!
        let tomb_inst = GpuDrawInstance {
            flags_and_skin: INST_FLAG_TOMBSTONE,
            ..Default::default()
        };
        for s_usize in 0..(self.high_water_slot as usize) {
            if let Some(eid) = self.slot_to_entity[s_usize]
                && self.slot_seen_stamp[s_usize] != stamp
            {
                self.entity_to_slot.remove(&eid);
                self.slot_to_entity[s_usize] = None;
                self.free_instance_slots.push(s_usize as u32);
                self.prev_instances_cpu[s_usize] = tomb_inst;
                dirty_patches.push(GpuInstancePatch {
                    dst_slot: s_usize as u32,
                    _p0: 0,
                    _p1: 0,
                    _p2: 0,
                    inst: tomb_inst,
                });
            }
        }
        while self.high_water_slot > 0
            && self.slot_to_entity[(self.high_water_slot - 1) as usize].is_none()
        {
            self.high_water_slot -= 1;
        }
        self.force_full_instance_sync = false;

        self.active_instance_count = self.high_water_slot;
        self.active_dag_instance_count = dag_inst_cnt;
        self.active_assembly_instance_count = asm_inst_cnt;
        self.active_skeletal_foliage_count = skeletal_foliage_cnt;
        self.active_voxel_foliage_count = voxel_foliage_cnt;
        self.max_scene_bvh_depth = max_bvh_depth.max(1);
        self.dirty_patch_count = dirty_patches.len() as u32;

        // Pre-seed indirect draw buffers (`instance_count = 0`; GPU compute culling atomically increments!)
        let init_indirect: Vec<DrawIndexedIndirectCmd> = self
            .draw_batches
            .iter()
            .map(|b| DrawIndexedIndirectCmd {
                index_count: b.index_count,
                instance_count: 0,
                first_index: 0,
                vertex_offset: 0,
                first_instance: 0,
            })
            .collect();

        self.total_triangles_drawn = tri_sum;

        let fb = &mut self.frame_bufs[slot];
        if !dirty_patches.is_empty() {
            fb.dirty_patches_buf
                .write_mapped(0, bytemuck::cast_slice(&dirty_patches))?;
        }
        if !dynamic_prev_models.is_empty() {
            fb.prev_models_buf
                .write_mapped(0, bytemuck::cast_slice(&dynamic_prev_models))?;
        }
        if !init_indirect.is_empty() {
            let ind_bytes = bytemuck::cast_slice(&init_indirect);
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
        let shadow_vp = cam.shadow_view_proj();
        let shadow_vp_far = cam.shadow_view_proj_far();
        let frustum_planes = cam.frustum_planes();
        let light_count = self.active_light_count;

        let direction = (cam.target - cam.world_pos).as_vec3().normalize_or_zero();
        let camera_cut = snapshot.frame_index <= 1
            || direction.dot(self.last_view_direction) < 0.7
            || snapshot.frame_index != self.last_frame_index.wrapping_add(1)
            || (cam_wp - self.last_cam_world_pos).length() > 25.0;
        self.last_view_direction = direction;
        self.last_cam_world_pos = cam_wp;
        self.last_frame_index = snapshot.frame_index;
        let camera_flags = if camera_cut {
            CAMERA_FLAG_RESET_HISTORY
        } else {
            0
        };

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
            shadow_view_proj: shadow_vp.to_cols_array_2d(),
            shadow_view_proj_far: shadow_vp_far.to_cols_array_2d(),
            frustum_planes,
            camera_world_pos: [
                cam.world_pos.x as f32,
                cam.world_pos.y as f32,
                cam.world_pos.z as f32,
                cam.time_s,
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
            sky_and_exposure: [0.5, 0.72, 1.0, cam.exposure_ev],
            screen_and_counts: [
                self.targets.width,
                self.targets.height,
                light_count,
                snapshot.frame_index as u32,
            ],
            jitter_and_flags: [
                cam.jitter_ndc[0],
                cam.jitter_ndc[1],
                config.taa_blend,
                config.denoise_mode as u32 as f32,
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
            geom_root_pool_bda: self.geom_streaming.root_pool_bda(),
            geom_stream_pool_bda: self.geom_streaming.stream_pool_bda(),
            feedback_mask: crate::paging::FEEDBACK_MASK,
            shadow_streaming: u32::from(shadows_enabled && budgets.shadow_geometry_installs > 0),
            geom_feedback_bda: self.frame_bufs[slot].geom_feedback_buf.device_address,
            geom_page_used_bits_bda: self.frame_bufs[slot].geom_page_used_bits_buf.device_address,
            assembly_transforms_bda: self.assembly_transforms_buf.device_address,
        };

        let mut gpu_vsm = cam.build_vsm_frame(snapshot.frame_index);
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
            cam.time_s - self.last_render_time_s
        };
        self.last_render_time_s = cam.time_s;
        let fb = &mut self.frame_bufs[slot];
        fb.world_surface_buf
            .write_mapped(0, bytemuck::bytes_of(&ws))?;
        fb.atmosphere_buf
            .write_mapped(0, bytemuck::bytes_of(&config.atmosphere))?;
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
            mat_pixel_list_bda: fb.mat_pixel_list_buf.device_address,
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
        fb.camera_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_cam))?;
        fb.vsm_frame_buf
            .write_mapped(0, bytemuck::bytes_of(&gpu_vsm))?;
        Ok(())
    }
}
