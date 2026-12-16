//! Inspector commands and the read-only telemetry published to the UI.
//! No chunk collection or formatting is needed in a headless frame.
use super::*;
use crate::telemetry::{ChunkEntityEntry, ChunkInspectorSnapshot, TelemetrySnapshot, UiCommand};

impl EngineRuntime {
    fn set_denoise(&mut self, on: bool) {
        use engine_render_core::DenoiseMode;
        self.render_config.options.denoise = if on {
            DenoiseMode::RelaxAtrous
        } else {
            DenoiseMode::Off
        };
    }

    pub fn drain_ui_commands(&mut self, bridge: &mut EngineBridgeEnd) -> bool {
        while let Ok(cmd) = bridge.cmd_rx.try_recv() {
            match cmd {
                UiCommand::Shutdown => return false,
                UiCommand::SelectEntity(e) => self.selected_entity = e,
                UiCommand::InspectChunk(c) => {
                    self.inspected_chunk_target = c.map(Some);
                }
                UiCommand::InspectPersistentLayer => {
                    self.inspected_chunk_target = Some(None);
                }
                UiCommand::SetGpuProfile(n, mode) => {
                    self.render_thread.gpu_profiler.configure(n, mode)
                }
                UiCommand::SetShadowsEnabled(v) => self.render_config.enable_shadows = v,
                UiCommand::SetDenoiseEnabled(on) => self.set_denoise(on),
                UiCommand::SetTaaEnabled(v) => self.render_config.enable_taa = v,
                UiCommand::SetDayCycleEnabled(v) => {
                    self.day_cycle_enabled = v;
                    if v {
                        self.hour_override = None;
                    }
                }
                UiCommand::SetHourOfDay(h) => self.hour_override = Some(h.rem_euclid(24.0)),
                UiCommand::ExecuteConsole(line) => {
                    self.execute_console(&line);
                }
                UiCommand::SetViewportExtent(ext) => {
                    if ext[0] > 0 && ext[1] > 0 {
                        self.viewport_extent = ext;
                        self.render_thread.resize_swapchain(ext);
                    }
                }
            }
        }
        true
    }

