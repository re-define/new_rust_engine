//! GPU Composition Root (`engine-runtime`): assembles pure-CPU `engine-sim`,
//! `engine-render-core`, `engine-rhi-vulkan`, and the 7 core `render-*` feature crates
//! into the pipelined multi-thread `EngineRuntime`.

pub use engine_assets as assets;
pub use engine_hud::{HudFrame, HudReadout, HudSettings};
pub use engine_sim::controls;
pub use engine_sim::extractor;
pub use engine_sim::higen;
pub use engine_sim::inventory;
pub use engine_sim::physical;
pub use engine_sim::scene;
pub use engine_sim::simulation;
pub use engine_sim::{InputEvent, camera, input_keys};
pub use engine_telemetry as telemetry;

pub use engine_sim::{
    AgentActivity, AgentCounts, AgentPart, AgentParts, AgentPolicy, BoneCollider, BoneColliders,
    CoreAffinityPolicy, EnvironmentConfigExtractor, ExtractContext, FrameInput, FrameTime,
    GraphProduct, GraphSystem, HiGenAssetSpec, HiGenRuntime, HiGenRuntimeStats, HiGenSurface,
    JobDep, JobHandle, JobPriority, JointChildren, PlayerInput, PoolConfig, PoolStats,
    RvtExtractor, SceneControls, ScopedJobGraph, SimConfig, SimFrameOutcome, SimRuntime,
    SimStepOptions, SimulationActivationConfig, SystemSpec, TimeMode, Trace, VfxExtractor,
    WorkerPool, WorldExtractor, default_world_extractors, format_visited_anim_states, product,
    system,
};

pub mod plugin;
pub use plugin::{DefaultUiPlugin, EnginePlugin, PluginApp, UiCommandRegistry};
mod render_systems;
pub use render_systems::default_render_systems;
pub mod render_thread;
pub mod runtime;
pub mod studio;
pub use studio::StudioState;

pub use engine_render_core::{
    CloudMode, DagTraversalStats, GpuStreamStats, MemoryPressure, ParticleMode, PcgMode,
    RenderMemoryStats,
};
pub use engine_rhi_vulkan::{
    GpuAllocationReport, GpuProfiler, ResourceValidation, SwapchainConfig,
};
pub use render_thread::{RenderThread, RenderThreadMetrics};
pub use runtime::{
    AgentController, AgentView, AnimationEvents, EngineConfig, EngineRuntime, FrameOutcome,
    MoverUafCheckpoint, NpcAgent, NpcMoverSystem, PhysicsFeedback, PosePublicationStats,
    PreparedSurface, QueryStamp, SceneQueries, SceneSwitchError, WorldSystemGraph, load_scene,
    load_scene_with_surface, wprod, wsys,
};
pub use telemetry::{
    ChunkEntityEntry, ChunkInspectorSnapshot, ChunkSummaryItem, GpuBatch, GpuFrame, GpuPass,
    GpuPassKind, GpuProfileMode, GpuQueue, MemoryClass, TelemetrySnapshot, UiBridge, UiCommand,
};
