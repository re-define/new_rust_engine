//! Render ECS. Immutable snapshot columns feed frame systems, which emit
//! resource-dependent GPU systems for the RHI.

pub mod blackboard;
pub mod dispatch;
pub use engine_render_api::config;
pub use engine_render_api::exposure;
mod context;
mod history;
pub use history::HistorySignal;
mod signals;
pub use exposure::CameraExposure;
pub mod geometry_streaming;
pub use engine_gpu_abi as layout;
pub mod gpu_scene;
pub mod lighting_luts;
pub use engine_render_api::paging;
pub mod pipeline_registry;
pub use engine_render_api::products;
pub mod ray_scene;
pub use engine_rdg as rdg;
pub mod reconstruction;
mod resources;
pub mod snapshot;
pub mod streaming;
pub mod systems;
pub mod tessellation;
pub mod viewport;
pub mod virtual_texture;

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

pub use blackboard::{
    BlackboardSlot, BloomSlot, BloomTargets, GtaoSlot, GtaoTargets, MAX_BLOOM_MIPS,
    ReflectionScratchSlot, ReflectionTarget, RenderBlackboard, RenderImageResource, TaaHistorySlot,
    TaaHistoryTargets,
};
pub use config::{
    CloudMode, DenoiseMode, DirectMode, GeometryTuning, IndirectMode, LightSamples, LocalShadows,
    ParticleMode, PcgMode, RadianceMode, RayAccelBackend, RayWind, ReflectionCache, RenderConfig,
    RenderOptions, SecondaryRays, ShadowMode, SurfaceMode,
};
pub use context::{RenderContext, RenderRequests, RenderSystem, SecondaryRenderEncoder};
pub use engine_core::system_graph::{GraphProduct, SystemSpec, product};
pub use engine_render_api::SnapshotExtensions;
pub use engine_rhi::MemoryLocation;
pub use engine_telemetry::MemoryClass;
pub use geometry_streaming::{GeomStreamStats, GeometryStreamingSystem};
pub use gpu_scene::{
    AllocatedTransient, CullViewFrustum, CullWorkItem, FrameRenderTargets, GpuMeshBuffers,
    GpuSceneCache, GpuWorldScene, HiZLayout, InFlightSlotPool, InstanceChunk, MemoryPressure,
    PackedChunkAttributes, RenderDeviceShared, RenderMemoryStats, SpatialCellCoord,
    SpatialHashSceneIndex, TransientBufferPool, TransientTargetPool,
};
pub use layout::cluster_args;
pub use paging::PageBudgets;
pub use pipeline_registry::{FeatureStorage, PipelineRegistry};
pub use products::{BufferKey, DemandSet, RenderDemand, buf, demand, prod};
pub use ray_scene::KhrBlasPool;
pub use rdg::{
    DispatchSize, GpuCommand, GpuSystemGraph, ObservedPassLifetimes, QueueBatch, RdgAliasRegion,
    RdgBufferId, RdgBufferRange, RdgBufferUsage, RdgCompileReport, RdgDebugConfig, RdgGanttBar,
    RdgImageAccess, RdgImageId, RdgQueue, RdgUsage, RenderGraphCapture,
    transient::{
        IntervalPackSpec, PackResult, PackedPlacement, PlacedResourceCache,
        QUEUE_MASK_ASYNC_COMPUTE, QUEUE_MASK_GRAPHICS, TransientBufferDesc, TransientExtent,
        TransientImageDesc, TransientInterval, TransientLifetimePlan, pack_transient_intervals,
    },
};
pub use resources::{BufferRef, RenderBuffer, RenderImage};
pub use signals::{
    CameraLightGrid, ComputeBuffer, DiffuseExitance, DiffuseSignal, DirectionalCache,
    ExposureState, FilteredShadow, LightingCacheFrame, PixelHistory, ScreenProbeSeeds,
    SkyLutDirtyKey, SkyResources, SkySpecular, SkyState, SpecularSignal,
};
pub use snapshot::{
    CAMERA_FLAG_RESET_HISTORY, CameraSnapshot, FAR_SHADOW_MIN_RADIUS_M, GpuAssemblyPart,
    GpuAtmosphereParams, GpuCamera, GpuDrawInstance, GpuFeedbackPacket, GpuInstancePatch, GpuLight,
    GpuMaterial, GpuMeshTableEntry, GpuPrevModel, GpuSkinVertex, GpuStylizedParams, GpuVertex,
    GpuVisFrameDesc, GpuVsmFrame, INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR,
    INST_FLAG_MOTION_INVALID, INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_INDEX_U16, PREV_MODEL_NONE,
    RenderBounds, RenderGeometry, RenderItem, RenderMotion, RenderPageStats, RenderScene,
    RenderSkin, RenderSnapshot, RenderSurface, RenderTransform, RenderView, SkinSlices,
};
pub use streaming::{DagTraversalStats, GpuStreamStats, GpuTransferStaging, StaticBlockStats};
pub use systems::{RenderFrame, RenderSystemGraph, WorldTickState};
pub use tessellation::{GpuTessellationTable, TessellationTableData};
pub use viewport::{RenderViewport, ViewportId};
pub use virtual_texture::{
    GpuRvtStamp, GpuRvtVolume, GpuRvtVolumeTable, GpuVtDescriptor, RuntimeTileProducer,
    RuntimeTileRequest, RuntimeVirtualTexture, RvtBakeJob, RvtConfig, RvtDirtyRect, RvtFramePacket,
    RvtGpuRuntime, RvtMaterialType, RvtPageKey, RvtPreloadRequest, RvtScheduledBake,
    RvtScratchTargets, RvtStampKind, RvtStats, RvtVolumeDesc, RvtVolumeId, RvtWorld, RvtWriterDraw,
    SvtRuntimeStats, VT_FLAG_BC5, VT_FLAG_HW_SRGB, VT_FLAG_NORMAL_MAP, VT_FLAG_RESIDENT,
    VT_FLAG_SRGB, VT_FLAG_TILED_SVT, VirtualTextureSystem,
};

