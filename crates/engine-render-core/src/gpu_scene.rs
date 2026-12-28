//! Persistent GPU scene state and mesh uploads. Slot buffers, render targets and pipelines have separate owners.

use crate::cluster_args;
use crate::geometry_streaming::GeometryStreamingSystem;
use crate::snapshot::{
    FAR_SHADOW_MIN_RADIUS_M, GpuAssemblyPart, GpuCamera, GpuDrawInstance, GpuFeedbackPacket,
    GpuInstancePatch, GpuMaterial, GpuMeshTableEntry, GpuPrevModel, GpuVertex, GpuVisFrameDesc,
    GpuVsmFrame, INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR, INST_FLAG_MOTION_INVALID,
    INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_BACKFACE_CULLABLE, MESH_FLAG_INDEX_U16, PREV_MODEL_NONE,
    RenderSnapshot, encode_material_gpu, mat4_to_rows3, pack_oct_normal_snorm16x2, pack_skin_vertex,
    pack_unorm8x4,
};
use crate::virtual_texture::VirtualTextureSystem;
use anyhow::Result;
use engine_assets::MaterialKey;
use engine_assets::{
    AssetRegistry, MaterialAsset, MeshAsset, NaniteAssemblyAsset, TextureUsage,
    is_dag_eligible_mesh, is_voxel_dag_mesh, load_or_bake_paged_dag_metadata,
};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::{
    BufferHandle, BufferUsage, Format, ImageAspect, ImageLayout, ImageUsage, IndexType,
};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, StagingCopyCmd,
    StagingRingBuffer, VulkanDevice,
};
use engine_rhi_vulkan::{MemoryClass, MemoryLocation};
use engine_assets::{ClusterGeometryComponent, GeometryMode};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

/// Per-mesh GPU handle record:
/// - Traditional VS/FS meshes (`dag_asset_id == None`) own `vertex_buf`, optional `skin_buf`, and `index_buf`.
/// - Paged Virtual Geometry DAG meshes (`dag_asset_id == Some(id)`) own **ZERO** full-asset vertex/skin/index
///   buffers — all cluster payloads stream on demand through `GeometryStreamingSystem` (64/128 KiB pools)!
pub struct GpuMeshBuffers {
    touched: u64,
    revision: u32,
    pub vertex_buf: Option<GpuBuffer>,
    pub skin_buf: Option<GpuBuffer>,
    pub index_buf: Option<GpuBuffer>,
    pub index_type: IndexType,
    pub index_count: u32,
    pub mesh_idx: u32,
    pub bvh_depth: u32,
    pub dag_asset_id: Option<u32>,
    pub backface_cullable: bool,
}

#[derive(Clone, Copy)]
struct MeshL1Entry {
    epoch: u64,
    id: AssetId,
    policy: ClusterGeometryComponent,
    info: MeshDrawInfo,
}

impl Default for MeshL1Entry {
    fn default() -> Self {
        Self {
            epoch: 0,
            id: AssetId::INVALID,
            policy: ClusterGeometryComponent::default(),
            info: MeshDrawInfo {
                mesh_idx: 0,
                index_count: 0,
                index_buffer: BufferHandle::null(),
                index_type: IndexType::Uint16,
                dag: None,
                bvh_depth: 0,
                revision: 0,
                backface_cullable: false,
            },
        }
    }
}

#[derive(Clone, Copy, Default)]
struct MatL1Entry {
    epoch: u64,
    base: AssetId,
    slot: u32,
}

