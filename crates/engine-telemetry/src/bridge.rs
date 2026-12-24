use crossbeam_channel::{Receiver, Sender, unbounded};
use engine_core::EntityId;
use engine_core::time::{PhysicsStamp, QueryStamp};
use engine_jobs::{TripleBuffer, TripleReader, TripleWriter};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

/// Virtual key codes for `InputEvent::KeyState` shared between `gpui` UI and Game Thread.
pub mod input_keys {
    pub const KEY_W: u32 = 1;
    pub const KEY_S: u32 = 2;
    pub const KEY_A: u32 = 3;
    pub const KEY_D: u32 = 4;
    pub const KEY_E: u32 = 5;
    pub const KEY_Q: u32 = 6;
    pub const KEY_SPACE: u32 = 7;
    pub const KEY_SHIFT: u32 = 8;
    pub const KEY_CTRL: u32 = 9;
    pub const KEY_TOGGLE_TOUR: u32 = 10;
    pub const KEY_PAUSE: u32 = 11;
    pub const KEY_STEP: u32 = 12;
}

/// Lock-free input sample captured by `gpui` UI / OS thread and consumed by Game Thread.
#[derive(Clone, Copy, Debug)]
pub enum InputEvent {
    KeyState { code: u32, pressed: bool },
    MouseDelta { dx: f32, dy: f32 },
    Scroll { delta: f32 },
    Pan { dx: f32, dy: f32 },
    Reset,
    ToggleTour,
}

/// Open typed command envelope sent asynchronously from UI/Editor panels to the Game Thread.
/// Downstream games and Studio panels can dispatch arbitrary custom command structs via
/// [`UiCommand::new`] without modifying `engine-telemetry`.
pub struct UiCommand {
    type_id: TypeId,
    name: &'static str,
    payload: Box<dyn Any + Send + Sync>,
}

impl fmt::Debug for UiCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UiCommand")
            .field("name", &self.name)
            .field("type_id", &self.type_id)
            .finish()
    }
}

impl UiCommand {
    pub fn new<T: Send + Sync + 'static>(command: T) -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            name: std::any::type_name::<T>(),
            payload: Box::new(command),
        }
    }

    pub fn type_id(&self) -> TypeId {
        self.type_id
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn is<T: Send + Sync + 'static>(&self) -> bool {
        self.type_id == TypeId::of::<T>()
    }

    pub fn downcast_ref<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.payload.downcast_ref::<T>()
    }

    pub fn downcast<T: Send + Sync + 'static>(self) -> Result<T, Self> {
        if self.type_id == TypeId::of::<T>() {
            Ok(*self.payload.downcast::<T>().expect("matched TypeId"))
        } else {
            Err(self)
        }
    }

    pub fn select_entity(entity: Option<EntityId>) -> Self {
        Self::new(commands::SelectEntity(entity))
    }

    pub fn inspect_chunk(coord: Option<[i32; 2]>) -> Self {
        Self::new(commands::InspectChunk(coord))
    }

    pub fn inspect_chunk_3d(coord: Option<[i32; 3]>) -> Self {
        Self::new(commands::InspectChunk3D(coord))
    }

    pub fn inspect_persistent_layer() -> Self {
        Self::new(commands::InspectPersistentLayer)
    }

    pub fn set_viewport_extent(extent: [u32; 2]) -> Self {
        Self::new(commands::SetViewportExtent(extent))
    }

    pub fn set_gpu_profile(window: u32, mode: crate::GpuProfileMode) -> Self {
        Self::new(commands::SetGpuProfile(window, mode))
    }

    pub fn set_shadows_enabled(enabled: bool) -> Self {
        Self::new(commands::SetShadowsEnabled(enabled))
    }

    pub fn set_denoise_enabled(enabled: bool) -> Self {
        Self::new(commands::SetDenoiseEnabled(enabled))
    }

    pub fn set_taa_enabled(enabled: bool) -> Self {
        Self::new(commands::SetTaaEnabled(enabled))
    }

    pub fn set_day_cycle_enabled(enabled: bool) -> Self {
        Self::new(commands::SetDayCycleEnabled(enabled))
    }

    pub fn set_environment(controls: EnvironmentControls) -> Self {
        Self::new(commands::SetEnvironment(controls))
    }

    pub fn set_debug_view(mode: DebugViewMode) -> Self {
        Self::new(commands::SetDebugView(mode))
    }

    pub fn reload_shaders() -> Self {
        Self::new(commands::ReloadShaders)
    }

    pub fn shutdown() -> Self {
        Self::new(commands::Shutdown)
    }
}

