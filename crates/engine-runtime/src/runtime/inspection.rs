//! Inspector commands and the read-only telemetry published to the UI.
//! No chunk collection or formatting is needed in a headless frame.
mod animation;

use super::{EngineRuntime, FrameOutcome};
use crate::render_thread::RenderThreadMetrics;
use crate::telemetry::{
    ChunkEntityEntry, ChunkInspectorSnapshot, ChunkSummaryItem, EngineBridgeEnd,
    SelectedEntityAssets, StudioControlState, TelemetrySections, TelemetrySnapshot, UiCommand,
};
use engine_core::{EntityId, EntityTags};
use engine_world::StreamingStats;
use std::sync::Arc;

pub(super) struct TelemetryFrameContext<'a> {
    pub stream_stats: &'a StreamingStats,
    pub hour_of_day: f32,
    pub wind_strength: f32,
    pub active_npcs: u32,
    pub outcome: &'a FrameOutcome,
    pub active_lights: u32,
    pub celestial_phase: &'a str,
}

impl EngineRuntime {
    pub fn drain_ui_commands(&mut self, bridge: &mut EngineBridgeEnd) -> bool {
        self.drain_ui_commands_with(bridge, |_, _| {})
    }

    /// Drain queued UI commands through [`crate::UiCommandRegistry`], forwarding unrecognized
    /// custom commands to `custom_handler`.
    pub fn drain_ui_commands_with(
        &mut self,
        bridge: &mut EngineBridgeEnd,
        mut custom_handler: impl FnMut(&mut Self, UiCommand),
    ) -> bool {
        let mut registry = std::mem::take(&mut self.ui_commands);
        let mut keep_running = true;
        while let Ok(cmd) = bridge.cmd_rx.try_recv() {
            match registry.dispatch(self, cmd) {
                Ok(true) => {}
                Ok(false) => {
                    keep_running = false;
                    break;
                }
                Err(unhandled) => custom_handler(self, unhandled),
            }
        }
        let added = std::mem::replace(&mut self.ui_commands, registry);
        if !added.is_empty() {
            self.ui_commands.merge_from(added);
        }
        keep_running
    }

