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
    pub camera_fly_speed: f32,
    pub environment_controls: EnvironmentControls,
    pub(crate) frame_timeline: FrameTimelineHistory,
    pub(crate) last_frame_instant: Option<Instant>,
    pub(crate) smoothed_wall_ms: f32,
}

impl StudioState {
    pub fn new(viewport_extent: [u32; 2]) -> Self {
        Self {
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
            camera_fly_speed: 24.0,
            environment_controls: EnvironmentControls::default(),
            frame_timeline: FrameTimelineHistory::default(),
            last_frame_instant: None,
            smoothed_wall_ms: 16.6,
        }
    }
}
