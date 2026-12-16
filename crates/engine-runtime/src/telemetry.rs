use crossbeam_channel::{Receiver, Sender, unbounded};
use engine_core::EntityId;
use engine_jobs::{TripleBuffer, TripleReader, TripleWriter};
use engine_render_core::DenoiseMode;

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
    pub const KEY_C: u32 = 13;
    pub const KEY_X: u32 = 14;
    pub const KEY_R: u32 = 15;
    pub const KEY_T: u32 = 16;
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

/// Async commands sent from `gpui` Inspector / Console -> Game Thread (zero World lock!).
#[derive(Clone, Debug)]
pub enum UiCommand {
    ExecuteConsole(String),
    SelectEntity(Option<EntityId>),
    /// Inspect entities inside spatial chunk `(gx, gz)` (or `None` to close chunk inspector).
    InspectChunk(Option<[i32; 2]>),
    /// Inspect entities inside the global Persistent Layer (Sun/Moon/NPCs/etc.).
    InspectPersistentLayer,
    SetViewportExtent([u32; 2]),
    SetGpuProfile(u32, crate::GpuProfileMode),
    SetShadowsEnabled(bool),
    SetDenoiseMode(DenoiseMode),
    SetTaaEnabled(bool),
    SetDayCycleEnabled(bool),
    SetHourOfDay(f32),
    Shutdown,
}

/// Compact per-chunk summary rendered in the `gpui` World Partition Chunk Map & List.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChunkSummaryItem {
    pub coord: [i32; 2],
    /// `0 = Unloaded, 1 = ProxyOnly, 2 = LoadedDormant, 3 = ActiveSim`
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
    pub has_mesh: bool,
    pub has_physics: bool,
    pub has_skeleton: bool,
    pub is_light: bool,
    pub is_proxy: bool,
}

/// Live entity-list snapshot for the currently clicked/inspected World Partition chunk.
#[derive(Clone, Debug, Default)]
pub struct ChunkInspectorSnapshot {
    pub coord: [i32; 2],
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
    pub query_stamp: Option<crate::QueryStamp>,
    pub simulation_stamp: Option<engine_physics::PhysicsStamp>,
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
    pub active_chunks: u32,
    pub dormant_chunks: u32,
    pub proxy_chunks: u32,
    pub proxy_horizon_m: f32,
    pub unloaded_chunks: u32,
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
    pub console_log: Vec<String>,
}

/// Split endpoints connecting the `gpui` Main/UI Thread and the Engine Game Thread with zero locks.
pub struct UiBridge {
    pub input_tx: Sender<InputEvent>,
    pub cmd_tx: Sender<UiCommand>,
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
