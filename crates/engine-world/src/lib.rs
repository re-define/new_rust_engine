//! Chunk-partitioned, pre-allocated 64 KiB SoA `World`, UE6-style `SceneGraph` & `Prefab`,
//! unified `LightComponent` (Light as Entity across 7 physical light kinds),
//! 4-state CPU Streaming (`Unloaded -> ProxyOnly -> LoadedDormant -> ActiveSim`),
//! and zero-fragmentation cross-chunk entity migration with hysteresis.

pub mod block_soa;
pub mod ecs;
pub use ecs::{
    AssemblyComponent, Bundle, ClusterGeometryComponent, Commands, Component, ComponentTicks,
    GeometryMode, MaterialComponent, MaterialInstanceComponent, MeshComponent, NameComponent,
    PageStats, Phase, PhysicsProxyComponent, Schedule, ShadowComponent, SkeletonComponent,
    SkinComponent, SystemContext, SystemId, TextureOverrideComponent, TintComponent,
    VisibilityComponent,
};
pub mod light;
pub mod scene_graph;
pub mod streaming;
pub mod world;

pub use block_soa::{BLOCK_ENTITY_CAPACITY, EntityRowData};
pub use light::{LightComponent, LightKind};
pub use scene_graph::SceneGraph;
pub use streaming::{
    ChunkBlueprint, ChunkResidency, ChunkSource, StreamSources, StreamingConfig, StreamingStats,
};
pub use world::{
    BoneSocketAttachment, EntityLocation, EntitySpawnDesc, MigrationRequest, SpatialChunk, World,
};