/// Interactive Studio Look-Dev debug visualization mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DebugViewMode {
    #[default]
    Lit,
    VisBuffer,
    Overdraw,
    WorldCache,
    VsmPages,
    MotionVectors,
    Roughness,
    Normals,
}

impl DebugViewMode {
    pub const ALL: [Self; 8] = [
        Self::Lit,
        Self::VisBuffer,
        Self::Overdraw,
        Self::WorldCache,
        Self::VsmPages,
        Self::MotionVectors,
        Self::Roughness,
        Self::Normals,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Lit => "Lit",
            Self::VisBuffer => "VisBuf",
            Self::Overdraw => "Overdraw",
            Self::WorldCache => "WorldCache",
            Self::VsmPages => "VSM",
            Self::MotionVectors => "Motion",
            Self::Roughness => "Rough",
            Self::Normals => "Normal",
        }
    }
}

/// Live Look-Dev environment parameters synchronized between `engine-ui` and `engine-runtime`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvironmentControls {
    pub hour_of_day: f32,
    pub exposure_ev: f32,
    pub cloud_coverage: f32,
    pub wind_strength: f32,
    pub debug_view: DebugViewMode,
    pub shader_reload_count: u32,
}

impl Default for EnvironmentControls {
    fn default() -> Self {
        Self {
            hour_of_day: 16.5,
            exposure_ev: 0.0,
            cloud_coverage: 0.35,
            wind_strength: 1.0,
            debug_view: DebugViewMode::Lit,
            shader_reload_count: 0,
        }
    }
}

/// Single frame timing sample stored inside `FrameTimelineHistory`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameTimingSample {
    pub frame_id: u64,
    pub gt_ms: f32,
    pub rt_ms: f32,
    pub rhi_ms: f32,
    pub gpu_ms: f32,
    pub phys_ms: f32,
    pub frame_ms: f32,
    pub hitch: bool,
}

/// One resource bar in the 2D RDG Transient Memory Aliasing Gantt timeline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RdgGanttEntry {
    pub name: String,
    pub is_buffer: bool,
    pub heap_id: u32,
    pub byte_start: u64,
    pub byte_end: u64,
    pub first_use: u32,
    pub last_use: u32,
    pub touches_async: bool,
}

/// Snapshot of compiled RDG & RHI efficiency metrics published per frame to Studio UI.
#[derive(Clone, Debug, Default)]
pub struct RdgTelemetrySummary {
    pub transient_physical_bytes: u64,
    pub transient_saved_bytes: u64,
    pub buffer_transient_physical_bytes: u64,
    pub buffer_transient_saved_bytes: u64,
    pub executed_passes: u32,
    pub merged_render_passes: u32,
    pub merged_render_passes_hoisted: u32,
    pub async_compute_passes: u32,
    pub transfer_passes: u32,
    pub cross_queue_forks: u32,
    pub parallel_recorded_passes: u32,
    pub parallel_secondary_cmds: u32,
    pub bind_calls_saved: u32,
    pub placed_cache_hits: u32,
    pub placed_cache_misses: u32,
    pub barriers_input: u32,
    pub barriers_submitted: u32,
    pub gantt: Vec<RdgGanttEntry>,
}

/// 120-frame rolling performance timeline, hitch detector (`frame_ms > 2x avg`), and
/// RDG transient memory + Sync2 barrier folding + 2D Gantt summary published to Studio UI.
#[derive(Clone, Debug, Default)]
pub struct FrameTimelineHistory {
    pub samples: Vec<FrameTimingSample>,
    pub avg_frame_ms: f32,
    pub p99_frame_ms: f32,
    pub hitch_threshold_ms: f32,
    pub hitch_count: u32,
    pub latest_hitch: bool,
    pub rdg_transient_physical_bytes: u64,
    pub rdg_transient_saved_bytes: u64,
    pub rdg_buffer_transient_physical_bytes: u64,
    pub rdg_buffer_transient_saved_bytes: u64,
    pub rdg_executed_passes: u32,
    pub rdg_merged_render_passes: u32,
    pub rdg_merged_render_passes_hoisted: u32,
    pub rdg_async_compute_passes: u32,
    pub rdg_transfer_passes: u32,
    pub rdg_cross_queue_forks: u32,
    pub rdg_parallel_recorded_passes: u32,
    pub rdg_parallel_secondary_cmds: u32,
    pub rdg_bind_calls_saved: u32,
    pub rdg_placed_cache_hits: u32,
    pub rdg_placed_cache_misses: u32,
    pub rdg_barriers_input: u32,
    pub rdg_barriers_submitted: u32,
    pub rdg_gantt: Vec<RdgGanttEntry>,
}

