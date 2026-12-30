//! Editor & Citadel Studio UI state separated from core engine/simulation runtime (`StudioState`).
//!
//! Headless simulation (`engine_sim::SimRuntime`) never allocates or touches any Studio UI
//! selection, chunk inspection cache, day-cycle override, or frame timeline ring buffer.

use engine_core::EntityId;
use engine_telemetry::{
    ChunkSummaryItem, EnvironmentControls, FrameTimelineHistory, SceneProjectSnapshot,
};
use std::sync::Arc;
use std::time::Instant;

/// Interactive Studio / Editor presentation & inspection state owned by `EngineRuntime`.
pub struct StudioState {
    /// Active inspector subscription. None leaves only the viewport and console.
    pub panel: Option<&'static str>,
    pub hud: crate::HudSettings,
    pub console_reply: Option<(u64, Arc<str>)>,
    pub selected_entity: Option<EntityId>,
    /// Currently inspected chunk in the `gpui` World Partition Visualizer
    /// (`None` = closed, `Some(None)` = Persistent Layer, `Some(Some([gx,gy,gz]))` = spatial chunk).
    pub inspected_chunk_target: Option<Option<[i32; 3]>>,
    pub(crate) cached_chunk_summary: Arc<[ChunkSummaryItem]>,
    /// Latest Scene Project & Asset Manager snapshot published zero-copy into `TelemetrySections`.
    pub scene_project: Arc<SceneProjectSnapshot>,
    pub day_cycle_enabled: bool,
    pub tour_enabled: bool,
    /// Use the scene's current follow view for extraction. External shots keep
    /// the supplied camera by default, including while blending back to follow.
    pub use_scene_camera: bool,
    pub hour_override: Option<f32>,
    pub wind_override: Option<f32>,
    pub cloud_override: Option<f32>,
    pub viewport_extent: [u32; 2],
    pub environment_controls: EnvironmentControls,
    pub(crate) frame_timeline: FrameTimelineHistory,
    pub(crate) last_frame_instant: Option<Instant>,
    pub(crate) smoothed_wall_ms: f32,
}

impl StudioState {
    pub fn new(viewport_extent: [u32; 2]) -> Self {
        Self {
            panel: None,
            hud: crate::HudSettings::default(),
            console_reply: None,
            selected_entity: None,
            inspected_chunk_target: None,
            cached_chunk_summary: Arc::default(),
            scene_project: Arc::default(),
            day_cycle_enabled: true,
            tour_enabled: true,
            use_scene_camera: false,
            hour_override: None,
            wind_override: None,
            cloud_override: None,
            viewport_extent,
            environment_controls: EnvironmentControls::default(),
            frame_timeline: FrameTimelineHistory::default(),
            last_frame_instant: None,
            smoothed_wall_ms: 16.6,
        }
    }

    /// Latest console response travels with the immutable telemetry snapshot.
    pub fn reply(&mut self, message: impl Into<Arc<str>>) {
        let sequence = self
            .console_reply
            .as_ref()
            .map_or(1, |(n, _)| n.wrapping_add(1));
        self.console_reply = Some((sequence, message.into()));
    }

    pub(crate) fn subscribe(&mut self, panel: Option<&'static str>) {
        self.panel = panel;
        if panel != Some("chunks") {
            self.inspected_chunk_target = None;
            self.selected_entity = None;
            self.cached_chunk_summary = Arc::default();
        }
    }

    pub(crate) fn configure_hud(&mut self, patch: engine_telemetry::commands::SetHud) {
        let hud = &mut self.hud;
        hud.visible = patch.visible.unwrap_or(hud.visible);
        hud.stats = patch.stats.unwrap_or(hud.stats);
        hud.ecs = patch.ecs.unwrap_or(hud.ecs);
        hud.streaming = patch.streaming.unwrap_or(hud.streaming);
        hud.crosshair = patch.crosshair.unwrap_or(hud.crosshair);
    }

    /// Measure wall time even for paused simulation and offscreen HUD captures.
    pub(crate) fn sample_wall_time(&mut self) {
        let now = Instant::now();
        let elapsed = self
            .last_frame_instant
            .replace(now)
            .map_or(self.smoothed_wall_ms, |prev| {
                (now.duration_since(prev).as_secs_f32() * 1000.0).clamp(0.5, 250.0)
            });
        self.smoothed_wall_ms += 0.15 * (elapsed - self.smoothed_wall_ms);
        self.frame_timeline
            .push(engine_telemetry::FrameTimingSample {
                frame_ms: elapsed,
                hitch: false,
            });
    }
}