    pub(super) fn publish_telemetry(
        &mut self,
        br: &mut EngineBridgeEnd,
        ctx: TelemetryFrameContext<'_>,
    ) {
        let TelemetryFrameContext {
            stream_stats,
            hour_of_day,
            wind_strength,
            active_npcs,
            outcome,
            active_lights,
            celestial_phase,
        } = ctx;
        let metrics = &outcome.metrics;
        let panel = self.studio.panel;
        let gpu_profile = if panel == Some("gpu") {
            self.render_thread.gpu_profiler.latest()
        } else {
            None
        };
        self.studio.environment_controls.hour_of_day = hour_of_day;
        self.studio.environment_controls.wind_strength = wind_strength;
        let inspecting = panel == Some("chunks");
        if inspecting {
            self.refresh_chunk_summary(outcome.time.frame_id, stream_stats);
        }
        let controls = self.sim.world.resource::<crate::SceneControls>();
        let phys_out = self.sim.last_physics_output();
        let cam_cc = self.sim.world.chunk_coord_for_pos(outcome.rendered_view.0);
        let mut sections = self.control_sections();
        if panel == Some("timeline") {
            sections.insert(self.timeline_snapshot(metrics));
        }
        // Scene revision also invalidates standalone asset preview windows.
        sections.insert_arc(Arc::clone(&self.studio.scene_project));
        let (inspected_chunk, selected_details) = if inspecting {
            (
                self.build_inspected_chunk_snapshot(),
                self.describe_selected_entity(&mut sections),
            )
        } else {
            (None, Vec::new())
        };
        let slot = br.telemetry_tx.write_slot_mut();
        let mut gpu_name = std::mem::take(&mut slot.gpu_name);
        if gpu_name != self.render_thread.device_name {
            gpu_name.clone_from(&self.render_thread.device_name);
        }
        let mut phase_buf = std::mem::take(&mut slot.celestial_phase);
        phase_buf.clear();
        phase_buf.push_str(celestial_phase);
        let frame_ms = self.studio.smoothed_wall_ms.max(0.1);
        let hlod = self
            .sim
            .world
            .resource::<engine_world::static_scene::StaticScene>()
            .and_then(|scene| scene.archive_stats())
            .unwrap_or_default();
        *slot = TelemetrySnapshot {
            time: outcome.time,
            fps: 1000.0 / frame_ms,
            gt_ms: outcome.gt_ms,
            rt_ms: metrics.rt_ms,
            rhi_ms: metrics.rhi.last_submit_ms,
            gpu_profile,
            gpu_memory: metrics.gpu_memory,
            phys_ms: phys_out.step_ms,
            cpu_blocks_used: self.world.arena().used_blocks_count(),
            cpu_blocks_total: self.world.arena().total_blocks(),
            activated_chunks: stream_stats.activated_chunks,
            loaded_chunks: stream_stats.loaded_chunks,
            unloaded_chunks: stream_stats.unloaded_blueprints,
            pending_reads: stream_stats.pending_reads,
            pending_bytes: stream_stats.pending_read_bytes,
            ready_bytes: stream_stats.ready_bytes,
            deferred_transitions: stream_stats.deferred_transitions,
            total_agents: self.sim.agent_ids().len() as u32,
            active_agents: self.sim.agent_counts().active as u32,
            console_reply: self.studio.console_reply.clone(),
            hlod_horizon_m: stream_stats.hlod_horizon_m,
            hlod_resident_meshes: hlod.resident_meshes,
            hlod_pending_meshes: hlod.pending_meshes,
            hlod_decoded_bytes: hlod.decoded_bytes,
            hlod_over_budget_bytes: hlod.over_budget_bytes,
            hlod_evictions: hlod.evictions,
            fast_geo_slots: self.sim.extraction_cache.fast_geo_slot_stats(),
            fast_geo_pages: stream_stats.fast_geo_pages,
            fast_geo_clusters: stream_stats.fast_geo_clusters,
            fast_geo_instances: stream_stats.fast_geo_instances,
            chunk_size_m: self.world.config().chunk_size_m,
            camera_chunk: [cam_cc.x, cam_cc.z],
            persistent_entities: self.world.persistent_entity_count(),
            total_entities: stream_stats.total_entities,
            migrations_this_frame: self.world.last_streaming_stats.migrations_this_frame,
            dormant_entities: stream_stats.dormant_entities,
            archived_this_frame: stream_stats.archived_this_frame,
            restored_this_frame: stream_stats.restored_this_frame,
            retained_dynamic_entities: stream_stats.retained_dynamic_entities,
            svt_tiles_resident: metrics.gpu_stream.svt_tiles_resident,
            svt_tiles_uploaded: metrics.gpu_stream.svt_tiles_uploaded_this_frame,
            active_lights,
            active_npcs,
            active_physics_bodies: phys_out.active_body_count,
            rdg_executed_passes: metrics.rdg.executed_passes as u32,
            rdg_culled_passes: metrics.rdg.culled_dead_passes as u32,
            secondary_cmdbufs: metrics.rhi.secondary_cmdbufs_executed,
            celestial_phase: phase_buf,
            gpu_name,
            tour_enabled: self.studio.tour_enabled,
            scene_hints: controls.map(|c| c.hints),
            scene_status: controls.map(|c| c.status),
            chunks: Arc::clone(&self.studio.cached_chunk_summary),
            inspected_chunk,
            selected_entity: self.studio.selected_entity,
            selected_details,
            sections,
        };
        br.telemetry_tx.publish();
    }

