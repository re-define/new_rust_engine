//! Scene packages register systems on the World execution graph. A physics
//! thread consumes sealed simulation inputs. The render thread projects each
//! immutable snapshot into GPU systems and hands the compiled packet to RHI.

pub mod camera;
mod controls;
pub use controls::{PlayerInput, SceneControls};
pub mod extractor;
pub use extractor::{
    EnvironmentConfigExtractor, ExtractContext, RvtExtractor, VfxExtractor, WorldExtractor,
    default_world_extractors,
};
pub mod higen;
pub use higen::{HiGenAssetSpec, HiGenRuntime, HiGenRuntimeStats, HiGenSurface};
mod physical;
pub use physical::{BoneCollider, BoneColliders};
pub mod plugin;
pub use plugin::{DefaultUiPlugin, EnginePlugin, UiCommandRegistry};
mod render_systems;
pub use render_systems::default_render_systems;
pub mod render_thread;
pub mod runtime;
pub mod scene;
mod simulation;
pub use engine_telemetry as telemetry;
pub use simulation::{
    AgentActivity, AgentCounts, AgentPart, AgentParts, AgentPolicy, JointChildren,
    SimulationActivationConfig,
};

pub use engine_core::system_graph::{GraphProduct, GraphSystem, SystemSpec, product, system};
pub use engine_core::time::{FrameInput, FrameTime, TimeMode};
pub use engine_core::trace::Trace;
pub use engine_jobs::{
    CoreAffinityPolicy, JobDep, JobHandle, JobPriority, PoolConfig, PoolStats, ScopedJobGraph,
    WorkerPool,
};
pub use engine_render_core::{CloudMode, MemoryPressure, ParticleMode, PcgMode, RenderMemoryStats};
pub use engine_rhi_vulkan::{
    GpuAllocationReport, GpuProfiler, ResourceValidation, SwapchainConfig,
};
pub use render_thread::{RenderThread, RenderThreadMetrics};
pub use runtime::{
    AgentController, AgentView, AnimationEvents, EngineConfig, EngineRuntime, FrameOutcome,
    MoverUafCheckpoint, NpcAgent, NpcMoverSystem, PhysicsFeedback, PosePublicationStats,
    PreparedSurface, QueryStamp, SceneQueries, WorldSystemGraph, wprod, wsys,
};
pub use telemetry::{
    ChunkEntityEntry, ChunkInspectorSnapshot, ChunkSummaryItem, GpuBatch, GpuFrame, GpuPass,
    GpuPassKind, GpuProfileMode, GpuQueue, InputEvent, MemoryClass, TelemetrySnapshot, UiBridge,
    UiCommand,
};