#[derive(Clone, Copy)]
struct MeshDrawInfo {
    mesh_idx: u32,
    index_buffer: BufferHandle,
    index_type: IndexType,
    index_count: u32,
    dag: Option<u32>,
    bvh_depth: u32,
    revision: u32,
    backface_cullable: bool,
}
impl GpuMeshBuffers {
    fn draw_info(&self) -> MeshDrawInfo {
        MeshDrawInfo {
            mesh_idx: self.mesh_idx,
            index_buffer: self
                .index_buf
                .as_ref()
                .map_or(BufferHandle::null(), |b| b.handle),
            index_type: self.index_type,
            index_count: self.index_count,
            dag: self.dag_asset_id,
            bvh_depth: self.bvh_depth,
            revision: self.revision,
            backface_cullable: self.backface_cullable,
        }
    }
}

mod frame_buffers;
pub(crate) mod light_history;
mod lighting_luts;
pub use lighting_luts::LightingLuts;
mod memory;
pub use memory::{MemoryPressure, RenderMemoryStats};
pub mod spatial_culling;
pub use spatial_culling::{
    CullViewFrustum, CullWorkItem, InstanceChunk, PackedChunkAttributes, SpatialCellCoord,
    SpatialHashSceneIndex,
};
mod targets;
pub mod transient_pools;
mod traversal;
pub use frame_buffers::{DrawIndexedIndirectCmd, DynamicFrameBuffers};
pub use targets::{
    BuiltInTransient, FrameRenderTargets, HiZLayout, TargetBindlessSlots,
};
pub(crate) use targets::CachedComputeBuffer;
pub use transient_pools::{AllocatedTransient, TransientBufferPool, TransientTargetPool};
pub use traversal::{BvhLevel, BvhPass};

#[derive(Clone, Copy, Debug)]
pub struct DrawBatch {
    pub batch_idx: u32,
    pub index_buffer: BufferHandle,
    pub index_type: IndexType,
    pub index_count: u32,
    pub base_instance: u32,
    pub instance_count: u32,
    pub cast_shadow: bool,
    pub far_shadow_caster: bool,
    pub two_sided: bool,
    pub has_discard: bool,
}

/// Device-lifetime shared GPU infrastructure (`gpu_scene.shared`).
/// Owned once per Vulkan device and shared across all worlds, viewports, and in-flight slots.
pub struct RenderDeviceShared {
    pub device: Arc<VulkanDevice>,
    pub bindless: Arc<BindlessHeap>,
    /// Backend-agnostic [`engine_rhi::RhiDevice`] handle used by `SkyState`, `ExposureState`,
    /// and all feature-owned buffer/image allocations.
    pub rhi: Arc<dyn engine_rhi::RhiDevice>,
    pub pipeline_registry: crate::PipelineRegistry,
    /// Device-shared compiled feature pipelines and stateless shared GPU LUTs (e.g. `SkyState`).
    pub features: crate::FeatureStorage,
    pub(crate) deletions: Arc<DeferredDeletionQueue>,
    memory: memory::MemoryMonitor,
    /// Persistent UE6-modeled crack-free Nanite Tessellation lookup tables (560 regular + 120 immediate patterns).
    pub tess_table: crate::GpuTessellationTable,
    pub lighting_luts: LightingLuts,
    /// Optional offline `.ndag` disk cache directory (zero runtime re-baking when populated!).
    pub dag_cache_dir: Option<PathBuf>,
}

