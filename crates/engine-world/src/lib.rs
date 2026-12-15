//! World ECS with paged archetypes and a separate spatial index. Streaming
//! publishes complete layers, and mobile actors can outlive their source cell.

pub mod block_soa;
pub mod ecs;
pub use ecs::{
    AssemblyComponent, Bundle, ClusterGeometryComponent, Commands, Component, ComponentTicks,
    DrawDistance, GeometryMode, MaterialComponent, MaterialInstanceComponent, MeshComponent,
    NameComponent, PageStats, Phase, PhysicsProxyComponent, Schedule, ShadowComponent,
    SkeletonComponent, SkinComponent, SystemContext, SystemId, TextureOverrideComponent,
    TintComponent, VisibilityComponent,
};
pub mod light;
pub mod representation;
pub mod scene_graph;
pub mod streaming;
pub use representation::{
    RepresentationConfig, RepresentationIndex, RepresentationNode, RepresentationSelection,
    RepresentationStats,
};
pub mod world;

pub use block_soa::{BLOCK_ENTITY_CAPACITY, EntityRowData};
pub use light::{LightComponent, LightKind};
pub use scene_graph::SceneGraph;
pub use streaming::{
    ActivationBand, ChunkBlueprint, ChunkResidency, ChunkSource, ElevatedHorizon, SimulationDomain,
    SimulationRanges, StreamSources, StreamView, StreamingConfig, StreamingStats, SystemActivity,
    ViewCoverage,
};
pub use world::{
    BoneSocketAttachment, EntityLocation, EntitySpawnDesc, MigrationRequest, SpatialChunk, World,
};
