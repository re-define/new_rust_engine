//! Pure-CPU Simulation Runtime, Scene Authoring API & World Execution Graph (`engine-sim`).
//!
//! Zero Vulkan, zero RDG, zero `engine-render-core`, and zero `render-*` shader dependencies.
//! Scene packages (`scene-*`) build against `engine-sim` + `engine-render-api` exclusively.

pub mod agent;
pub mod camera;
pub mod controls;
pub mod extract;
pub mod extractor;
pub mod graph;
pub mod higen;
pub mod inventory;
pub mod physical;
pub mod scene;
pub mod sim_runtime;
pub mod simulation;
pub use engine_telemetry as telemetry;
pub use engine_telemetry::InputEvent;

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
pub use inventory::{build_scene_asset_inventory, find_mesh_material};
pub use physical::{BoneCollider, BoneColliders, PhysicalPose};
pub use scene::{
    AuditShot, CelestialFrame, CpuSceneContext, LoadedProjectAsset, ProjectAssetBindings,
    SceneAssetEntry, SceneAssetKind, SceneBuilder, SceneClock, SceneHost, ScenePackage,
    ScenePlacement, SceneRegistry, classify_asset_origin, copy_asset_into_project,
    create_new_project, display_path_string, infer_asset_id, load_declared_asset,
    normalize_manifest_path, register_project_builder, resolve_asset_path, spawn_placement,
    spawn_single_mesh_instance,
};
pub use sim_runtime::{
    NpcMoverSystem, PosePublicationStats, SimConfig, SimFrameOutcome, SimRuntime, SimStepOptions,
    format_visited_anim_states,
};
pub use simulation::{
    AgentActivity, AgentCounts, AgentPart, AgentParts, AgentPolicy, AgentRoster, AgentSets,
    BodyBindings, JointChildren, SimulationActivationConfig, bind_agent,
    register_runtime_ecs_metadata,
};
