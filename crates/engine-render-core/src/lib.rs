//! Render ECS. Immutable snapshot columns feed frame systems, which emit
//! resource-dependent GPU systems for the RHI.

pub mod blackboard;
pub mod cluster_templates;
mod config;
mod context;
mod exposure;
mod history;
pub use history::HistorySignal;
mod signals;
pub use exposure::CameraExposure;
pub mod geometry_streaming;
pub mod gpu_scene;
pub mod layout;
pub mod lighting_luts;
pub mod paging;
pub mod ray_scene;
pub mod rdg;
pub mod reconstruction;
pub mod snapshot;
pub mod static_scene;
pub mod streaming;
pub mod systems;
pub mod virtual_texture;

pub mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

pub use blackboard::{RenderBlackboard, RenderImageResource};
pub use config::{
    CloudMode, DenoiseMode, DirectMode, FogMode, GeometryTuning, IndirectMode, LightGuideMode,
    LightSamples, LocalShadows, ParticleMode, PcgMode, RadianceMode, RayWind, ReflectionCache,
    RenderConfig, RenderOptions, ResamplingOptions, SecondaryRays, ShadowMode, SurfaceMode,
};
pub use context::{LightingDemand, RenderContext, RenderRequests, RenderSystem, WorldGridDemand};
pub use engine_core::system_graph::SystemSpec;
pub use geometry_streaming::{GeomStreamStats, GeometryStreamingSystem};
pub use gpu_scene::{
    FrameRenderTargets, GpuMeshBuffers, GpuSceneCache, HiZLayout, MemoryPressure,
    RenderMemoryStats, RenderPipelines,
};
pub use layout::cluster_args;
pub use paging::PageBudgets;
pub use rdg::{
    DispatchSize, GpuCommand, GpuSystemGraph, QueueBatch, RdgAliasRegion, RdgBufferId,
    RdgBufferUsage, RdgCompileReport, RdgImageAccess, RdgImageId, RdgQueue, RdgUsage,
    RenderGraphCapture,
};
pub use signals::{
    CameraLightGrid, ComputeBuffer, DiffuseExitance, DiffuseSignal, DirectionalCache,
    FilteredShadow, LightingCacheFrame, PixelHistory, ScreenProbeSeeds, SkySpecular,
    SpecularSignal, StochasticDirect,
};
pub use snapshot::{
    CAMERA_FLAG_RESET_HISTORY, CameraSnapshot, ExtractionCache, FAR_SHADOW_MIN_RADIUS_M,
    GpuAssemblyPart, GpuAtmosphereParams, GpuCamera, GpuDrawInstance, GpuFeedbackPacket,
    GpuInstancePatch, GpuLight, GpuMaterial, GpuMeshTableEntry, GpuPrevModel, GpuSkinVertex,
    GpuVertex, GpuVisFrameDesc, GpuVsmFrame, INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR,
    INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_INDEX_U16, RenderBounds, RenderGeometry, RenderItem,
    RenderMotion, RenderPageStats, RenderScene, RenderSkin, RenderSnapshot, RenderSurface,
    RenderTransform, RenderView, RenderWorld, SkinSlices, SnapshotInput,
};
pub use streaming::{DagTraversalStats, GpuStreamStats, GpuTransferStaging, StaticBlockStats};
pub use systems::{RenderFrame, RenderSystemGraph};
pub use virtual_texture::{
    GpuVtDescriptor, RuntimeTileProducer, RuntimeTileRequest, SvtRuntimeStats, VT_FLAG_BC5,
    VT_FLAG_HW_SRGB, VT_FLAG_NORMAL_MAP, VT_FLAG_RESIDENT, VT_FLAG_SRGB, VT_FLAG_TILED_SVT,
    VT_FLAG_UV_LUT, VirtualTextureSystem,
};

#[cfg(test)]
mod optics_tests;