impl FrameTimelineHistory {
    pub const CAPACITY: usize = 120;

    pub fn push(&mut self, mut sample: FrameTimingSample) {
        let baseline = if self.samples.len() >= 8 {
            self.avg_frame_ms.max(4.0)
        } else {
            16.67
        };
        let threshold = (baseline * 2.0).max(20.0);
        sample.hitch = sample.frame_ms > threshold;
        self.latest_hitch = sample.hitch;
        if sample.hitch {
            self.hitch_count = self.hitch_count.saturating_add(1);
        }
        if self.samples.len() >= Self::CAPACITY {
            self.samples.remove(0);
        }
        self.samples.push(sample);
        self.recompute_stats();
    }

    pub fn update_rdg_metrics(
        &mut self,
        transient_physical_bytes: u64,
        transient_saved_bytes: u64,
        executed_passes: u32,
        cross_queue_forks: u32,
        barriers_input: u32,
        barriers_submitted: u32,
    ) {
        self.rdg_transient_physical_bytes = transient_physical_bytes;
        self.rdg_transient_saved_bytes = transient_saved_bytes;
        self.rdg_executed_passes = executed_passes;
        self.rdg_cross_queue_forks = cross_queue_forks;
        self.rdg_barriers_input = barriers_input;
        self.rdg_barriers_submitted = barriers_submitted;
    }

    pub fn update_rdg_summary(&mut self, s: RdgTelemetrySummary) {
        self.rdg_transient_physical_bytes = s.transient_physical_bytes;
        self.rdg_transient_saved_bytes = s.transient_saved_bytes;
        self.rdg_buffer_transient_physical_bytes = s.buffer_transient_physical_bytes;
        self.rdg_buffer_transient_saved_bytes = s.buffer_transient_saved_bytes;
        self.rdg_executed_passes = s.executed_passes;
        self.rdg_merged_render_passes = s.merged_render_passes;
        self.rdg_merged_render_passes_hoisted = s.merged_render_passes_hoisted;
        self.rdg_async_compute_passes = s.async_compute_passes;
        self.rdg_transfer_passes = s.transfer_passes;
        self.rdg_cross_queue_forks = s.cross_queue_forks;
        self.rdg_parallel_recorded_passes = s.parallel_recorded_passes;
        self.rdg_parallel_secondary_cmds = s.parallel_secondary_cmds;
        self.rdg_bind_calls_saved = s.bind_calls_saved;
        self.rdg_placed_cache_hits = s.placed_cache_hits;
        self.rdg_placed_cache_misses = s.placed_cache_misses;
        self.rdg_barriers_input = s.barriers_input;
        self.rdg_barriers_submitted = s.barriers_submitted;
        self.rdg_gantt = s.gantt;
    }

    fn recompute_stats(&mut self) {
        if self.samples.is_empty() {
            self.avg_frame_ms = 0.0;
            self.p99_frame_ms = 0.0;
            self.hitch_threshold_ms = 20.0;
            return;
        }
        let sum: f32 = self.samples.iter().map(|s| s.frame_ms).sum();
        self.avg_frame_ms = sum / self.samples.len() as f32;
        self.hitch_threshold_ms = (self.avg_frame_ms * 2.0).max(20.0);
        let mut sorted: Vec<f32> = self.samples.iter().map(|s| s.frame_ms).collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let p99_idx = ((sorted.len() * 99) / 100).min(sorted.len() - 1);
        self.p99_frame_ms = sorted[p99_idx];
    }

    #[inline]
    pub fn transient_saved_percent(&self) -> f32 {
        let total = self.rdg_transient_physical_bytes + self.rdg_transient_saved_bytes;
        if total == 0 {
            0.0
        } else {
            (self.rdg_transient_saved_bytes as f64 / total as f64 * 100.0) as f32
        }
    }

    #[inline]
    pub fn barriers_folded(&self) -> u32 {
        self.rdg_barriers_input
            .saturating_sub(self.rdg_barriers_submitted)
    }
}

/// Built-in Studio & engine control commands carried inside [`UiCommand`].
pub mod commands {
    use super::{DebugViewMode, EnvironmentControls};
    use engine_core::EntityId;

