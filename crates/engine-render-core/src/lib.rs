//! Modular rendering kernel:
//! - Immutable `RenderSnapshot` extracted from chunked `World` (Camera-Relative + 64B `GpuLight`)
//! - Declarative `GpuSystemGraph` & compiler (topological sort, dead-pass culling, automatic
//!   `vkCmdPipelineBarrier2` & `vk::ImageLayout` state tracking)
//! - Strongly-typed `RenderBlackboard` for zero-coupling inter-module communication
//! - Pluggable domain traits (`RenderModule`, `ShadowAlgorithm`, `LightingAlgorithm`,
//!   `DenoiserBackend`, `PostProcessStage`)
//! - GPU `GpuTransferStaging` (`StagingRingBuffer` + Dedicated Async Transfer Queue telemetry)
//! - `GpuSceneCache` & `FrameRenderTargets` backed by `ash` + `gpu-allocator` + `BindlessHeap`.

pub mod blackboard;
pub mod cluster_templates;
pub mod geometry_streaming;
pub mod gpu_scene;
pub mod layout;
pub mod lighting_luts;
pub mod modules;
pub mod paging;
pub mod ray_scene;
pub mod rdg;
pub mod snapshot;
pub mod streaming;
pub mod virtual_texture;

pub mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

pub use blackboard::{RenderBlackboard, RenderImageResource};
pub use geometry_streaming::{GeomStreamStats, GeometryStreamingSystem};
pub use gpu_scene::{
    FrameRenderTargets, GpuMeshBuffers, GpuSceneCache, HiZLayout, RenderPipelines,
};
pub use modules::{
    DenoiseMode, DenoiserBackend, LightingAlgorithm, ModularRenderPipeline, PostProcessStage,
    RenderConfig, RenderModule, RenderStage, ShadowAlgorithm,
};
pub use paging::PageBudgets;
pub use rdg::{
    GpuCommand, GpuSystemGraph, QueueBatch, RdgAliasRegion, RdgBufferId, RdgBufferUsage,
    RdgCompileReport, RdgImageAccess, RdgImageId, RdgQueue, RdgUsage, RenderGraphCapture,
};
pub use snapshot::{
    CAMERA_FLAG_RESET_HISTORY, CameraSnapshot, FAR_SHADOW_MIN_RADIUS_M, GpuAssemblyPart,
    GpuAtmosphereParams, GpuCamera, GpuDrawInstance, GpuFeedbackPacket, GpuInstancePatch, GpuLight,
    GpuMaterial, GpuMeshTableEntry, GpuPrevModel, GpuSkinVertex, GpuVertex, GpuVisFrameDesc,
    GpuVsmFrame, INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR, INST_FLAG_CLUSTER_LOD,
    INST_FLAG_FOLIAGE, INST_FLAG_HLOD_PROXY, INST_FLAG_TOMBSTONE, INST_FLAG_VSM_STATIC_SKIN,
    INST_FLAG_WATER, MESH_FLAG_INDEX_U16, MESH_FLAG_VOXEL_DAG, RenderBounds, RenderGeometry,
    RenderItem, RenderMotion, RenderPageStats, RenderScene, RenderSkin, RenderSnapshot,
    RenderSurface, RenderTransform, RenderView, RenderWorld, cluster_args, extract_snapshot,
};
pub use streaming::{GpuStreamStats, GpuTransferStaging};
pub use virtual_texture::{
    GpuVtDescriptor, RuntimeTileProducer, RuntimeTileRequest, SvtRuntimeStats, VT_FLAG_BC5,
    VT_FLAG_HW_SRGB, VT_FLAG_NORMAL_MAP, VT_FLAG_RESIDENT, VT_FLAG_SRGB, VT_FLAG_TILED_SVT,
    VT_FLAG_UV_LUT, VirtualTextureSystem,
};