/// World-lifetime persistent GPU scene pools & streaming caches (`gpu_scene.world`).
/// Shared across all viewports rendering the same world (primary, PiP, reflection, editor).
pub struct GpuWorldScene {
    pub rays: crate::ray_scene::RayScene,
    /// Decoupled Virtual Texture & Physical Cache Subsystem (opaque `VirtualTextureId` -> `GpuVtDescriptor[]`)!
    pub vt: VirtualTextureSystem,
    /// Systematic UE6-modeled Runtime Virtual Texture GPU runtime (lazy-allocated only when volumes exist).
    pub rvt: crate::virtual_texture::RvtGpuRuntime,
    /// Real P2 Cluster-Page-Level On-Demand Virtual Geometry Streaming Engine (`64 KiB` Root + `128 KiB` Streaming)!
    pub geom_streaming: GeometryStreamingSystem,
    /// Persistent `GpuOnly` Mesh Table (`GpuMeshTableEntry[MAX_MESHES]`) replacing 3×8B BDAs per instance!
    pub mesh_table_buf: GpuBuffer,
    /// Persistent `GpuOnly` `AssemblyTransforms` SSBO (`GpuAssemblyPart[MAX_ASSEMBLY_PARTS]`, 64B each)
    /// for 100% zero-flattening GPU-native Nanite Assemblies!
    pub assembly_transforms_buf: GpuBuffer,
    /// Persistent `GpuOnly` GPUScene Instance Buffer (`GpuDrawInstance[MAX_INSTANCES]`, 96B each) updated via dirty-scatter!
    pub instances_gpu_buf: GpuBuffer,
    /// Persistent Dirty-Tracked `GpuOnly` Material Table (`GpuMaterial[MAX_MATERIALS]`, zero per-frame rewrite!)
    pub material_table_buf: GpuBuffer,
    pub(crate) surfaces: surfaces::SurfacePool,
    programs: programs::Programs,
    instances: instances::Instances,
    /// Hierarchical 8×8×8 spatial hash index incrementally synced from `dirty_patches`.
    pub spatial_culling: SpatialHashSceneIndex,
    pub draw_batches: Vec<DrawBatch>,
    pub active_instance_count: u32,
    /// Upper bound of the bottom-up dynamic ECS region (`[0 .. active_dyn_span)`).
    pub active_dyn_span: u32,
    /// Lower bound of the top-down static/FastGeo region (`[active_static_low .. MAX_INSTANCES)`).
    pub active_static_low: u32,
    pub active_dag_instance_count: u32,
    pub active_assembly_instance_count: u32,
    pub active_skeletal_foliage_count: u32,
    pub active_light_count: u32,
    pub light_load: [u32; 2],
    pub dirty_patch_count: u32,
    pub max_scene_bvh_depth: u32,
    pub dag_assets_baked: u32,
    pub dag_cache_hits: u32,
    pub dag_cache_misses: u32,
    pub static_blocks: crate::StaticBlockStats,
    /// Incremental HLOD page IDs that became GPU-resident on this frame.
    pub resident_static_entered: Vec<u32>,
    /// Incremental HLOD page IDs that ceased being GPU-resident on this frame.
    pub resident_static_exited: Vec<u32>,
    /// Bitset tracking previously confirmed GPU-resident HLOD representation pages.
    resident_page_bits: Vec<bool>,
    /// Reusable per-frame mark buffer diffed against `resident_page_bits`.
    resident_page_frame_mark: Vec<bool>,
    pub(crate) candidate_triangles: crate::streaming::TriangleCandidates,
    meshes: HashMap<(AssetId, bool, bool), GpuMeshBuffers>,
    /// Fast `AssetId -> runtime_aid` index of registered `.ndag` meshes for `RayScene` MegaGeometry.
    pub(crate) asset_dag_id: HashMap<AssetId, u32>,
    free_mesh_indices: Vec<u32>,
    asset_changes: pools::AssetChanges,
    pending_mesh_uploads: BTreeMap<u32, GpuMeshTableEntry>,
    /// Queued traditional mesh vertex/index/skin payloads uploaded asynchronously on the
    /// Dedicated Transfer Queue in `SceneTransfer` (zero CPU fence stalls in `InstanceSync`!).
    pending_mesh_data: Vec<(BufferHandle, Vec<u8>)>,
    asset_to_assembly_slice: HashMap<AssetId, assemblies::AssemblyEntry>,
    assembly_ranges: crate::paging::TableRanges,
    pending_assembly_uploads: BTreeMap<u32, GpuAssemblyPart>,
    /// Chunk-quantized LWC scene origin (1024m snap) keeping static instances bit-identical in `instances_gpu_buf`!
    scene_origin: glam::DVec3,
    scene_origin_initialized: bool,
    frame_stamp: u64,
    geometry_revision: u32,
    force_full_instance_sync: bool,
    /// Dense `mesh_idx -> (index_buffer, index_type, index_count)` lookup for traditional indexed RVT writers.
    mesh_index_info: Vec<Option<(BufferHandle, IndexType, u32)>>,
    /// Dense `mesh_idx -> dag_asset_id` lookup for frustum-culled `.ndag` `SpatialHashSceneIndex` prefetch.
    mesh_dag_handles: Vec<Option<u32>>,
    pending_mat_uploads: BTreeMap<u32, GpuMaterial>,
    /// Per-`sync_instances` monotonic epoch for zero-hash direct-mapped L1 mesh/material caches.
    sync_epoch: u64,
    /// Direct-mapped 2048-entry Fibonacci-hashed L1 mesh cache for cold/prewarm static pages.
    mesh_l1: Vec<MeshL1Entry>,
    /// Direct-mapped 1024-entry Fibonacci-hashed L1 base-material cache.
    mat_l1: Vec<MatL1Entry>,
    /// Monotonic counter bumped on mesh insert/eviction to invalidate `Blocks::Resident` & shared-page caches.
    mesh_edits: u64,
    /// Monotonic counter bumped on Nanite Assembly insert/retire to invalidate shared-page caches.
    assembly_edits: u64,
    /// O(1) dense per-mesh-slot LRU touch stamp synced in `refresh_geometry_pool`.
    mesh_slot_touched: Vec<u64>,
    /// Pre-resolved static `RenderBatch::Shared(Arc<RenderColumns>)` cache keyed by `Arc::as_ptr`
    /// and validated via `Weak::strong_count() > 0` + `(mesh_edits, surface_edits, assembly_edits, scene_origin)`.
    shared_page_cache: HashMap<usize, sync::CachedSharedPage>,
    /// Reusable per-frame entity/row/motion scratch vectors avoiding RT heap churn in `sync_instances`.
    sync_entities: Vec<engine_core::EntityId>,
    sync_rows: Vec<(bool, GpuDrawInstance)>,
    sync_motion: Vec<GpuPrevModel>,
    /// Dirty hint guarding O(1) steady-state skip in `release_cold_mesh_cpu_geometry`.
    pending_cold_mesh_release: std::sync::atomic::AtomicBool,
}