    #[derive(Clone, Copy, Debug)]
    pub struct SelectEntity(pub Option<EntityId>);
    #[derive(Clone, Copy, Debug)]
    pub struct InspectChunk(pub Option<[i32; 2]>);
    #[derive(Clone, Copy, Debug)]
    pub struct InspectChunk3D(pub Option<[i32; 3]>);
    #[derive(Clone, Copy, Debug)]
    pub struct InspectPersistentLayer;
    #[derive(Clone, Copy, Debug)]
    pub struct SetViewportExtent(pub [u32; 2]);
    #[derive(Clone, Copy, Debug)]
    pub struct SetGpuProfile(pub u32, pub crate::GpuProfileMode);
    #[derive(Clone, Copy, Debug)]
    pub struct SetShadowsEnabled(pub bool);
    #[derive(Clone, Copy, Debug)]
    pub struct SetDenoiseEnabled(pub bool);
    #[derive(Clone, Copy, Debug)]
    pub struct SetTaaEnabled(pub bool);
    #[derive(Clone, Copy, Debug)]
    pub struct SetDayCycleEnabled(pub bool);
    #[derive(Clone, Copy, Debug)]
    pub struct SetEnvironment(pub EnvironmentControls);
    #[derive(Clone, Copy, Debug)]
    pub struct SetDebugView(pub DebugViewMode);
    #[derive(Clone, Copy, Debug)]
    pub struct ReloadShaders;
    #[derive(Clone, Copy, Debug)]
    pub struct Shutdown;
}

/// Authoritative Studio toggle states published in [`TelemetrySnapshot::sections`] so UI controls
/// stay synchronized with CLI flags and runtime changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StudioControlState {
    pub shadows_enabled: bool,
    pub denoise_enabled: bool,
    pub taa_enabled: bool,
    pub day_cycle_enabled: bool,
}

impl Default for StudioControlState {
    fn default() -> Self {
        Self {
            shadows_enabled: true,
            denoise_enabled: true,
            taa_enabled: true,
            day_cycle_enabled: true,
        }
    }
}

/// Extensible typed telemetry section map attached to [`TelemetrySnapshot`].
/// Subsystems and game modules can publish arbitrary read-only snapshots without
/// adding fields to `TelemetrySnapshot`.
#[derive(Clone, Default)]
pub struct TelemetrySections {
    entries: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for TelemetrySections {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TelemetrySections")
            .field("count", &self.entries.len())
            .finish()
    }
}

impl TelemetrySections {
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.entries.insert(TypeId::of::<T>(), Arc::new(value));
    }

    pub fn insert_arc<T: Send + Sync + 'static>(&mut self, value: Arc<T>) {
        self.entries.insert(TypeId::of::<T>(), value);
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.entries
            .get(&TypeId::of::<T>())
            .and_then(|v| v.downcast_ref::<T>())
    }
}

/// Compact per-chunk summary rendered in the `gpui` World Partition Chunk Map & List.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChunkSummaryItem {
    pub coord: [i32; 2],
    /// Vertical chunk coordinate (`0` for planar 2D worlds; arbitrary signed floor for 3D grids).
    pub coord_y: i32,
    /// UE 3-state World Partition residency: `0 = Unloaded, 1 = Loaded, 2 = Activated`
    pub residency: u8,
    pub entity_count: u32,
    pub block_count: u32,
}

/// Single entity entry inside an inspected chunk's entity list.
#[derive(Clone, Debug)]
pub struct ChunkEntityEntry {
    pub id: EntityId,
    pub name: String,
    pub tags_summary: String,
    pub world_pos: [f64; 3],
    pub has_physics: bool,
    pub is_light: bool,
    pub is_proxy: bool,
}

/// Live entity-list snapshot for the currently clicked/inspected World Partition chunk.
#[derive(Clone, Debug, Default)]
pub struct ChunkInspectorSnapshot {
    pub coord: [i32; 2],
    pub coord_y: i32,
    pub is_persistent: bool,
    pub residency: u8,
    pub block_count: u32,
    pub total_entities: u32,
    pub entities: Vec<ChunkEntityEntry>,
}

