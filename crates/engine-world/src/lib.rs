//! World ECS with paged archetypes and a separate spatial index. Streaming
//! publishes complete layers, and mobile actors can outlive their source cell.

pub mod block_soa;
pub mod ecs;
pub use ecs::{
    Access, Added, AssemblyComponent, BoneSocketChildren, Bundle, Changed, ChildOf, Children,
    ClusterGeometryComponent, Commands, Component, ComponentDelta, ComponentHookFn, ComponentMeta,
    ComponentRegistration, ComponentRegistry, ComponentTicks, DeltaCursor, DeltaWindow,
    DrawDistance, ForeignRelationshipSpec, GeometryMode, HookContext, HookKind, HookQueue,
    InverseLinkList, KinematicPoseEvent, MaterialComponent, MaterialInstanceComponent,
    MeshComponent, MessageChannel, MessageCursor, NameComponent, ObserverId, OnAdd, OnInsert,
    OnRemove, OnReplace, PageStats, PageView, Phase, PhysicsActivityEvent, PhysicsProxyComponent,
    QueryBuilder, Relationship, RelationshipTarget, RemovedEvents, ResMut, ResidencyEvent,
    Schedule, ShadowComponent, SkeletonComponent, SkinChildren, SkinComponent, SparseSet,
    StoragePolicy, StructuralEvent, SystemContext, SystemId, SystemSet, TextureOverrideComponent,
    TintComponent, VisibilityComponent, WaveCost, With, Without, WorldFetch, WorldFilter,
};
pub mod data_layers;
pub use data_layers::{
    DataLayerEntry, DataLayerId, DataLayerManager, DataLayerState, DataLayerTransitionStats,
};
pub mod fast_geo;
pub use fast_geo::{
    FAST_GEO_POS_TOLERANCE_M, FastGeoCellTransformer, FastGeoCollider, FastGeoCompressedInstance,
    FastGeoDelta, FastGeoInstance, FastGeoPage, FastGeoPageKey, FastGeoRegistry, FastGeoShape,
    FastGeoStaticCluster, FastGeoTransformMode, FastGeoTransformStats, FastGeoTransformStorage,
    FastGeoUncompressedInstance,
};
pub mod lh_grid;
pub use lh_grid::{LhCellId, LhGridConfig, LhGridItem, LooseHierarchicalGrid};
pub mod light;
pub mod lod_buckets;
pub use lod_buckets::{
    LodBucketConfig, LodBucketScheduler, LodBucketStats, LodEntityInput, LodEntityState, LodTier,
    LodViewer, LodVisibility, MAX_BUCKETS_PER_LOD,
};
pub mod persistence;
pub use persistence::{
    AuthoredLayerKind, AuthoredSlotKey, ChunkDelta, PersistedEntityState, PersistedRuntimeEntity,
    WorldPersistenceStore,
};
pub mod representation;
pub mod scene_graph;
pub mod spatial_hash;
pub use spatial_hash::{SpatialEntry, SpatialGridMode, SpatialHashGrid, SpatialIndexed};
pub mod static_scene;
pub mod streaming;
pub use representation::{
    PrewarmRequest, RepresentationConfig, RepresentationIndex, RepresentationNode,
    RepresentationSelection, RepresentationStats,
};
pub mod world;

pub use block_soa::{BLOCK_ENTITY_CAPACITY, EntityRowData};
pub use engine_core::{GameplayTag, GameplayTagContainer, GameplayTagRegistry};
pub use light::{LightComponent, LightKind};
pub use scene_graph::{LocalTransform, SceneGraph};
pub use streaming::{
    ActivationBand, CellFileInfo, ChunkBlueprint, ChunkResidency, ChunkSource, ElevatedHorizon,
    SimulationDomain, SlowStreamingPolicy, SlowStreamingState, StreamSources, StreamView,
    StreamingConfig, StreamingSource, StreamingStats, SystemActivity, ViewCoverage,
};
pub use world::{
    BoneSocketAttachment, EntityLocation, EntityRef, EntityResolution, EntitySpawnDesc,
    KeepResident, MigrationRequest, PersistenceEditor, PersistentEntityId, SimulationOrigins,
    SpatialChunk, SpatialSample, StreamingSources, World,
};
