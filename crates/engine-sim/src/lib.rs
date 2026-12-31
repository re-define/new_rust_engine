//! Pure-CPU Simulation Runtime, Scene Authoring API & World Execution Graph (`engine-sim`).
//!
//! Zero Vulkan, zero direct RDG dependency, zero `engine-render-core`, and zero `render-*` shader dependencies.
//! Scene packages (`scene-*`) build against `engine-sim` + `engine-render-api` exclusively.

// Compile the scene-facing examples against the same public API as the built-in scenes.
#![cfg_attr(doctest, doc = include_str!("../../../docs/modules/engine-audio.md"))]
#![cfg_attr(doctest, doc = include_str!("../../../docs/modules/engine-hud.md"))]

pub mod agent;
pub mod authoring;
pub mod camera;
pub mod controls;
pub mod extract;
pub mod extractor;
pub mod game;
pub mod graph;
pub mod higen;
pub mod inventory;
pub mod physical;
pub mod scene;
pub mod sim_runtime;
pub mod simulation;
pub use engine_hud::HudFrame;
pub use engine_input::{InputEvent, input_keys};

pub use agent::{
    AgentBehavior, AgentController, AgentGraphStep, AgentMotion, AgentUpdate, AgentView,
    AnimationEvents, FrameTimings, MoverUafCheckpoint, NpcAgent, PhysicsFeedback, QueryStamp,
    SceneQueries,
};
pub use controls::{PlayerInput, SceneControls};
pub use engine_core::system_graph::{GraphProduct, GraphSystem, SystemSpec, product, system};
pub use engine_core::time::{FrameInput, FrameTime, TimeMode};
pub use engine_core::trace::Trace;
pub use engine_jobs::{
    CoreAffinityPolicy, JobDep, JobHandle, JobPriority, PoolConfig, PoolStats, ScopedJobGraph,
    WorkerPool,
};
pub use engine_render_api::{
    CloudMode, FrameColumn, ParticleMode, PcgMode, RenderConfig, RenderPageStats, RenderScene,
    RenderSnapshot, SkinSlices, SnapshotBuffers,
};
pub use extract::{ExtractionCache, RenderWorld, SnapshotInput};
pub use extractor::{
    EnvironmentConfigExtractor, ExtractContext, RvtExtractor, VfxExtractor, WorldExtractor,
    default_world_extractors,
};
pub use graph::{BuiltinStep, WorldSystemGraph, wprod, wsys};
pub use higen::{HiGenAssetSpec, HiGenRuntime, HiGenRuntimeStats, HiGenSurface};
pub use inventory::build_scene_asset_inventory;
pub use physical::{BoneCollider, BoneColliders, PhysicalPose};
pub use scene::{
    AuditShot, CelestialFrame, CpuSceneContext, LoadedProjectAsset, ProjectAssetBindings,
    SceneAssetEntry, SceneAssetKind, SceneBuilder, SceneClock, SceneHost, ScenePackage,
    ScenePlacement, SceneRegistry, copy_asset_into_project, create_new_project, infer_asset_id,
    load_declared_asset, normalize_manifest_path, register_project_builder, resolve_asset_path,
};
pub use sim_runtime::{
    AnimationModule, AnimationModuleFrame, NpcMoverSystem, PosePublicationStats, SimConfig,
    SimFrameOutcome, SimRuntime, SimStepOptions, create_default_pools, format_visited_anim_states,
};
pub use simulation::{
    AgentActivity, AgentCounts, AgentPart, AgentParts, AgentPolicy, AgentRoster, AgentSets,
    BodyBindings, JointChildren, SimulationActivationConfig, bind_agent,
    register_runtime_ecs_metadata,
};
