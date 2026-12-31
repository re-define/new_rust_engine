use crate::{
    AssetPreviewFrame, AssetPreviewRequest, DebugViewId, FrameTime, GpuFrame, GpuProfileMode,
    ProjectSessionId, RenderMemoryStats,
};
use crossbeam_channel::{Receiver, Sender, unbounded};
use engine_core::EntityId;
use engine_jobs::{TripleBuffer, TripleReader, TripleWriter};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

/// Open typed command envelope sent asynchronously from UI/Editor panels to the Game Thread.
/// Downstream games and Studio panels can dispatch arbitrary custom command structs via
/// [`UiCommand::new`] without modifying `engine-telemetry`.
pub struct UiCommand {
    name: &'static str,
    project: Option<ProjectSessionId>,
    payload: Box<dyn Any + Send + Sync>,
}

impl fmt::Debug for UiCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UiCommand")
            .field("name", &self.name)
            .field("project", &self.project)
            .field("type_id", &(*self.payload).type_id())
            .finish()
    }
}

impl UiCommand {
    pub fn new<T: Send + Sync + 'static>(command: T) -> Self {
        Self {
            name: std::any::type_name::<T>(),
            project: None,
            payload: Box::new(command),
        }
    }

    pub fn type_id(&self) -> TypeId {
        (*self.payload).type_id()
    }

    pub fn downcast<T: Send + Sync + 'static>(self) -> Result<T, Self> {
        match self.payload.downcast::<T>() {
            Ok(v) => Ok(*v),
            Err(payload) => Err(Self { payload, ..self }),
        }
    }

    pub fn project_session(&self) -> Option<ProjectSessionId> {
        self.project
    }

    pub fn select_entity(entity: Option<EntityId>) -> Self {
        Self::new(commands::SelectEntity(entity))
    }

    pub fn inspect_chunk(coord: Option<[i32; 2]>) -> Self {
        Self::new(commands::InspectChunk(coord))
    }

    pub fn inspect_persistent_layer() -> Self {
        Self::new(commands::InspectPersistentLayer)
    }

    pub fn set_viewport_extent(extent: [u32; 2]) -> Self {
        Self::new(commands::SetViewportExtent(extent))
    }

    pub fn set_gpu_profile(window: u32, mode: GpuProfileMode) -> Self {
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

    pub fn set_debug_view(mode: DebugViewId) -> Self {
        Self::new(commands::SetDebugView(mode))
    }

    pub fn reload_shaders() -> Self {
        Self::new(commands::ReloadShaders)
    }

    pub fn shutdown() -> Self {
        Self::new(commands::Shutdown)
    }
}

/// Capture the session when displaying a row or launching a picker. Never retarget a
/// delayed result to the project that happens to be active when the callback runs.
impl ProjectSessionId {
    pub fn command<T: Send + Sync + 'static>(self, payload: T) -> UiCommand {
        UiCommand {
            project: Some(self),
            ..UiCommand::new(payload)
        }
    }

    pub fn load_scene_folder(self, path: PathBuf) -> UiCommand {
        self.command(commands::LoadSceneFolder(path))
    }

    pub fn create_scene_project(self, directory: PathBuf, title: String) -> UiCommand {
        self.command(commands::CreateSceneProject { directory, title })
    }

    pub fn refresh_scene_catalog(self) -> UiCommand {
        self.command(commands::RefreshSceneCatalog)
    }

    pub fn add_asset_reference(self, path: PathBuf, copy_into_project: bool) -> UiCommand {
        self.command(commands::AddAssetReference {
            path,
            copy_into_project,
        })
    }

    pub fn add_asset_search_root(self, directory: PathBuf) -> UiCommand {
        self.command(commands::AddAssetSearchRoot(directory))
    }

    pub fn remove_asset_reference(self, manifest_asset_id: String) -> UiCommand {
        self.command(commands::RemoveAssetReference(manifest_asset_id))
    }

    pub fn save_scene_manifest(self) -> UiCommand {
        self.command(commands::SaveSceneManifest)
    }

    pub fn request_asset_preview(self, request: AssetPreviewRequest) -> UiCommand {
        self.command(commands::RequestAssetPreview(request))
    }

    pub fn close_asset_preview(self) -> UiCommand {
        self.command(commands::CloseAssetPreview)
    }
}

