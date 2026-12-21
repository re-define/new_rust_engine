//! Inspector commands and the read-only telemetry published to the UI.
//! No chunk collection or formatting is needed in a headless frame.
use super::*;
use crate::telemetry::{
    ChunkEntityEntry, ChunkInspectorSnapshot, FrameTimingSample, StudioControlState,
    TelemetrySections, TelemetrySnapshot, UiCommand, commands as ui_cmd,
};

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
        self.drain_ui_commands_with(bridge, |_| {})
    }

    /// Drain queued UI commands, forwarding unrecognized custom commands to `custom_handler`.
    pub fn drain_ui_commands_with(
        &mut self,
        bridge: &mut EngineBridgeEnd,
        mut custom_handler: impl FnMut(UiCommand),
    ) -> bool {
        while let Ok(cmd) = bridge.cmd_rx.try_recv() {
            if cmd.is::<ui_cmd::Shutdown>() {
                return false;
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::SelectEntity>() {
                self.selected_entity = c.0;
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::InspectChunk>() {
                self.inspected_chunk_target = c.0.map(Some);
            } else if cmd.is::<ui_cmd::InspectPersistentLayer>() {
                self.inspected_chunk_target = Some(None);
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::SetGpuProfile>() {
                self.render_thread.gpu_profiler.configure(c.0, c.1);
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::SetShadowsEnabled>() {
                self.render_config.enable_shadows = c.0;
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::SetDenoiseEnabled>() {
                self.set_denoise(c.0);
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::SetTaaEnabled>() {
                self.render_config.enable_taa = c.0;
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::SetDayCycleEnabled>() {
                self.day_cycle_enabled = c.0;
                if c.0 {
                    self.hour_override = None;
                }
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::SetEnvironment>() {
                let env = c.0;
                if (env.hour_of_day - self.environment_controls.hour_of_day).abs() > 1e-3 {
                    self.day_cycle_enabled = false;
                    self.hour_override = Some(env.hour_of_day.rem_euclid(24.0));
                }
                self.render_config.options.exposure = if env.exposure_ev.abs() < 1e-3 {
                    engine_render_core::CameraExposure::Auto
                } else {
                    engine_render_core::CameraExposure::Fixed {
                        gain_ev: env.exposure_ev.clamp(-8.0, 8.0),
                    }
                };
                self.render_config.atmosphere.fog_height_params[1] =
                    (0.00022 * env.fog_density.clamp(0.0, 4.0)).max(0.0);
                self.render_config.options.fog = if env.fog_density > 0.01 {
                    engine_render_core::FogMode::Scene
                } else {
                    engine_render_core::FogMode::Off
                };
                self.render_config.atmosphere.cloud_layer[2] = env.cloud_coverage.clamp(0.0, 1.0);
                self.render_config.options.clouds = if env.cloud_coverage > 0.01 {
                    engine_render_core::CloudMode::Scene
                } else {
                    engine_render_core::CloudMode::Clear
                };
                let reload_count = self.environment_controls.shader_reload_count;
                self.environment_controls = env;
                self.environment_controls.shader_reload_count = reload_count;
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::SetDebugView>() {
                self.environment_controls.debug_view = c.0;
            } else if cmd.is::<ui_cmd::ReloadShaders>() {
                self.environment_controls.shader_reload_count = self
                    .environment_controls
                    .shader_reload_count
                    .saturating_add(1);
                self.render_config.capture_graph = true;
            } else if let Some(c) = cmd.downcast_ref::<ui_cmd::SetViewportExtent>() {
                let ext = c.0;
                if ext[0] > 0 && ext[1] > 0 {
                    self.viewport_extent = ext;
                    self.render_thread.resize_swapchain(ext);
                }
            } else {
                custom_handler(cmd);
            }
        }
        true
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
        let mut raw_wall_ms = self.smoothed_wall_ms;
        if let Some(prev) = self.last_frame_instant.replace(now) {
            let wall_ms = (now.duration_since(prev).as_secs_f32() * 1000.0).clamp(0.5, 250.0);
            raw_wall_ms = wall_ms;
            self.smoothed_wall_ms = self.smoothed_wall_ms * 0.85 + wall_ms * 0.15;
        }
        let stream_stats = &frame.stream;
        let metrics = &outcome.metrics;
        let gpu_profile = self.render_thread.gpu_profiler.latest();
        let gpu_ms = gpu_profile
            .as_ref()
            .map(|g| {
                g.batches
                    .iter()
                    .filter_map(|b| b.duration_ms())
                    .sum::<f64>() as f32
            })
            .unwrap_or(0.0);
        self.frame_timeline.push(FrameTimingSample {
            frame_id: outcome.time.frame_id,
            gt_ms: outcome.gt_ms,
            rt_ms: metrics.rt_ms,
            rhi_ms: metrics.rhi.last_submit_ms,
            gpu_ms,
            phys_ms: self.last_physics_output.step_ms,
            frame_ms: raw_wall_ms,
            hitch: false,
        });
        let transient_physical = metrics
            .gpu_memory
            .allocations
            .usage(engine_telemetry::MemoryClass::Transient)
            .bytes;
        let gantt = metrics
            .rdg
            .gantt
            .iter()
            .map(|b| engine_telemetry::RdgGanttEntry {
                name: b.name.clone(),
                is_buffer: b.is_buffer,
                heap_id: b.heap_id,
                byte_start: b.byte_start,
                byte_end: b.byte_end,
                first_use: b.first_use,
                last_use: b.last_use,
                touches_async: b.async_start.is_some(),
            })
            .collect();
        self.frame_timeline
            .update_rdg_summary(engine_telemetry::RdgTelemetrySummary {
                transient_physical_bytes: transient_physical,
                transient_saved_bytes: metrics.rdg.transient_heap_saved_bytes,
                buffer_transient_physical_bytes: metrics.rdg.transient_buffer_physical_bytes,
                buffer_transient_saved_bytes: metrics.rdg.transient_buffer_saved_bytes,
                executed_passes: metrics.rdg.executed_passes as u32,
                merged_render_passes: metrics.rdg.merged_render_passes as u32,
                merged_render_passes_hoisted: metrics.rdg.merged_render_passes_hoisted as u32,
                async_compute_passes: metrics.rdg.async_compute_passes as u32,
                transfer_passes: metrics.rdg.transfer_passes as u32,
                cross_queue_forks: metrics.rdg.cross_queue_forks as u32,
                parallel_recorded_passes: metrics.rdg.parallel_recorded_passes as u32,
                parallel_secondary_cmds: metrics.rdg.parallel_secondary_cmds as u32,
                bind_calls_saved: metrics.rhi.bind_calls_saved,
                placed_cache_hits: metrics.rdg.placed_cache_hits,
                placed_cache_misses: metrics.rdg.placed_cache_misses,
                barriers_input: metrics.rhi.barriers_input,
                barriers_submitted: metrics.rhi.barriers_submitted,
                gantt,
            });
        self.environment_controls.hour_of_day = frame.camera.hour_of_day;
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
            gpu_profile,
            gpu_memory: metrics.gpu_memory,
            phys_ms: self.last_physics_output.step_ms,
            cpu_blocks_used: self.world.arena().used_blocks_count(),
            cpu_blocks_total: self.world.arena().total_blocks(),
            activated_chunks: stream_stats.activated_chunks,
            loaded_chunks: stream_stats.loaded_chunks,
            unloaded_chunks: stream_stats.unloaded_blueprints,
            hlod_horizon_m: stream_stats.hlod_horizon_m,
            fast_geo_pages: stream_stats.fast_geo_pages,
            fast_geo_clusters: stream_stats.fast_geo_clusters,
            fast_geo_instances: stream_stats.fast_geo_instances,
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
            sections: {
                let mut sections = TelemetrySections::default();
                sections.insert(StudioControlState {
                    shadows_enabled: self.render_config.enable_shadows,
                    denoise_enabled: !matches!(
                        self.render_config.options.denoise,
                        engine_render_core::DenoiseMode::Off
                    ),
                    taa_enabled: self.render_config.enable_taa,
                    day_cycle_enabled: self.day_cycle_enabled,
                });
                sections.insert(self.environment_controls);
                sections.insert(self.frame_timeline.clone());
                sections
            },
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
                has_physics: row.tags.contains(EntityTags::PHYSICS_ACTIVE)
                    || row.tags.contains(EntityTags::PHYSICS_CAPABLE),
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