/// Wait-free Triple-Buffered read-only telemetry snapshot consumed by `gpui` HUD & Inspector.
#[derive(Clone, Debug, Default)]
pub struct TelemetrySnapshot {
    pub time: crate::FrameTime,
    pub query_stamp: Option<QueryStamp>,
    pub simulation_stamp: Option<PhysicsStamp>,
    pub fps: f32,
    pub gt_ms: f32,
    pub rt_ms: f32,
    pub rhi_ms: f32,
    pub gpu_profile: Option<std::sync::Arc<crate::GpuFrame>>,
    /// The last render-thread sample, which can be newer than the GPU queries.
    pub gpu_memory: crate::RenderMemoryStats,
    pub phys_ms: f32,
    pub cpu_blocks_used: u32,
    pub cpu_blocks_total: u32,
    pub activated_chunks: u32,
    pub loaded_chunks: u32,
    pub unloaded_chunks: u32,
    pub hlod_horizon_m: f32,
    pub fast_geo_pages: u32,
    pub fast_geo_clusters: u32,
    pub fast_geo_instances: u32,
    pub chunk_size_m: f32,
    pub camera_chunk: [i32; 2],
    pub camera_world_pos: [f64; 3],
    pub persistent_entities: u32,
    pub total_entities: u32,
    pub migrations_this_frame: u32,
    pub svt_tiles_resident: u32,
    pub svt_tiles_uploaded: u32,
    pub active_lights: u32,
    pub active_npcs: u32,
    pub active_physics_bodies: u32,
    pub rdg_executed_passes: u32,
    pub rdg_culled_passes: u32,
    pub secondary_cmdbufs: u32,
    pub hour_of_day: f32,
    pub celestial_phase: String,
    pub gpu_name: String,
    pub tour_enabled: bool,
    pub scene_hints: Option<[&'static str; 3]>,
    pub scene_status: Option<&'static str>,
    pub camera_fly_speed: f32,
    /// Immutable grid sorted by (z, x). Frames and the UI share it until refresh.
    pub chunks: std::sync::Arc<[ChunkSummaryItem]>,
    pub inspected_chunk: Option<ChunkInspectorSnapshot>,
    pub selected_entity: Option<EntityId>,
    pub selected_details: Vec<String>,
    /// Extensible subsystem/plugin telemetry sections.
    pub sections: TelemetrySections,
}

/// Channel sender for dispatching open [`UiCommand`] envelopes from UI/Studio panels.
pub type CommandSender = Sender<UiCommand>;

/// Split endpoints connecting the `gpui` Main/UI Thread and the Engine Game Thread with zero locks.
pub struct UiBridge {
    pub input_tx: Sender<InputEvent>,
    pub cmd_tx: CommandSender,
    pub telemetry_rx: TripleReader<TelemetrySnapshot>,
}

pub struct EngineBridgeEnd {
    pub input_rx: Receiver<InputEvent>,
    pub cmd_rx: Receiver<UiCommand>,
    pub telemetry_tx: TripleWriter<TelemetrySnapshot>,
}

pub fn create_ui_bridge() -> (UiBridge, EngineBridgeEnd) {
    // Release and focus-loss events must survive a burst of pointer traffic.
    let (input_tx, input_rx) = unbounded();
    let (cmd_tx, cmd_rx) = unbounded();
    let (telemetry_tx, telemetry_rx) = TripleBuffer::split(TelemetrySnapshot::default());
    (
        UiBridge {
            input_tx,
            cmd_tx,
            telemetry_rx,
        },
        EngineBridgeEnd {
            input_rx,
            cmd_rx,
            telemetry_tx,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_history_bounds_capacity_and_flags_hitches() {
        let mut h = FrameTimelineHistory::default();
        for i in 1..=130u64 {
            let ms = if i == 50 { 42.0 } else { 8.0 };
            h.push(FrameTimingSample {
                frame_id: i,
                gt_ms: 2.0,
                rt_ms: 3.0,
                rhi_ms: 0.5,
                gpu_ms: ms,
                phys_ms: 0.4,
                frame_ms: ms,
                hitch: false,
            });
        }
        assert_eq!(h.samples.len(), FrameTimelineHistory::CAPACITY);
        assert_eq!(h.hitch_count, 1);
        assert!(h.samples.iter().any(|s| s.frame_id == 50 && s.hitch));
        assert!(h.p99_frame_ms >= 8.0);

        h.update_rdg_metrics(64 * 1024 * 1024, 64 * 1024 * 1024, 82, 2, 372, 110);
        assert!((h.transient_saved_percent() - 50.0).abs() < 0.01);
        assert_eq!(h.barriers_folded(), 262);
    }
}