/// Live Look-Dev environment parameters synchronized between `engine-ui` and `engine-runtime`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvironmentControls {
    pub hour_of_day: f32,
    pub exposure_ev: f32,
    pub cloud_coverage: f32,
    pub wind_strength: f32,
    pub debug_view: DebugViewId,
    pub shader_reload_count: u32,
}

impl Default for EnvironmentControls {
    fn default() -> Self {
        Self {
            hour_of_day: 16.5,
            exposure_ev: 0.0,
            cloud_coverage: 0.35,
            wind_strength: 1.0,
            debug_view: DebugViewId::LIT,
            shader_reload_count: 0,
        }
    }
}

/// Built-in Studio & engine control commands carried inside [`UiCommand`].
pub mod commands {
    use super::{AssetPreviewRequest, DebugViewId, EnvironmentControls, GpuProfileMode};
    use engine_core::EntityId;
    use std::path::PathBuf;

    #[derive(Clone, Copy, Debug)]
    pub struct SelectEntity(pub Option<EntityId>);
    /// Resolve player and inspector selection in the current live world.
    /// An explicit request always includes the ECS generation.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum InspectAnimation {
        Player,
        Selected,
        Entity { index: u32, generation: u32 },
    }
    #[derive(Clone, Copy, Debug)]
    pub struct InspectChunk(pub Option<[i32; 2]>);
    #[derive(Clone, Copy, Debug)]
    pub struct InspectPersistentLayer;
    #[derive(Clone, Copy, Debug)]
    pub struct SetViewportExtent(pub [u32; 2]);
    #[derive(Clone, Copy, Debug)]
    pub struct SetGpuProfile(pub u32, pub GpuProfileMode);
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
    pub struct SetDebugView(pub DebugViewId);
    /// Subscribe only to the inspector requested by the Studio host.
    #[derive(Clone, Copy, Debug)]
    pub struct SetPanel(pub Option<&'static str>);
    #[derive(Default, Clone, Copy, Debug)]
    pub struct SetHud {
        pub visible: Option<bool>,
        pub stats: Option<bool>,
        pub crosshair: Option<bool>,
        pub ecs: Option<bool>,
        pub streaming: Option<bool>,
    }
    #[derive(Clone, Copy, Debug)]
    pub struct ToggleTour;
    #[derive(Clone, Copy, Debug)]
    pub struct TogglePause;
    #[derive(Clone, Copy, Debug)]
    pub struct Step;
    #[derive(Clone, Copy, Debug)]
    pub struct TestRumble;

    /// User intent only. The Studio host validates IDs against its live scene.
    #[derive(Clone, Debug, PartialEq)]
    pub enum Audio {
        List,
        Status,
        Play(String),
        At { seconds: f64, clip: String },
        Pause(String),
        Resume(String),
        Stop(String),
        StopAll,
        Volume { clip: String, gain_db: f32 },
        Master(f32),
        Seek { clip: String, seconds: f64 },
    }
    #[derive(Clone, Copy, Debug)]
    pub struct ReloadShaders;
    #[derive(Clone, Debug)]
    pub struct LoadSceneFolder(pub PathBuf);
    #[derive(Clone, Debug)]
    pub struct CreateSceneProject {
        pub directory: PathBuf,
        pub title: String,
    }
    #[derive(Clone, Copy, Debug)]
    pub enum SwitchChoice {
        Save,
        Discard,
        Cancel,
    }
    #[derive(Clone, Copy, Debug)]
    pub struct ResolveSceneSwitch {
        /// A delayed response cannot confirm another prompt in the same project.
        pub revision: u64,
        pub choice: SwitchChoice,
    }
    #[derive(Clone, Copy, Debug)]
    pub struct RefreshSceneCatalog;
    #[derive(Clone, Debug)]
    pub struct AddAssetReference {
        pub path: PathBuf,
        pub copy_into_project: bool,
    }
    #[derive(Clone, Debug)]
    pub struct AddAssetSearchRoot(pub PathBuf);
    #[derive(Clone, Debug)]
    pub struct RemoveAssetReference(pub String);
    #[derive(Clone, Copy, Debug)]
    pub struct SaveSceneManifest;
    #[derive(Clone, Debug)]
    pub struct RequestAssetPreview(pub AssetPreviewRequest);
    #[derive(Clone, Copy, Debug)]
    pub struct CloseAssetPreview;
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
        self.insert_arc(Arc::new(value));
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
    pub time: FrameTime,
    pub fps: f32,
    pub gt_ms: f32,
    pub rt_ms: f32,
    pub rhi_ms: f32,
    pub gpu_profile: Option<Arc<GpuFrame>>,
    /// The last render-thread sample, which can be newer than the GPU queries.
    pub gpu_memory: RenderMemoryStats,
    pub phys_ms: f32,
    pub cpu_blocks_used: u32,
    pub cpu_blocks_total: u32,
    pub activated_chunks: u32,
    pub loaded_chunks: u32,
    pub unloaded_chunks: u32,
    pub pending_reads: u32,
    pub pending_bytes: u64,
    pub ready_bytes: u64,
    pub deferred_transitions: u32,
    pub active_agents: u32,
    pub console_reply: Option<(u64, Arc<str>)>,
    pub total_agents: u32,
    pub hlod_horizon_m: f32,
    pub hlod_resident_meshes: usize,
    pub hlod_pending_meshes: usize,
    pub hlod_decoded_bytes: u64,
    pub hlod_over_budget_bytes: u64,
    pub hlod_evictions: u64,
    pub fast_geo_slots: crate::FastGeoSlotStats,
    pub fast_geo_pages: u32,
    pub fast_geo_clusters: u32,
    pub fast_geo_instances: u32,
    pub chunk_size_m: f32,
    pub camera_chunk: [i32; 2],
    pub persistent_entities: u32,
    pub total_entities: u32,
    pub migrations_this_frame: u32,
    pub dormant_entities: u32,
    pub archived_this_frame: u32,
    pub restored_this_frame: u32,
    pub retained_dynamic_entities: u32,
    pub svt_tiles_resident: u32,
    pub svt_tiles_uploaded: u32,
    pub active_lights: u32,
    pub active_npcs: u32,
    pub active_physics_bodies: u32,
    pub rdg_executed_passes: u32,
    pub rdg_culled_passes: u32,
    pub secondary_cmdbufs: u32,
    pub celestial_phase: String,
    pub gpu_name: String,
    pub tour_enabled: bool,
    pub scene_hints: Option<[&'static str; 3]>,
    pub scene_status: Option<&'static str>,
    /// Immutable grid sorted by (z, x). Frames and the UI share it until refresh.
    pub chunks: Arc<[ChunkSummaryItem]>,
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
    engine: Weak<()>,
    pub cmd_tx: CommandSender,
    pub telemetry_rx: TripleReader<TelemetrySnapshot>,
    pub preview_rx: TripleReader<Option<Arc<AssetPreviewFrame>>>,
}

impl UiBridge {
    /// Also works when the render host fails during initialization, before the first frame.
    pub fn is_connected(&self) -> bool {
        self.engine.strong_count() != 0
    }
}

pub struct EngineBridgeEnd {
    _connection: Arc<()>,
    pub cmd_rx: Receiver<UiCommand>,
    pub telemetry_tx: TripleWriter<TelemetrySnapshot>,
    pub preview_tx: TripleWriter<Option<Arc<AssetPreviewFrame>>>,
}

pub fn create_ui_bridge() -> (UiBridge, EngineBridgeEnd) {
    let connection = Arc::new(());
    let (cmd_tx, cmd_rx) = unbounded();
    let (telemetry_tx, telemetry_rx) = TripleBuffer::split(TelemetrySnapshot::default());
    let (preview_tx, preview_rx) = TripleBuffer::split(None);
    (
        UiBridge {
            engine: Arc::downgrade(&connection),
            cmd_tx,
            telemetry_rx,
            preview_rx,
        },
        EngineBridgeEnd {
            _connection: connection,
            cmd_rx,
            telemetry_tx,
            preview_tx,
        },
    )
}