    fn execute_console(&mut self, line: &str) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["denoise", "off"] => {
                self.set_denoise(false);
                self.console_log.push("denoise -> off".into());
            }
            ["denoise", "relax"] => {
                self.set_denoise(true);
                self.console_log.push("denoise -> relax".into());
            }
            ["shadows", "off"] => {
                self.render_config.enable_shadows = false;
                self.console_log.push("shadows -> off".into());
            }
            ["shadows", "on"] => {
                self.render_config.enable_shadows = true;
                self.console_log.push("shadows -> on".into());
            }
            ["time", h] => {
                if let Ok(val) = h.parse::<f32>() {
                    self.hour_override = Some(val.rem_euclid(24.0));
                    self.console_log.push(format!("time of day -> {:.2}", val));
                }
            }
            _ => {
                self.console_log.push(format!("cmd: {line}"));
            }
        }
        if self.console_log.len() > 24 {
            self.console_log.remove(0);
        }
    }

    pub(super) fn publish_telemetry(
        &mut self,
        br: &mut EngineBridgeEnd,
        frame: &Frame<'_>,
        outcome: &FrameOutcome,
        active_lights: u32,
        celestial_phase: &str,
    ) {
        let now = Instant::now();
        if let Some(prev) = self.last_frame_instant.replace(now) {
            let wall_ms = (now.duration_since(prev).as_secs_f32() * 1000.0).clamp(0.5, 250.0);
            self.smoothed_wall_ms = self.smoothed_wall_ms * 0.85 + wall_ms * 0.15;
        }
        let stream_stats = &frame.stream;
        let metrics = &outcome.metrics;
        let controls = self.world.resource::<crate::SceneControls>();
        // Refresh the full World Partition grid summary every 4 frames or on chunk transition
        if self.cached_chunk_summary.is_empty()
            || outcome.time.frame_id.is_multiple_of(4)
            || stream_stats.chunks_loaded_this_frame > 0
            || stream_stats.chunks_unloaded_this_frame > 0
        {
            self.cached_chunk_summary = self
                .world
                .chunk_grid_summary()
                .into_iter()
                .map(|(coord, res, entity_count, block_count)| ChunkSummaryItem {
                    coord: [coord.x, coord.z],
                    residency: res as u8,
                    entity_count,
                    block_count,
                })
                .collect();
        }
        let cam_cc = self.world.chunk_coord_for_pos(outcome.rendered_view.0);
        let inspected_chunk = self.build_inspected_chunk_snapshot();
        let slot = br.telemetry_tx.write_slot_mut();
        let frame_ms = self.smoothed_wall_ms.max(0.1);
        *slot = TelemetrySnapshot {
            time: outcome.time,
            query_stamp: outcome.query_stamp,
            simulation_stamp: outcome.simulation_stamp,
            fps: 1000.0 / frame_ms,
            gt_ms: outcome.gt_ms,
            rt_ms: metrics.rt_ms,
            rhi_ms: metrics.rhi.last_submit_ms,
            gpu_profile: self.render_thread.gpu_profiler.latest(),
            gpu_memory: metrics.gpu_memory,
            phys_ms: self.last_physics_output.step_ms,
            cpu_blocks_used: self.world.arena().used_blocks_count(),
            cpu_blocks_total: self.world.arena().total_blocks(),
            active_chunks: stream_stats.active_chunks,
            dormant_chunks: stream_stats.dormant_chunks,
            proxy_chunks: stream_stats.proxy_chunks,
            proxy_horizon_m: stream_stats.proxy_horizon_m,
            unloaded_chunks: stream_stats.unloaded_blueprints,
            chunk_size_m: self.world.config().chunk_size_m,
            camera_chunk: [cam_cc.x, cam_cc.z],
            camera_world_pos: outcome.rendered_view.0.to_array(),
            persistent_entities: self.world.persistent_entity_count(),
            total_entities: stream_stats.total_entities,
            migrations_this_frame: self.world.last_streaming_stats.migrations_this_frame,
            svt_tiles_resident: metrics.gpu_stream.svt_tiles_resident,
            svt_tiles_uploaded: metrics.gpu_stream.svt_tiles_uploaded_this_frame,
            active_lights,
            active_npcs: frame.active,
            active_physics_bodies: self.last_physics_output.active_body_count,
            rdg_executed_passes: metrics.rdg.executed_passes as u32,
            rdg_culled_passes: metrics.rdg.culled_dead_passes as u32,
            secondary_cmdbufs: metrics.rhi.secondary_cmdbufs_executed,
            hour_of_day: frame.camera.hour_of_day,
            celestial_phase: celestial_phase.to_owned(),
            gpu_name: self.render_thread.device_name.clone(),
            tour_enabled: self.tour_enabled,
            scene_hints: controls.map(|c| c.hints),
            scene_status: controls.map(|c| c.status),
            camera_fly_speed: self.camera_fly_speed,
            chunks: Arc::clone(&self.cached_chunk_summary),
            inspected_chunk,
            selected_entity: self.selected_entity,
            selected_details: self.describe_selected_entity(),
            console_log: self.console_log.clone(),
        };
        br.telemetry_tx.publish();
    }

    fn format_tags_short(&self, id: EntityId, tags: EntityTags) -> String {
        let mut parts: Vec<&'static str> = Vec::with_capacity(6);
        if tags.contains(EntityTags::PROXY_LAYER) {
            parts.push("PROXY");
        }
        if tags.contains(EntityTags::VOXEL_FOLIAGE) {
            parts.push("VOX");
        } else if tags.contains(EntityTags::WIND_ANIMATED) {
            parts.push("SKEL-FOL");
        }
        if tags.contains(EntityTags::UAF_ACTIVE)
            || self
                .world
                .component::<engine_world::SkeletonComponent>(id)
                .is_some()
        {
            parts.push("UAF");
        }
        if tags.contains(EntityTags::PHYSICS_ACTIVE) || tags.contains(EntityTags::DYNAMIC_BODY) {
            parts.push("PHYS");
        }
        if tags.contains(EntityTags::LIGHT) {
            parts.push("LIGHT");
        }
        if self
            .world
            .component::<engine_world::ClusterGeometryComponent>(id)
            .is_some_and(|c| c.mode == engine_world::GeometryMode::ClusterLod)
        {
            parts.push("DAG");
        }
        if parts.is_empty() {
            "STATIC".to_owned()
        } else {
            parts.join("·")
        }
    }

    fn build_inspected_chunk_snapshot(&self) -> Option<ChunkInspectorSnapshot> {
        let target = self.inspected_chunk_target?;
        let (coord_ivec, coord_arr, is_persistent) = match target {
            Some([gx, gz]) => (Some(glam::IVec3::new(gx, 0, gz)), [gx, gz], false),
            None => (None, [0, 0], true),
        };
        let (residency, block_count, total_entities, rows) =
            self.world.inspect_chunk_entities(coord_ivec, 160);
        let entities = rows
            .into_iter()
            .map(|(row, wpos, name)| ChunkEntityEntry {
                id: row.id,
                name,
                tags_summary: self.format_tags_short(row.id, row.tags),
                world_pos: wpos.to_array(),
                has_mesh: self
                    .world
                    .component::<engine_world::MeshComponent>(row.id)
                    .is_some()
                    || self
                        .world
                        .component::<engine_world::AssemblyComponent>(row.id)
                        .is_some(),
                has_physics: row.tags.contains(EntityTags::PHYSICS_ACTIVE)
                    || row.tags.contains(EntityTags::PHYSICS_CAPABLE),
                has_skeleton: self
                    .world
                    .component::<engine_world::SkeletonComponent>(row.id)
                    .is_some()
                    || row.tags.contains(EntityTags::WIND_ANIMATED),
                is_light: row.tags.contains(EntityTags::LIGHT),
                is_proxy: row.tags.contains(EntityTags::PROXY_LAYER),
            })
            .collect();
        Some(ChunkInspectorSnapshot {
            coord: coord_arr,
            is_persistent,
            residency: residency as u8,
            block_count,
            total_entities,
            entities,
        })
    }

    fn describe_selected_entity(&self) -> Vec<String> {
        let Some(id) = self.selected_entity else {
            return vec!["Click any entity in a chunk to inspect".into()];
        };
        let mut lines = Vec::new();
        if let Some(name) = self.world.name(id) {
            lines.push(format!("Entity: {name} (#{}:g{})", id.index, id.generation));
        }
        if let Some(pos) = self.world.world_position(id) {
            lines.push(format!(
                "WorldPos: ({:.2}, {:.2}, {:.2})",
                pos.x, pos.y, pos.z
            ));
        }
        if let Some(loc) = self.world.location(id) {
            if loc.persistent {
                lines.push(format!(
                    "Layer: Persistent | Block#{} Row#{}",
                    loc.block_id.0, loc.row_index
                ));
            } else {
                lines.push(format!(
                    "Chunk: ({}, {}) | Block#{} Row#{}",
                    loc.chunk_coord.x, loc.chunk_coord.z, loc.block_id.0, loc.row_index
                ));
            }
        }
        if let Some(row) = self.world.get_row(id) {
            lines.push(format!(
                "Tags: {} ({:#x})",
                self.format_tags_short(row.id, row.tags),
                row.tags.0
            ));
            lines.push(format!(
                "Scale: ({:.2}, {:.2}, {:.2}) | BoundsR: {:.1}m",
                row.transform.scl().x,
                row.transform.scl().y,
                row.transform.scl().z,
                row.bounds[3]
            ));
            lines.push(format!(
                "Mesh: {:#x} | Mat: {:#x}",
                self.world
                    .component::<engine_world::MeshComponent>(id)
                    .map_or(0, |v| v.0.0),
                self.world
                    .component::<engine_world::MaterialComponent>(id)
                    .map_or(0, |v| v.0.0)
            ));
        }
        lines
    }
}
