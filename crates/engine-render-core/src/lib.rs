//! Render ECS. Immutable snapshot columns feed frame systems, which emit
//! resource-dependent GPU systems for the RHI.

pub mod blackboard;
pub mod cluster_templates;
mod context;
pub mod geometry_streaming;
pub mod gpu_scene;
pub mod layout;
pub mod lighting_luts;
pub mod paging;
pub mod ray_scene;
pub mod rdg;
pub mod snapshot;
pub mod streaming;
pub mod systems;
pub mod virtual_texture;

pub mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

pub use blackboard::{RenderBlackboard, RenderImageResource};
pub use context::{
    ComputeBuffer, DenoiseMode, DirectMode, GeometryTuning, IndirectMode, ParticleMode, PcgMode,
    RenderConfig, RenderContext, RenderOptions, RenderSystem, ShadowMode,
};
pub use engine_core::system_graph::SystemSpec;
pub use geometry_streaming::{GeomStreamStats, GeometryStreamingSystem};
pub use gpu_scene::{
    FrameRenderTargets, GpuMeshBuffers, GpuSceneCache, HiZLayout, RenderPipelines,
};
pub use paging::PageBudgets;
pub use rdg::{
    GpuCommand, GpuSystemGraph, QueueBatch, RdgAliasRegion, RdgBufferId, RdgBufferUsage,
    RdgCompileReport, RdgImageAccess, RdgImageId, RdgQueue, RdgUsage, RenderGraphCapture,
};
pub use snapshot::{
    CAMERA_FLAG_RESET_HISTORY, CameraSnapshot, ExtractionCache, FAR_SHADOW_MIN_RADIUS_M,
    GpuAssemblyPart, GpuAtmosphereParams, GpuCamera, GpuDrawInstance, GpuFeedbackPacket,
    GpuInstancePatch, GpuLight, GpuMaterial, GpuMeshTableEntry, GpuPrevModel, GpuSkinVertex,
    GpuVertex, GpuVisFrameDesc, GpuVsmFrame, INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR,
    INST_FLAG_CLUSTER_LOD, INST_FLAG_FOLIAGE, INST_FLAG_HLOD_PROXY, INST_FLAG_VSM_STATIC_SKIN,
    INST_FLAG_WATER, MESH_FLAG_INDEX_U16, MESH_FLAG_VOXEL_DAG, RenderBounds, RenderGeometry,
    RenderItem, RenderMotion, RenderPageStats, RenderScene, RenderSkin, RenderSnapshot,
    RenderSurface, RenderTransform, RenderView, RenderWorld, SkinSlices, SnapshotInput,
    cluster_args,
};
pub use streaming::{DagTraversalStats, GpuStreamStats, GpuTransferStaging};
pub use systems::{RenderFrame, RenderSystemGraph};
pub use virtual_texture::{
    GpuVtDescriptor, RuntimeTileProducer, RuntimeTileRequest, SvtRuntimeStats, VT_FLAG_BC5,
    VT_FLAG_HW_SRGB, VT_FLAG_NORMAL_MAP, VT_FLAG_RESIDENT, VT_FLAG_SRGB, VT_FLAG_TILED_SVT,
    VT_FLAG_UV_LUT, VirtualTextureSystem,
};
