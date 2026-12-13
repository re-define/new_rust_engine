//! Complete Three-Thread Engine Runtime Orchestrator:
//! - **Game Thread**: World (64 KiB pre-allocated chunks), Streaming, Cross-Chunk Migration,
//!   Mover 2.0 (parallel), UAF Animation (parallel), Physics double-buffer handoff, Snapshot Extraction.
//! - **Render Thread** (dedicated OS thread): Consumes immutable `RenderSnapshot`, drives
//!   `GpuTransferStaging` + BC7/BC5 SVT, builds modular RDG (`render-geometry`, `render-material`,
//!   `render-shadow`, `render-lighting`, `render-denoise`, `render-effects`, `render-post`) with
//!   parallel Worker Secondary Command Buffer recording, compiles Barriers, submits `RhiFramePacket`.
//! - **RHI Thread** (dedicated OS thread): Dedicated Transfer Queue DMA + Primary CmdBuf assembly
//!   (`vkCmdExecuteCommands`) + `vkQueueSubmit2` + Swapchain Present / Offscreen RGBA8 readback.

pub mod camera;
mod physical;
pub use physical::BoneCollider;
mod render_systems;
pub mod render_thread;
pub mod runtime;
pub mod scene;
mod simulation;
pub use simulation::{AgentActivity, AgentCounts, AgentPart, AgentPolicy};
pub mod telemetry;

pub use engine_core::system_graph::SystemSpec;
pub use engine_rhi_vulkan::{
    GpuBatch, GpuFrame, GpuPass, GpuPassKind, GpuProfileMode, GpuProfiler, GpuQueue,
};
pub use render_thread::{RenderThread, RenderThreadMetrics};
pub use runtime::{
    AgentController, AgentView, EngineConfig, EngineRuntime, FrameOutcome, NpcAgent,
    NpcMoverSystem, SceneQueries, WorldSystemGraph,
};
pub use telemetry::{
    ChunkEntityEntry, ChunkInspectorSnapshot, ChunkSummaryItem, InputEvent, TelemetrySnapshot,
    UiBridge, UiCommand,
};