    fn refresh_chunk_summary(&mut self, frame_id: u64, stream_stats: &StreamingStats) {
        // Refresh the full World Partition grid summary every 4 frames or on chunk transition
        if self.studio.cached_chunk_summary.is_empty()
            || frame_id.is_multiple_of(4)
            || stream_stats.chunks_loaded_this_frame > 0
            || stream_stats.chunks_unloaded_this_frame > 0
        {
            self.studio.cached_chunk_summary = self
                .sim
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
    }

    fn control_sections(&self) -> TelemetrySections {
        let mut sections = TelemetrySections::default();
        if self.studio.panel == Some("controls") {
            sections.insert(StudioControlState {
                shadows_enabled: self.render_config.shadows_enabled(),
                denoise_enabled: !matches!(
                    self.render_config.denoiser(),
                    engine_render_core::DenoiseMode::Off
                ),
                taa_enabled: self.render_config.enable_taa,
                day_cycle_enabled: self.studio.day_cycle_enabled,
            });
        } else if self.studio.panel == Some("environment") {
            sections.insert(self.studio.environment_controls);
        }
        sections
    }

    fn timeline_snapshot(
        &self,
        metrics: &RenderThreadMetrics,
    ) -> engine_telemetry::FrameTimelineHistory {
        // Only the bounded timing samples live across frames. Populate the outgoing
        // snapshot with the Gantt labels once, never clone the previous frame's bars.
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
                byte_start: b.byte_start,
                byte_end: b.byte_end,
                first_use: b.first_use,
                last_use: b.last_use,
                touches_async: b.async_start.is_some(),
            })
            .collect();
        let mut history = self.studio.frame_timeline.clone();
        history.update_rdg_summary(engine_telemetry::RdgTelemetrySummary {
            transient_physical_bytes: transient_physical,
            transient_saved_bytes: metrics.rdg.transient_heap_saved_bytes,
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
        history
    }

    fn format_tags_short(&self, id: EntityId, tags: EntityTags) -> String {
        let mut labels = String::with_capacity(32);
        let mut add = |tag: &str| {
            if !labels.is_empty() {
                labels.push('·');
            }
            labels.push_str(tag);
        };
        if tags.contains(EntityTags::VOXEL_FOLIAGE) {
            add("VOX");
        } else if tags.contains(EntityTags::WIND_ANIMATED) {
            add("SKEL-FOL");
        }
        if tags.contains(EntityTags::UAF_ACTIVE)
            || self
                .world
                .component::<engine_world::SkeletonComponent>(id)
                .is_some()
        {
            add("UAF");
        }
        if tags.contains(EntityTags::PHYSICS_ACTIVE) || tags.contains(EntityTags::DYNAMIC_BODY) {
            add("PHYS");
        }
        if tags.contains(EntityTags::LIGHT) {
            add("LIGHT");
        }
        if self
            .world
            .component::<engine_world::ClusterGeometryComponent>(id)
            .is_some_and(|c| c.mode != engine_world::GeometryMode::Traditional)
        {
            add("DAG");
        }
        if labels.is_empty() {
            labels.push_str("STATIC");
        }
        labels
    }

    fn build_inspected_chunk_snapshot(&self) -> Option<ChunkInspectorSnapshot> {
        let target = self.studio.inspected_chunk_target?;
        let (coord_ivec, coord_arr, is_persistent) = match target {
            Some([gx, gy, gz]) => (Some(glam::IVec3::new(gx, gy, gz)), [gx, gz], false),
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

    fn describe_selected_entity(&self, sections: &mut TelemetrySections) -> Vec<String> {
        let Some(id) = self.studio.selected_entity else {
            return vec!["Click any entity in a chunk to inspect".into()];
        };
        let mesh = self
            .world
            .component::<engine_world::MeshComponent>(id)
            .map(|v| v.0)
            .filter(|id| id.is_valid());
        let material = self
            .world
            .component::<engine_world::MaterialComponent>(id)
            .map(|v| v.0)
            .filter(|id| id.is_valid());
        sections.insert(SelectedEntityAssets { mesh, material });
        let mut lines = Vec::with_capacity(6);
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
            let cc = loc.chunk_coord();
            if loc.is_persistent() {
                lines.push(format!(
                    "Layer: Persistent | Block#{} Row#{}",
                    loc.block_id.0, loc.row_index
                ));
            } else if cc.y != 0 {
                lines.push(format!(
                    "Chunk: ({}, {}, {}) | Block#{} Row#{}",
                    cc.x, cc.y, cc.z, loc.block_id.0, loc.row_index
                ));
            } else {
                lines.push(format!(
                    "Chunk: ({}, {}) | Block#{} Row#{}",
                    cc.x, cc.z, loc.block_id.0, loc.row_index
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
                mesh.map_or(0, |id| id.0),
                material.map_or(0, |id| id.0)
            ));
        }
        lines
    }
}
