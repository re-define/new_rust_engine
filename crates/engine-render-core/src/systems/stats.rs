//! Read counters from the retired GPU slot and the current streaming tick.
use crate::{GpuSceneCache, GpuStreamStats, cluster_args, layout::feedback};

pub(super) fn collect(gpu_scene: &GpuSceneCache, st: &mut GpuStreamStats) {
    let gpu_fb = &gpu_scene.slots.last_gpu_feedback;
    let ca = &gpu_scene.slots.last_cluster_args;

    st.svt_io = gpu_scene.world.vt.io_stats();
    st.svt_tiles_resident = gpu_scene.world.vt.stats.tiles_resident;
    st.svt_tiles_capacity = gpu_scene.world.vt.stats.tiles_capacity;
    st.svt_tiles_uploaded_this_frame = gpu_scene.world.vt.stats.tiles_uploaded_this_frame;
    st.svt_cache_hits = gpu_scene.world.vt.stats.cache_hits;
    st.svt_cache_misses = gpu_scene.world.vt.stats.misses;
    st.svt_tiles_evicted = gpu_scene.world.vt.stats.evicted;
    st.svt_feedback_probe_failures = gpu_scene.slots.svt_feedback_probe_failures;
    st.svt_feedback_requests = gpu_scene.world.vt.stats.feedback_unique_requests;
    st.svt_residency_mip_bias = gpu_scene.world.vt.stats.residency_mip_bias;
    st.candidate_triangles = gpu_scene.world.candidate_triangles;
    st.effective_indexed_tris_main = gpu_fb.raw[feedback::INDEXED_TRIS];
    st.frustum_visible = gpu_fb.raw[feedback::FRUSTUM_VISIBLE];
    st.hiz_culled_pass1 = gpu_fb.raw[feedback::HIZ_DEFERRED];
    st.hiz_recovered_pass2 = gpu_fb.raw[feedback::HIZ_RECOVERED];
    st.radiance = gpu_fb.raw[feedback::GI_PRIMARY..=feedback::CACHE_REFLECTED]
        .try_into()
        .unwrap();
    st.radiance_merged = gpu_fb.raw[feedback::CACHE_MERGED];
    st.gi_traversal = gpu_fb.raw[feedback::GI_SCREEN_FIRST..=feedback::WC_HW_RAYS]
        .try_into()
        .unwrap();
    st.hit_lighting = gpu_fb.raw[feedback::HIT_RECEIVERS..=feedback::HIT_SELECTED]
        .try_into()
        .unwrap();
    st.gi_disoccluded = gpu_fb.raw[feedback::GI_DISOCCLUDED];
    st.world_cache = gpu_fb.raw[feedback::WC_QUERIES..=feedback::GI_RAYS]
        .try_into()
        .unwrap();
    st.probe_recovery = gpu_fb.raw[feedback::GI_SURFACE_RESCUE..=feedback::GI_HISTORY_RESCUE]
        .try_into()
        .unwrap();
    st.probe_coverage = gpu_fb.raw[feedback::GI_DEMAND..=feedback::GI_GAPS]
        .try_into()
        .unwrap();
    st.probe_directions[..6]
        .copy_from_slice(&gpu_fb.raw[feedback::GI_SPLIT..=feedback::GI_BIN_ACTIVE]);
    st.probe_directions[6] = gpu_fb.raw[feedback::GI_LIT_MIXED];
    st.adaptive_allocation = gpu_fb.raw[feedback::GI_REDUNDANT..=feedback::GI_DUAL_TILE]
        .try_into()
        .unwrap();
    st.irradiance_field = gpu_fb.raw[feedback::FIELD_MARKED..=feedback::FIELD_MISSING]
        .try_into()
        .unwrap();
    st.radiance_pages = gpu_fb.raw[feedback::RC_COARSE..=feedback::RC_OCCUPIED]
        .try_into()
        .unwrap();
    st.directional = gpu_fb.raw[feedback::RC_MARKED..=feedback::RC_REFLECTED]
        .try_into()
        .unwrap();
    for (out, base) in [
        (&mut st.mega_work, feedback::MEGA_CELLS),
        (&mut st.mega_traversal, feedback::MEGA_SCREEN_BLOCKED),
        (&mut st.mega_guidance, feedback::MEGA_GUIDED),
        (&mut st.direct_history, feedback::DIRECT_VALID),
        (&mut st.gather_history, feedback::GI_PIXEL_VALID),
        (&mut st.reflection_resampling, feedback::RESAMPLE_REFLECTION),
    ] {
        out.copy_from_slice(&gpu_fb.raw[base..base + 4]);
    }
    st.raster_work = gpu_fb.raw[feedback::AUDIT_SW_TRIS..=feedback::AUDIT_VM_PROGRAMS]
        .try_into()
        .unwrap();
    st.light_work = gpu_fb.raw[feedback::LIGHT_TILES..=feedback::LIGHT_STOCHASTIC]
        .try_into()
        .unwrap();
    st.vsm_pages_requested = gpu_fb.raw[feedback::VSM_REQUESTED];
    st.vsm_cache_hits = gpu_fb.raw[feedback::VSM_CACHE_HITS];
    st.vsm_dirty_updates = gpu_fb.raw[feedback::VSM_DIRTY];
    st.vsm_pool_used = gpu_fb.raw[feedback::VSM_ADMITTED];
    st.mesh_shader_active = gpu_scene.shared.device.supports_mesh_shader;
    st.dag_assets_baked = gpu_scene.world.dag_assets_baked;
    st.dag_cache_hits = gpu_scene.world.dag_cache_hits;
    st.dag_cache_misses = gpu_scene.world.dag_cache_misses;
    st.dag_instances_active = gpu_scene.world.active_dag_instance_count;
    use cluster_args as key;
    let demand = |record: u32| ca[record as usize + 3];
    let peak = |levels: [u32; key::BVH_LEVELS]| levels.map(demand).into_iter().max().unwrap_or(0);
    st.traversal = crate::DagTraversalStats {
        queue_demand: [
            [peak(key::BVH_MAIN), peak(key::BVH_RECOVERY)],
            [key::CAND_PASS1, key::CAND_PASS2].map(demand),
            [ca[key::STAT_HW_DEMAND_P1], ca[key::STAT_HW_DEMAND_P2]],
            [key::SW_TRI_PASS1, key::SW_TRI_PASS2].map(demand),
            [key::HW_BRICK_PASS1, key::HW_BRICK_PASS2].map(demand),
            [key::SW_BRICK_PASS1, key::SW_BRICK_PASS2].map(demand),
        ],
        cell_frustum: ca[cluster_args::STAT_CELL_REJECT],
        deferred: ca[cluster_args::STAT_INSTANCE_DEFER],
        recovered: ca[cluster_args::STAT_INSTANCE_RECOVER],
        simple: ca[cluster_args::STAT_SIMPLE_NODES],
        complex: ca[cluster_args::STAT_COMPLEX_NODES],
        fused_groups: ca[cluster_args::STAT_DOUBLE_GROUPS],
        range_clusters: ca[cluster_args::STAT_RANGE_CLUSTERS],
        overflow: ca[cluster_args::STAT_QUEUE_OVERFLOW],
        requests: ca[cluster_args::STAT_STREAM_REQUESTS],
        shadow_shared: ca[cluster_args::STAT_SHADOW_SHARED],
        cell_hiz: ca[cluster_args::STAT_CELL_HIZ],
        shadow_spill: ca[cluster_args::STAT_SHADOW_SPILL],
        ranges: demand(key::CAND_PASS1).saturating_add(demand(key::CAND_PASS2)),
        shadow_ranges: demand(key::DAG_SHADOW_RANGES),
    };
    st.bvh_nodes_visited = ca[cluster_args::STAT_BVH_NODES_VISITED];
    st.dag_groups_selected = ca[cluster_args::STAT_GROUPS_SELECTED];
    st.tri_clusters_pass1 = ca[cluster_args::STAT_TRI_CLUSTERS_P1];
    st.tri_clusters_hiz_culled = ca[cluster_args::STAT_CLUSTERS_HIZ_CULLED];
    st.tri_clusters_recovered = ca[cluster_args::STAT_CLUSTERS_RECOVERED];
    st.soft_tri_clusters_rendered = ca[cluster_args::STAT_SW_TRI_CLUSTERS];
    st.bvh_nodes_hiz_culled = ca[cluster_args::STAT_BVH_HIZ_CULLED];
    st.gpu_scene_instances = gpu_scene.world.active_instance_count;
    st.lights = [
        gpu_scene.world.light_load[0],
        gpu_scene.world.active_light_count,
        gpu_scene.world.light_load[1],
    ];
    st.static_blocks = gpu_scene.world.static_blocks;
    st.gpu_scene_dirty_patches = gpu_scene.world.dirty_patch_count;
    st.voxel_bricks_rendered = ca[cluster_args::STAT_HW_BRICKS];
    st.soft_bricks_rendered = ca[cluster_args::STAT_SW_BRICKS];
    st.voxel_clusters_visible = ca[cluster_args::STAT_VOXEL_CLUSTERS];
    st.root_early_term_clusters = ca[cluster_args::STAT_ROOT_EARLY_TERM_CLUSTERS];
    st.sw_bricks_early_z_rejected = ca[cluster_args::STAT_SW_BRICK_EARLY_Z_REJ];
    st.sw_bricks_traced_pixels = ca[cluster_args::STAT_SW_BRICK_TRACED_PX];
    st.effective_cluster_tris_main = ca[cluster_args::STAT_MAIN_TRIS];
    st.effective_cluster_tris_shadow = ca[cluster_args::STAT_SHADOW_TRIS];
    st.shadow_near_clusters = ca[cluster_args::STAT_SHADOW_NEAR_CLUSTERS];
    st.shadow_far_clusters = ca[cluster_args::STAT_SHADOW_FAR_CLUSTERS];
    st.shadow_bricks = ca[cluster_args::STAT_SHADOW_BRICKS];
    st.shadow_jobs = gpu_fb.shadow_jobs();
    st.shadow_job_limits = gpu_fb.shadow_job_limits();
    let retried = gpu_fb.raw[feedback::SHADOW_RETRY] != 0;
    if retried && !st.shadow_retried {
        eprintln!(
            "Shadow budget exceeded, retrying with root geometry. Demand {:?}",
            st.shadow_jobs
        );
    }
    st.shadow_retried = retried;
    let final_jobs = [
        cluster_args::SHADOW_NEAR_BRICK,
        cluster_args::SHADOW_FAR_BRICK,
        cluster_args::SHADOW_NEAR_TRI,
        cluster_args::SHADOW_FAR_TRI,
    ]
    .map(|base| ca[base as usize + 3]);
    let dropped = std::array::from_fn(|i| {
        if gpu_fb.raw[feedback::SHADOW_DROPPED] & (1 << (i % 2)) != 0 {
            final_jobs[i]
        } else {
            0
        }
    });
    if dropped != [0; 4] && st.shadow_jobs_dropped == [0; 4] {
        eprintln!("Shadow root cut exceeded capacity, skipped incomplete views {dropped:?}");
    }
    st.shadow_jobs_dropped = dropped;
    st.vis64_deferred_material_active = true;
    st.material_pixels_binned = ca[cluster_args::STAT_SHADED_PIXELS];
    st.material_bin_pixels =
        std::array::from_fn(|i| ca[cluster_args::STAT_MAT_BIN_PIXELS_BASE + i]);
    st.pooled_meshes = gpu_scene.pooled_mesh_count() as u32;
    st.pooled_materials = gpu_scene.pooled_material_count() as u32;
    st.pooled_programs = gpu_scene.pooled_program_count() as u32;
    st.virtual_textures_registered = gpu_scene.world.vt.len() as u32;
    st.rvt_volumes = gpu_scene.world.rvt.volume_count();
    st.rvt_writers = gpu_scene.world.rvt.writers().len() as u32;
    st.rvt_stats = gpu_scene.world.rvt.aggregate_stats();
    st.tess_clusters = ca[cluster_args::STAT_TESS_CLUSTERS];
    st.tess_immediate_tris = ca[cluster_args::STAT_TESS_IMMEDIATE_TRIS];
    st.tess_split_patches = ca[cluster_args::STAT_TESS_SPLIT_PATCHES];
    st.tess_visible_patches = ca[cluster_args::STAT_TESS_VISIBLE_PATCHES];
    st.tess_patch_tris = ca[cluster_args::STAT_TESS_PATCH_TRIS];
    st.tess_occluded_patches = ca[cluster_args::STAT_TESS_OCCLUDED_PATCHES];
    let gs = gpu_scene.world.geom_streaming.stats;
    st.geom_root_pages_resident = gs.root_pages_resident;
    st.geom_root_pages_capacity = gs.root_pages_capacity;
    st.geom_stream_pages_resident = gs.stream_pages_resident;
    st.geom_stream_pages_capacity = gs.stream_pages_capacity;
    st.geom_pages_uploaded_this_frame = gs.pages_uploaded_this_frame;
    st.geom_pages_evicted_this_frame = gs.pages_evicted_this_frame;
    st.geom_total_pages_streamed = gs.total_pages_streamed_in;
    st.geom_total_pages_evicted = gs.total_pages_evicted;
    st.geom_total_pages_retired = gs.total_pages_retired;
    st.geom_feedback_requests = gs.feedback_requests;
    st.geom_prefetched_pages = gs.prefetched_pages;
    st.geom_shadow_requests = gs.shadow_requests;
    st.geom_shadow_installs = gs.shadow_installs;
    st.geom_feedback_probe_failures = gpu_scene.slots.geom_feedback_probe_failures;
    st.geom_active_used_pages = gs.active_used_pages;
    st.geom_io_pending = gs.io_pending;
    st.geom_total_streamable_bytes = gs.total_streamable_bytes;
    st.geom_resident_vram_bytes = gs.resident_vram_bytes;
    st.assembly_instances_active = gpu_scene.world.active_assembly_instance_count;
    st.assembly_parts_shared = gpu_scene.assembly_parts_used();
}
