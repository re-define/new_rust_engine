//! Initialization of the four-layer persistent [`GpuSceneCache`].

use super::*;

impl GpuWorldScene {
    fn new(
        device: &Arc<VulkanDevice>,
        vt: VirtualTextureSystem,
        geom_streaming: GeometryStreamingSystem,
    ) -> Result<Self> {
        let scene_ssbo = |name, bytes| {
            GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Scene,
                name,
                bytes,
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )
        };
        let mesh_table_buf = scene_ssbo(
            "PersistentMeshTable_GpuOnly",
            (GpuSceneCache::MAX_MESHES * std::mem::size_of::<GpuMeshTableEntry>()) as u64,
        )?;
        let assembly_transforms_buf = scene_ssbo(
            "PersistentAssemblyTransforms_GpuOnly_64B",
            (GpuSceneCache::MAX_ASSEMBLY_PARTS * std::mem::size_of::<GpuAssemblyPart>()) as u64,
        )?;
        let instances_gpu_buf = scene_ssbo(
            "PersistentInstances_GpuOnly_96B",
            (GpuSceneCache::MAX_INSTANCES * std::mem::size_of::<GpuDrawInstance>()) as u64,
        )?;
        let material_table_buf = scene_ssbo(
            "PersistentMaterialTable_GpuOnly",
            (GpuSceneCache::MAX_MATERIALS * std::mem::size_of::<GpuMaterial>()) as u64,
        )?;
        let default_mat =
            encode_material_gpu(&MaterialAsset::default(), MaterialTextureSlots::UNBOUND);

        Ok(Self {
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
            active_static_low: GpuSceneCache::MAX_INSTANCES as u32,
            active_dag_instance_count: 0,
            active_assembly_instance_count: 0,
            active_skeletal_foliage_count: 0,
            active_light_count: 0,
            light_load: [0; 2],
            world_light_list_dirty: std::sync::atomic::AtomicBool::new(true),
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
            assembly_ranges: crate::paging::TableRanges::new(
                GpuSceneCache::MAX_ASSEMBLY_PARTS as u32,
            ),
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
            pending_cold_mesh_release: HashMap::new(),
        })
    }
}

impl InFlightSlotPool {
    fn new(frame_bufs: [DynamicFrameBuffers; MAX_FRAMES_IN_FLIGHT]) -> Self {
        Self {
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
        }
    }
}

/// Startup inputs for [`GpuSceneCache::new`].
pub struct GpuSceneInit<'a> {
    pub device: Arc<VulkanDevice>,
    pub bindless: Arc<BindlessHeap>,
    pub deletions: Arc<DeferredDeletionQueue>,
    pub reconstruction: crate::reconstruction::Reconstruction,
    pub dag_cache_dir: Option<PathBuf>,
    pub io: &'a engine_jobs::io::IoPool,
    pub transient_plan: Option<&'a crate::TransientLifetimePlan>,
    pub ray_backend: crate::RayAccelBackend,
}

impl GpuSceneCache {
    pub fn new(init: GpuSceneInit<'_>) -> Result<Self> {
        let GpuSceneInit {
            device,
            bindless,
            deletions,
            reconstruction,
            dag_cache_dir,
            io,
            transient_plan,
            ray_backend,
        } = init;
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

        let world = GpuWorldScene::new(&device, vt, geom_streaming)?;
        let tess_table = crate::GpuTessellationTable::upload(&device)?;
        let frame_bufs = DynamicFrameBuffers::new_pair(&device)?;

        let tables = lighting_luts::StagedLuts::new(&device)?;
        device.immediate_submit(|enc| {
            tables.record(enc);
        })?;
        let lighting_luts = tables.publish(&bindless);

        let rhi: Arc<dyn engine_rhi::RhiDevice> = Arc::new(
            engine_rhi_vulkan::VulkanRhiDevice::new(Arc::clone(&device), Arc::clone(&bindless)),
        );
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
            world,
            slots: InFlightSlotPool::new(frame_bufs),
            viewport,
        })
    }
}
