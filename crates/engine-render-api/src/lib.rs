//! Pure, zero-Vulkan scene-facing and cross-feature rendering contracts (`engine-render-api`).
//!
//! Decouples scene packages, CPU simulation (`engine-sim`), and render feature contracts from
//! `engine-render-core`, `engine-rhi-vulkan`, `ash`, and `engine-world`.

pub mod abi;
pub mod atmosphere;
pub mod config;
pub mod exposure;
pub mod extractor;
pub mod paging;
pub mod products;
pub mod reconstruction;
pub mod rvt;
pub mod snapshot;
pub mod vt;

pub use engine_gpu_abi as layout;
pub use engine_rdg::{GpuCommand, RdgDebugConfig, RenderImageResource};

pub use abi::{
    CAMERA_FLAG_RESET_HISTORY, CameraSnapshot, FAR_SHADOW_MIN_RADIUS_M, GpuAssemblyPart, GpuCamera,
    GpuDrawInstance, GpuFeedbackPacket, GpuInstancePatch, GpuLight, GpuMaterial, GpuMeshTableEntry,
    GpuPrevModel, GpuSkinVertex, GpuVertex, GpuVisFrameDesc, GpuVsmFrame,
    INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR, INST_FLAG_MOTION_INVALID,
    INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_BACKFACE_CULLABLE, MESH_FLAG_INDEX_U16, PREV_MODEL_NONE,
    mat4_to_rows3, pack_oct_normal_snorm16x2, pack_skin_vertex, pack_unorm8x4,
};
pub use atmosphere::{AtmosphereFrame, GpuAtmosphereParams, GpuStylizedParams};
pub use config::{
    CloudMode, DenoiseMode, DirectMode, GeometryTuning, IndirectMode, LightSamples, LocalShadows,
    ParticleMode, PcgMode, RadianceMode, RayAccelBackend, RayDemand, RayWind, ReflectionCache,
    RenderConfig, RenderOptions, SecondaryRays, ShadowMode, SurfaceMode,
};
pub use exposure::CameraExposure;
pub use extractor::{DynamicLightPacket, DynamicPointLight, SnapshotExtensions};
pub use paging::{
    FEEDBACK_BYTES, FEEDBACK_MASK, FEEDBACK_SLOTS, PageBudgets, PageLru, QualityScale, TableRanges,
    read_feedback,
};
pub use products::{
    BlackboardSlot, BloomSlot, BloomTargets, BufferKey, DemandSet, GtaoSlot, GtaoTargets,
    MAX_BLOOM_MIPS, ReflectionScratchSlot, ReflectionTarget, RenderDemand, TaaHistorySlot,
    TaaHistoryTargets, buf, demand, prod,
};
pub use reconstruction::{
    NativeDeviceHandle, RayGuides, Reconstruction, ReconstructionFactory, ReconstructionFrame,
    ReconstructionMode, ReconstructionProvider, ReconstructionQuality, ReconstructionRequest,
    TAA_JITTER_PHASES, jitter,
};
pub use rvt::{
    GpuRvtStamp, GpuRvtVolume, GpuRvtVolumeTable, RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES,
    RuntimeVirtualTexture, RvtBakeJob, RvtConfig, RvtDirtyRect, RvtFramePacket, RvtMaterialType,
    RvtPageKey, RvtPreloadRequest, RvtStampKind, RvtStats, RvtVolumeDesc, RvtVolumeId, RvtWorld,
};
pub use snapshot::{
    FAST_GEO_GEN_BIT, FrameColumn, GpuLightHistory, RenderBatch, RenderBatchRef, RenderBounds,
    RenderColumns, RenderGeometry, RenderItem, RenderMotion, RenderPageStats, RenderScene,
    RenderSkin, RenderSnapshot, RenderSurface, RenderTransform, RenderView, SkinSlices,
    SnapshotBuffers,
};
pub use vt::{
    FADE_SHIFT, FADE_STEPS, GpuVtDescriptor, PRIOR_MIP_SHIFT, SvtRuntimeStats, TILE_GRACE,
    VT_FLAG_BC5, VT_FLAG_HW_SRGB, VT_FLAG_NORMAL_MAP, VT_FLAG_RESIDENT, VT_FLAG_SRGB,
    VT_FLAG_TILED_SVT, advance_refinement, next_bias, pack_svt_page_entry, pack_svt_tile_key,
    pack_vt_flags, unpack_svt_tile_key,
};