/// Pack two 16-bit unsigned values (`low` in bits `0..16`, `high` in bits `16..32`) into one `u32`
/// push-constant field (used for packed screen dimensions and bindless slot pairs across `render-*`).
#[inline]
pub fn pack_u16_pair(low: u32, high: u32) -> u32 {
    debug_assert!(low <= 0xFFFF && high <= 0xFFFF);
    (low & 0xFFFF) | (high << 16)
}

struct CachedVisibilityLists([RdgBufferId; 11]);

/// Track the 11 canonical visibility-buffer & raster list buffers (`vis64`, traditional main/pass2,
/// HW/SW cluster lists, HW/SW voxel brick lists) once per frame in [`RenderBlackboard`],
/// avoiding redundant tracking boilerplate across `render-material` and `render-post`.
pub fn track_visibility_lists(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
) -> [RdgBufferId; 11] {
    let t = &env.gpu_scene.viewport.targets;
    let fb = env.frame_buffers();
    bb.get_or_insert_custom(|| {
        CachedVisibilityLists(
            [
                &t.vis64_buf,
                &fb.visible_main_buf,
                &fb.visible_pass2_buf,
                &fb.cluster_vis_pass1_buf,
                &fb.cluster_vis_pass2_buf,
                &fb.cluster_soft_tri_pass1_buf,
                &fb.cluster_soft_tri_pass2_buf,
                &fb.brick_vis_pass1_buf,
                &fb.brick_vis_pass2_buf,
                &fb.brick_soft_pass1_buf,
                &fb.brick_soft_pass2_buf,
            ]
            .map(|b| rdg.track_buffer(b.handle)),
        )
    })
    .0
}

/// Define a lazily compiled compute pipeline bundle stored in `RenderDeviceShared::features`,
/// supporting optional hardware ray-query compute variants that fall back to `PipelineHandle::null()`
/// when ray queries are unavailable.
#[macro_export]
macro_rules! define_compute_pipelines {
    (
        $vis:vis struct $name:ident {
            compute { $($field:ident => $sym:path,)* }
        }
    ) => {
        $vis struct $name {
            $(pub $field: ::engine_rhi::PipelineHandle,)*
        }

        impl $name {
            $vis fn get(env: &$crate::RenderContext) -> ::anyhow::Result<::std::sync::Arc<Self>> {
                env.gpu_scene.shared.features.get_or_init(|| {
                    let programs: &[(&'static str, &[u8])] = &[
                        $((stringify!($field), $sym),)*
                    ];
                    let handles = env
                        .gpu_scene
                        .shared
                        .pipeline_registry
                        .compile_compute_batch(env.workers, programs)?;
                    let mut iter = handles.into_iter();
                    Ok(Self {
                        $($field: iter.next().unwrap(),)*
                    })
                })
            }
        }
    };
    (
        $vis:vis struct $name:ident {
            compute { $($field:ident => $sym:path,)* }
            rays { $($ray:ident => $rsym:path,)* }
        }
    ) => {
        $vis struct $name {
            $(pub $field: ::engine_rhi::PipelineHandle,)*
            $(pub $ray: ::engine_rhi::PipelineHandle,)*
        }

        impl $name {
            $vis fn get(env: &$crate::RenderContext) -> ::anyhow::Result<::std::sync::Arc<Self>> {
                env.gpu_scene.shared.features.get_or_init(|| {
                    let rays = env.gpu_scene.supports_ray_queries();
                    let base: &[(&'static str, &[u8])] = &[
                        $((stringify!($field), $sym),)*
                    ];
                    let with_rays: &[(&'static str, &[u8])] = &[
                        $((stringify!($field), $sym),)*
                        $((stringify!($ray), $rsym),)*
                    ];
                    let programs = if rays { with_rays } else { base };
                    let handles = env
                        .gpu_scene
                        .shared
                        .pipeline_registry
                        .compile_compute_batch(env.workers, programs)?;
                    let mut iter = handles.into_iter();
                    Ok(Self {
                        $($field: iter.next().unwrap(),)*
                        $(
                            $ray: if rays {
                                iter.next().unwrap()
                            } else {
                                ::engine_rhi::PipelineHandle::null()
                            },
                        )*
                    })
                })
            }
        }
    };
}

/// Compile-time Rust <-> Slang push-constant ABI size assertion against SPIR-V reflection.
/// Enforces exact byte-count parity between the host `#[repr(C)]` `Pod` struct and every
/// shader's reflected `StorageClass::PushConstant` block size (zero silent drift).
#[macro_export]
macro_rules! assert_push_abi {
    ($ty:ty => $($sym:path),+ $(,)?) => {
        const _: () = {
            $(
                assert!(
                    ::core::mem::size_of::<$ty>() == $sym,
                    concat!(
                        "Rust <-> Slang push-constant ABI mismatch: ",
                        stringify!($ty),
                        " != ",
                        stringify!($sym)
                    )
                );
            )+
        };
    };
}

#[cfg(test)]
mod optics_tests;