/// Per-in-flight-frame-slot (`MAX_FRAMES_IN_FLIGHT = 2`) staging/uniform rings and `N - 2`
/// retired GPU feedback packets (`gpu_scene.slots`).
pub struct InFlightSlotPool {
    pub(crate) frame_bufs: [DynamicFrameBuffers; MAX_FRAMES_IN_FLIGHT],
    /// Reusable linear-arena `GpuSystemGraph` retained across frames for zero per-pass heap churn.
    /// Wrapped in `Mutex` solely to preserve `GpuSceneCache: Sync` (accessed lock-free via `get_mut`).
    pub(crate) rdg_scratch: std::sync::Mutex<crate::GpuSystemGraph>,
    /// Per-slot upload versions avoiding redundant `write_mapped` on steady frames.
    dag_slot_version: [u64; MAX_FRAMES_IN_FLIGHT],
    draw_groups_version: u64,
    draw_groups_slot_version: [u64; MAX_FRAMES_IN_FLIGHT],
    indirect_template_version: u64,
    indirect_slot_version: [u64; MAX_FRAMES_IN_FLIGHT],
    cached_groups: Vec<u32>,
    cached_init_indirect: Vec<DrawIndexedIndirectCmd>,
    shadow_quality: crate::paging::QualityScale,
    geometry_quality: crate::paging::QualityScale,
    pub geometry_error_scale: f32,
    /// Latest zero-stall GPU->CPU feedback packet retired from frame `N - 2`.
    pub last_gpu_feedback: GpuFeedbackPacket,
    /// Latest zero-stall GPU-deduplicated SVT tile feedback keys retired from frame `N - 2` (up to 256/frame!).
    pub last_svt_requests: Vec<(u32, u32)>,
    pub svt_feedback_probe_failures: u32,
    /// Latest zero-stall GPU-deduplicated Geometry Page Streaming requests `(req_key, prio)` retired from `N - 2`.
    pub geom_feedback_probe_failures: u32,
    pub last_geom_feedback_requests: Vec<(u32, u32)>,
    /// Latest zero-stall resident streaming geometry page active-use bitmask (1 bit / physical slot) retired from `N - 2`.
    pub last_geom_page_used_bits: [u32; GeometryStreamingSystem::USED_BITS_WORDS],
    /// Latest zero-stall GPU->CPU Cluster DAG + BVH8 + Depth-Bucket Brick + Per-Pixel Bin counters retired from frame `N - 2`.
    pub last_cluster_args: [u32; cluster_args::WORD_COUNT],
}

