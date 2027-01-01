//! Types available to CPU scene builders. Keep this list explicit so a scene
//! cannot depend on the executors or the full internals of storage and assets.
pub use engine_assets::{
    AssemblyPartPlacement, AssetRegistry, ColliderShape, FOLIAGE_BONE_COUNT, FoliageGeometry,
    GpuWorldSurfaceParams, MaterialAsset, MaterialFlags, MaterialGraph, MeshAsset,
    MeshCpuRetention, MeshFlags, NaniteAssemblyAsset, NaniteAssemblyPart, OpticalLayers,
    ShadingModel, SkeletonAsset, TextureAsset, bake_coverage_pair, foliage::skin_foliage_mesh,
    gltf_loader::load_image_texture, load_gltf_scene, skin_foliage_mesh_in_bounds,
};
pub use engine_audio::{AudioEvent, AudioTicket, AudioTimeline};
pub use engine_core::{
    AssetHandle, AssetId, EntityId, EntityTags, smoothstep, smoothstep_range, time::EngineClock,
    time::FIXED_HZ, time::FrameInput, time::FrameTime,
};
pub use engine_mover::{
    ActionButtons, ControlPlan, ControlStep, Launch, ModeId, MoveContext, MovementPolicy,
    MoverComponent, MoverInputCmd, MoverSyncState, VelocityOverride,
};
pub use engine_physics::{BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, QueryWorld};
pub use engine_procgen::{BiomeEvaluationOptions, BiomeLayerRule, HiGenConfig, HiGenTier};
pub use engine_uaf::{
    EvaluationGraph, GraphDrive, ModuleEventKind, ModuleInitMethod, MotionBank, MotionPose,
    TraitStack, UafInstance, UafModule, UafModuleInstance, UafModuleSpec, VariableHandle,
    VariableScope, VariableSpec, VariableValue,
};
pub use engine_vfx::{
    ColorCurve4, EmitterSpawn, ForceModules, InitialVelocity, LightRendererSpec, ShapeLocation,
    SizeCurve4, SpriteAlign, SpriteBlend, SpriteRendererSpec, SpriteShape, VfxAttachedRibbon,
    VfxBurstEvent, VfxEmitterAsset, VfxLightningEvent, VfxRenderer, VfxRibbonSample,
    VfxRibbonStyle, VfxSystemAsset, VfxSystemId, VfxWorld,
};
pub use engine_world::{
    BoneSocketAttachment, ChunkBlueprint, DataLayerEntry, DataLayerId, DataLayerState,
    DrawDistance, EntitySpawnDesc, FastGeoInstance, FastGeoPage, FastGeoTransformMode,
    KeepResident, LightComponent, LightKind, Phase, SkinComponent, TintComponent, World,
};