/// Central Render Thread GPU Scene coordinator composed of 4 lifecycle-aligned subsystems:
/// - `shared`: device-lifetime shared Vulkan device, bindless heap, compiled pipelines, LUTs & deletions
/// - `world`: world-lifetime persistent GPU scene buffers, `RayScene`, SVT, RVT, `.ndag` streaming & `SpatialHashSceneIndex`
/// - `slots`: `MAX_FRAMES_IN_FLIGHT` dynamic per-slot uniform/queue rings and `N - 2` retired feedback
/// - `viewport`: active per-viewport `RenderViewport` (targets, histories, reconstruction, viewport features) + O(1) swappable secondaries
pub struct GpuSceneCache {
    pub shared: RenderDeviceShared,
    pub world: GpuWorldScene,
    pub slots: InFlightSlotPool,
    pub viewport: crate::RenderViewport,
}

impl GpuSceneCache {
    pub const MAX_INSTANCES: usize = crate::layout::GPU_MAX_INSTANCES as usize;
    pub const MAX_MESHES: usize = engine_gpu_abi::GPU_MAX_MESHES;
    pub const MAX_ASSEMBLY_PARTS: usize = 16_384;
    pub const MAX_DYNAMIC_PREV_MODELS: usize = 16_384;
    pub const MAX_BATCHES: usize = 4_096;
    pub const MAX_LIGHTS: usize = crate::layout::MAX_LIGHTS as usize;
    pub const MAX_MATERIALS: usize = 1_024;
    pub const MAX_SKIN_MATRICES: usize = engine_gpu_abi::GPU_MAX_SKIN_MATRICES;
    pub const MAX_BVH_QUEUE: usize = 524_288;
    pub const MAX_CLUSTERS: usize = 2_097_152;
    pub const TRIANGLE_QUEUE_BYTES: usize =
        crate::layout::DAG_TRI_LIMIT as usize * Self::TRIANGLE_JOB_BYTES;
    pub const MAX_BRICK_JOBS: usize = crate::layout::DAG_BRICK_LIMIT as usize;
    /// Queue entries per cascade, in mesh workgroups (not individual bricks).
    pub const MAX_SHADOW_BRICK_JOBS: usize = 524_288;
    /// Total indexed visibility draw slot capacity (`MAX_INSTANCES + WIDE_SLOTS`) for VSM shadow lists.
    pub const INDEXED_DRAW_SLOT_BYTES: u64 =
        ((Self::MAX_INSTANCES + batches::WIDE_SLOTS) * std::mem::size_of::<u32>()) as u64;
    pub const MAX_SOFT_BRICKS: usize = 3_932_160; // 61,440 WGs (< 65,535 min Vulkan dispatch X) & fits 22-bit packVisBrick!
    pub const DEFERRED_CLUSTERS_BYTES: usize = Self::MAX_CLUSTERS * size_of::<[u32; 4]>();
    pub const UNSORTED_SOFT_BRICKS_BYTES: usize = Self::MAX_SOFT_BRICKS * size_of::<[u32; 4]>();
    // Main and shadow views share the two-word triangle job encoding in shaders/core/common.slang.
    const TRIANGLE_JOB_BYTES: usize = {
        assert!(Self::MAX_INSTANCES <= 1 << 17);
        assert!(Self::MAX_ASSEMBLY_PARTS < 1 << 15);
        assert!(crate::layout::VSM_PAGE_WIDTHS.len() < 8);
        let page_limit = 1 << (28 - engine_assets::CLUSTER_INDEX_BITS);
        assert!(GeometryStreamingSystem::MAX_ROOT_PAGES <= page_limit);
        assert!(GeometryStreamingSystem::MAX_STREAMING_PAGES <= page_limit);
        assert!(crate::layout::DAG_TRI_LIMIT <= 1 << 21);
        size_of::<[u32; 2]>()
    };
    /// Both shadow queues borrow scratch memory after main-view recovery
    /// and the last brick scatter have retired.
    pub const MAX_SHADOW_CLUSTERS: usize = {
        assert!(Self::UNSORTED_SOFT_BRICKS_BYTES >= Self::DEFERRED_CLUSTERS_BYTES);
        Self::DEFERRED_CLUSTERS_BYTES / Self::TRIANGLE_JOB_BYTES
    };

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: Arc<BindlessHeap>,
        deletions: Arc<DeferredDeletionQueue>,
        reconstruction: crate::reconstruction::Reconstruction,
        dag_cache_dir: Option<PathBuf>,
        io: &engine_jobs::io::IoPool,
        transient_plan: Option<&crate::TransientLifetimePlan>,
        ray_backend: crate::RayAccelBackend,
    ) -> Result<Self> {
        let pipeline_cache_dir = dag_cache_dir
            .as_ref()
            .and_then(|d| d.parent().map(|p| p.join("pipeline_cache")));
        let pipeline_registry = crate::PipelineRegistry::new(
            Arc::clone(&device),
            bindless.pipeline_layout,
            pipeline_cache_dir,
        );
        let features = crate::FeatureStorage::default();
        let viewport = crate::RenderViewport::from_reconstruction(
            crate::ViewportId::PRIMARY,
            &device,
            &bindless,
            reconstruction,
            transient_plan,
        )?;
        let vtex_cache_dir = dag_cache_dir
            .as_ref()
            .and_then(|d| d.parent().map(|p| p.join("baked_vtex")));
        let vt = VirtualTextureSystem::new(
            Arc::clone(&device),
            Arc::clone(&bindless),
            Arc::clone(&deletions),
            vtex_cache_dir,
            io,
        )?;
        let geom_streaming =
            GeometryStreamingSystem::with_ray_backend(Arc::clone(&device), io, ray_backend)?;

        let mesh_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
            "PersistentMeshTable_GpuOnly",
            (Self::MAX_MESHES * std::mem::size_of::<GpuMeshTableEntry>()) as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let assembly_transforms_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
            "PersistentAssemblyTransforms_GpuOnly_80B",
            (Self::MAX_ASSEMBLY_PARTS * std::mem::size_of::<GpuAssemblyPart>()) as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let instances_gpu_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
            "PersistentInstances_GpuOnly_96B",
            (Self::MAX_INSTANCES * std::mem::size_of::<GpuDrawInstance>()) as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let material_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Scene,
            "PersistentMaterialTable_GpuOnly",
            (Self::MAX_MATERIALS * std::mem::size_of::<GpuMaterial>()) as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let default_mat = encode_material_gpu(
            &MaterialAsset::default(),
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
        );

        let tess_table = crate::GpuTessellationTable::upload(&device)?;
        let frame_bufs = DynamicFrameBuffers::new_pair(&device)?;

        let tables = lighting_luts::StagedLuts::new(&device)?;
        device.immediate_submit(|enc| {
            tables.record(enc);
        })?;
        let lighting_luts = tables.publish(&bindless);

        let rhi: Arc<dyn engine_rhi::RhiDevice> = Arc::new(engine_rhi_vulkan::VulkanRhiDevice::new(
            Arc::clone(&device),
            Arc::clone(&bindless),
        ));
        Ok(Self {
            shared: RenderDeviceShared {
                device,
                bindless,
                rhi,
                pipeline_registry,
                features,
                deletions,
                memory: Default::default(),
                tess_table,
                lighting_luts,
                dag_cache_dir,
            },
            world: GpuWorldScene {
                rays: Default::default(),
                vt,
                rvt: crate::virtual_texture::RvtGpuRuntime::default(),
                geom_streaming,
                mesh_table_buf,
                assembly_transforms_buf,
                instances_gpu_buf,
                material_table_buf,
                surfaces: surfaces::SurfacePool::default(),
                programs: Default::default(),
                instances: instances::Instances::default(),
                spatial_culling: SpatialHashSceneIndex::default(),
                draw_batches: Vec::new(),
                active_instance_count: 0,
                active_dyn_span: 0,
                active_static_low: Self::MAX_INSTANCES as u32,
                active_dag_instance_count: 0,
                active_assembly_instance_count: 0,
                active_skeletal_foliage_count: 0,
                active_light_count: 0,
                light_load: [0; 2],
                dirty_patch_count: 0,
                max_scene_bvh_depth: 1,
                dag_assets_baked: 0,
                dag_cache_hits: 0,
                dag_cache_misses: 0,
                static_blocks: Default::default(),
                resident_static_entered: Vec::new(),
                resident_static_exited: Vec::new(),
                resident_page_bits: Vec::new(),
                resident_page_frame_mark: Vec::new(),
                candidate_triangles: Default::default(),
                meshes: HashMap::new(),
                asset_dag_id: HashMap::new(),
                free_mesh_indices: Vec::new(),
                asset_changes: pools::AssetChanges::default(),
                pending_mesh_uploads: BTreeMap::new(),
                pending_mesh_data: Vec::new(),
                asset_to_assembly_slice: HashMap::new(),
                assembly_ranges: crate::paging::TableRanges::new(Self::MAX_ASSEMBLY_PARTS as u32),
                pending_assembly_uploads: BTreeMap::new(),
                scene_origin: glam::DVec3::ZERO,
                scene_origin_initialized: false,
                frame_stamp: 0,
                geometry_revision: 0,
                force_full_instance_sync: false,
                mesh_index_info: Vec::new(),
                mesh_dag_handles: Vec::new(),
                pending_mat_uploads: BTreeMap::from([(0, default_mat)]),
                sync_epoch: 0,
                mesh_l1: vec![MeshL1Entry::default(); 2048],
                mat_l1: vec![MatL1Entry::default(); 1024],
                mesh_edits: 1,
                assembly_edits: 1,
                mesh_slot_touched: Vec::new(),
                shared_page_cache: HashMap::new(),
                sync_entities: Vec::new(),
                sync_rows: Vec::new(),
                sync_motion: Vec::new(),
                pending_cold_mesh_release: std::sync::atomic::AtomicBool::new(false),
            },
            slots: InFlightSlotPool {
                frame_bufs,
                rdg_scratch: std::sync::Mutex::new(crate::GpuSystemGraph::new()),
                dag_slot_version: [0; MAX_FRAMES_IN_FLIGHT],
                draw_groups_version: 0,
                draw_groups_slot_version: [0; MAX_FRAMES_IN_FLIGHT],
                indirect_template_version: 0,
                indirect_slot_version: [0; MAX_FRAMES_IN_FLIGHT],
                cached_groups: Vec::new(),
                cached_init_indirect: Vec::new(),
                shadow_quality: Default::default(),
                geometry_quality: Default::default(),
                geometry_error_scale: 1.0,
                last_gpu_feedback: GpuFeedbackPacket::default(),
                last_svt_requests: Vec::with_capacity(512),
                svt_feedback_probe_failures: 0,
                geom_feedback_probe_failures: 0,
                last_geom_feedback_requests: Vec::with_capacity(512),
                last_geom_page_used_bits: [0u32; GeometryStreamingSystem::USED_BITS_WORDS],
                last_cluster_args: [0u32; cluster_args::WORD_COUNT],
            },
            viewport,
        })
    }

    /// Repack dynamic transient render targets whenever the system graph topology changes.
    pub(crate) fn ensure_transient_targets(
        &mut self,
        plan: &crate::TransientLifetimePlan,
        retire_timeline: u64,
    ) -> Result<()> {
        self.viewport.targets.ensure_transient_plan(
            &self.shared.device,
            &self.shared.bindless,
            &self.shared.deletions,
            plan,
            retire_timeline,
        )
    }

    /// Update observed Pass-level lifetimes and repack both the transient image heap
    /// (`TransientTargetPool`) and the shared linear transient buffer heap (`TransientBufferPool`).
    pub(crate) fn update_transient_pools(
        &mut self,
        retire_timeline: u64,
        config_hash: u64,
        base_plan: &crate::TransientLifetimePlan,
        observed: &crate::ObservedPassLifetimes,
    ) -> Result<()> {
        self.viewport.targets.observe_transient_images(
            &self.shared.device,
            &self.shared.bindless,
            &self.shared.deletions,
            base_plan,
            retire_timeline,
            config_hash,
            observed,
        )?;
        self.viewport
            .targets
            .transient_buffers
            .lock()
            .unwrap()
            .observe_and_repack(
                &self.shared.device,
                &self.shared.deletions,
                retire_timeline,
                config_hash,
                base_plan.extend_lifetimes,
                observed,
            )
    }

    /// Identifies the content bound to an instance independently of table
    /// indices, which can be recycled on the same frame as a hot reload.
    /// Mesh and texture tables contain indirect addresses not present as
    /// individual RDG resource handles. Conservatively protect their targets.
    pub(crate) fn declare_resources(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
    ) -> Result<()> {
        let site = engine_rhi::ResourceSiteDesc::new("InstanceSync", "Mesh table", "Graphics");
        frame.audit_buffer(self.world.mesh_table_buf.handle, site, false)?;
        frame.audit_buffer(self.world.material_table_buf.handle, site, false)?;
        self.declare_programs(frame, site)?;
        for mesh in self.world.meshes.values() {
            for buf in [&mesh.vertex_buf, &mesh.skin_buf, &mesh.index_buf]
                .into_iter()
                .flatten()
            {
                frame.audit_buffer(buf.handle, site, false)?;
            }
        }
        self.world.geom_streaming.declare_resources(frame)?;
        self.world.rvt.declare_resources(frame)?;
        self.world.vt.declare_resources(frame)
    }

    /// Track all active RVT physical atlases & page tables for read-only sampling in an RDG pass.
    pub fn rvt_read_accesses(
        &self,
        slot: usize,
        rdg: &mut crate::GpuSystemGraph,
        images: &mut Vec<crate::RdgImageAccess>,
        buffers: &mut Vec<(crate::RdgBufferId, crate::RdgBufferUsage)>,
        buf_usage: crate::RdgBufferUsage,
    ) {
        self.world.rvt.track_read_accesses(
            rdg,
            self.slots.frame_bufs[slot].rvt_table_buf.handle,
            images,
            buffers,
            buf_usage,
        );
    }
}

mod assemblies;
mod batches;
mod blocks;
mod device_ops;
mod feedback;
mod instances;
mod pools;
mod programs;
mod surfaces;
mod sync;
mod tables;
mod upload;
mod view;
