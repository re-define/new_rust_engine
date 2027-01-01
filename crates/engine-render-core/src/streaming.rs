//! Unified GPU Transfer Staging Ring & Streaming/Geometry Telemetry Snapshot (`streaming.rs`).
//!
//! Real Streaming Virtual Texture (SVT) compressed `BC7_SRGB`/`BC5_UNORM`/`BC7_UNORM` physical
//! tile pools & mip-pyramid page tables live exclusively in `VirtualTextureSystem` (`virtual_texture.rs`).
//! This module owns the shared 64 MiB `StagingRingBuffer` used by Dedicated Async Transfer Queue DMAs
//! (GPUScene tables, dynamic skin matrices, direct textures, and SVT tile updates) and the per-frame
//! `GpuStreamStats` telemetry report.

use anyhow::Result;
use engine_rhi_vulkan::{StagingRingBuffer, VulkanDevice};
use std::sync::Arc;

/// Retired GPU counters. Instance counts include assembly parts. Range counts
/// include retests. Shadow spills force a root retry outside the shared queues.
#[derive(Clone, Copy, Debug, Default)]
pub struct DagTraversalStats {
    pub cell_frustum: u32,
    pub deferred: u32,
    pub recovered: u32,
    pub simple: u32,
    pub complex: u32,
    pub fused_groups: u32,
    pub range_clusters: u32,
    pub overflow: u32,
    pub requests: u32,
    pub shadow_shared: u32,
    pub cell_hiz: u32,
    pub shadow_spill: u32,
    pub ranges: u32,
    pub shadow_ranges: u32,
    /// Requested queue slots before capacity clipping. Rows are BFS level maximum,
    /// ranges, hardware/software triangle clusters and hardware/software brick jobs.
    /// Columns separate the main view and the current-depth recovery pass.
    pub queue_demand: [[u32; 2]; 6],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StaticBlockStats {
    pub fallback_pages: u32,
    /// Temporary HLOD overlap. Capture waits for this transition to complete.
    pub transition_rows: u32,
    /// Distance-dependent detail rows can stay present at a stationary view.
    pub detail_rows: u32,
    pub skipped_transitions: u32,
    pub pages: u32,
    pub rows: u32,
    pub aggregated_pages: u32,
    pub merged_rows_saved: u32,
    pub warmed_pages: u32,
    pub switches: u32,
    pub indexed_rows: u32,
    pub reused_rows: u32,
    pub patched_rows: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TriangleCandidates {
    pub clustered: u64,
    pub indexed: u64,
}
impl TriangleCandidates {
    pub fn total(self) -> u64 {
        self.clustered + self.indexed
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GpuStreamStats {
    /// Current GPU Scene after HLOD, before visible-set and cluster selection.
    pub candidate_triangles: TriangleCandidates,
    /// Retired feedback for traditional main-view draws, including Hi-Z recovery.
    pub effective_indexed_tris_main: u32,
    pub static_blocks: StaticBlockStats,
    /// Unique deformed plant poses, their triangle count, and matched placements.
    pub ray_wind: [u32; 3],
    /// `[emitted_dyn, capacity, dropped_dyn]` in `PersistentRayPool`.
    pub ray_dyn_instances: [u32; 3],
    /// Every surface in this frame's hardware TLAS is opaque and uses a fixed program.
    pub fixed_opaque_surfaces: bool,
    /// Resident, selected and rejected by the visible-light budget.
    pub lights: [u32; 3],
    /// Source of GPU feedback counters. CPU pool occupancy is current.
    pub feedback_frame_id: Option<u64>,
    /// Real compressed BC7/BC5 Streaming Virtual Texture (SVT) telemetry from `VirtualTextureSystem`
    pub svt_io: crate::virtual_texture::TileIoStats,
    pub svt_tiles_resident: u32,
    pub svt_tiles_capacity: u32,
    pub svt_tiles_uploaded_this_frame: u32,
    pub svt_cache_hits: u64,
    /// Unique GPU feedback keys without a matching physical tile on this tick.
    pub svt_cache_misses: u32,
    pub svt_tiles_evicted: u32,
    pub svt_feedback_requests: u32,
    pub svt_feedback_probe_failures: u32,
    pub svt_residency_mip_bias: f32,
    /// GPU Two-Pass Hi-Z Occlusion & Virtual Shadow Map (VSM) clipmap streaming telemetry
    pub frustum_visible: u32,
    pub hiz_culled_pass1: u32,
    pub hiz_recovered_pass2: u32,
    /// Main probes, adaptive probes, reused bounces, cache offers, winners, reflection hits.
    pub radiance: [u32; 6],
    /// Additional compatible observations incorporated in this publication.
    pub radiance_merged: u32,
    /// Screen probes whose receiver footprint has insufficient pixel history.
    pub gi_disoccluded: u32,
    /// Screen-first hits, primary hardware queries, resumed queries, hits
    /// reusing a screen texel, diffuse bounces, hardware bounces, and the
    /// separate World Cache screen-hit and hardware path segment counts.
    pub gi_traversal: [u32; 8],
    /// Diffuse secondary hits inside the light grid, candidate visits, receivers
    /// with a sampled tail, shadowed proposals and selected visibility tests.
    pub hit_lighting: [u32; 5],
    /// Surface cache hash queries, insert work and final gather source counts.
    /// Field order follows feedback::WC_QUERIES through feedback::GI_RAYS.
    pub world_cache: [u32; 16],
    /// Cells with a valid receiver, selected visible and suppressed samples, merged rays.
    pub mega_guidance: [u32; 4],
    /// Valid cells, shadow queries, unsupported and supported full-rate receivers.
    pub mega_work: [u32; 4],
    /// Screen blockers, completed visible segments, hardware queries, contact-only queries.
    pub mega_traversal: [u32; 4],
    /// Fresh, reprojected, bicubic and history-only direct receivers.
    pub direct_history: [u32; 4],
    /// Fresh, reprojected, fast-updating and age-limited final gather receivers.
    pub gather_history: [u32; 4],
    /// Fresh, temporal, spatial and reused specular proposals.
    pub reflection_resampling: [u32; 4],
    /// Directional clipmap demand, work and source counters in feedback order.
    pub directional: [u32; 9],
    /// Base and refined world rays, allocation misses and live pages.
    pub radiance_pages: [u32; 4],
    /// Independent field demand, sources, page and occlusion counters.
    /// Ordered from feedback::FIELD_MARKED through FIELD_MISSING.
    pub irradiance_field: [u32; 15],
    /// Overlapping candidates, budget rejections, and tiles with two extra seeds.
    pub adaptive_allocation: [u32; 3],
    /// Marked seeds, diffuse receivers and those without interpolation support.
    pub probe_coverage: [u32; 3],
    /// Unsupported receivers recovered by current world data or pixel history.
    pub probe_recovery: [u32; 2],
    /// Split cells, history and far-guided cells, sampled quarter-cells, moving and measured bins.
    /// Last count is the intersection of history and far-guided cells.
    pub probe_directions: [u32; 7],
    /// Tile-center samples, candidate sum, filtered tiles, stochastic tiles.
    pub light_work: [u32; 4],
    pub vsm_pages_requested: u32,
    pub vsm_cache_hits: u32,
    pub vsm_dirty_updates: u32,
    pub vsm_pool_used: u32,
    /// Nanite-Grade Unified Cluster DAG + 8-Way BVH + `VK_EXT_mesh_shader` + Sparse `4×4×4` Voxel Brick telemetry
    pub mesh_shader_active: bool,
    pub dag_assets_baked: u32,
    pub dag_cache_hits: u32,
    pub dag_cache_misses: u32,
    pub dag_instances_active: u32,
    pub bvh_nodes_visited: u32,
    pub traversal: DagTraversalStats,
    pub dag_groups_selected: u32,
    pub tri_clusters_pass1: u32,
    pub tri_clusters_hiz_culled: u32,
    pub tri_clusters_recovered: u32,
    pub soft_tri_clusters_rendered: u32,
    /// SW loop samples, HW coverage and material graph work in feedback order.
    pub raster_work: [u32; 14],
    pub bvh_nodes_hiz_culled: u32,
    pub gpu_scene_instances: u32,
    pub gpu_scene_dirty_patches: u32,
    pub voxel_bricks_rendered: u32,
    pub soft_bricks_rendered: u32,
    /// Voxel bricks for both the VSM and horizon draws.
    pub shadow_bricks: u32,
    /// Raw GPU workgroup demand and rejected jobs, [VSM bricks, far bricks, VSM triangles, far triangles].
    pub shadow_jobs: [u32; 4],
    /// Brick and triangle caps that actually applied to the retired frame.
    pub shadow_job_limits: [u32; 2],
    pub shadow_jobs_dropped: [u32; 4],
    pub shadow_retried: bool,
    pub voxel_clusters_visible: u32,
    pub root_early_term_clusters: u32,
    pub sw_bricks_early_z_rejected: u32,
    pub sw_bricks_traced_pixels: u32,
    pub effective_cluster_tris_main: u32,
    pub effective_cluster_tris_shadow: u32,
    pub shadow_near_clusters: u32,
    pub shadow_far_clusters: u32,
    /// Decoupled Visibility Buffer + Per-Pixel Material Shading Binning telemetry
    pub vis64_deferred_material_active: bool,
    pub material_pixels_binned: u32,
    pub material_bin_pixels: [u32; crate::layout::MATERIAL_BIN_COUNT],
    pub pooled_meshes: u32,
    pub pooled_materials: u32,
    pub pooled_programs: u32,
    pub virtual_textures_registered: u32,
    /// Real P2 Cluster-Page-Level On-Demand Virtual Geometry Streaming telemetry (`GeometryStreamingSystem`)
    pub geom_root_pages_resident: u32,
    pub geom_root_pages_capacity: u32,
    pub geom_stream_pages_resident: u32,
    pub geom_stream_pages_capacity: u32,
    pub geom_pages_uploaded_this_frame: u32,
    pub geom_total_pages_streamed: u64,
    pub geom_total_pages_evicted: u64,
    pub geom_total_pages_retired: u64,
    pub geom_feedback_requests: u32,
    pub geom_prefetched_pages: u32,
    pub geom_shadow_requests: u32,
    pub geom_shadow_installs: u32,
    pub geom_feedback_probe_failures: u32,
    pub geom_active_used_pages: u32,
    pub geom_io_pending: u32,
    pub geom_total_streamable_bytes: u64,
    pub geom_resident_vram_bytes: u64,
    /// GPU-Native Zero-Flattening Nanite Assemblies telemetry (`AssemblyTransforms` SSBO)
    pub assembly_instances_active: u32,
    pub assembly_parts_shared: u32,
    /// Systematic Runtime Virtual Texture (RVT) telemetry (`RvtGpuRuntime`)
    pub rvt_volumes: u32,
    pub rvt_writers: u32,
    pub rvt_stats: crate::virtual_texture::RvtStats,
    /// UE6-modeled Nanite Tessellation telemetry (Immediate Dice + 6-level recursive PatchSplit + PatchRasterize)
    pub tess_clusters: u32,
    pub tess_immediate_tris: u32,
    pub tess_split_patches: u32,
    pub tess_visible_patches: u32,
    pub tess_patch_tris: u32,
    pub tess_occluded_patches: u32,
}

impl GpuStreamStats {
    /// Total allocated `.ndag` v13 geometry pool bytes (Root 64 KiB + Streaming 128 KiB pages).
    pub fn geom_pool_bytes(&self) -> u64 {
        u64::from(self.geom_root_pages_capacity) * engine_assets::ROOT_PAGE_BYTES as u64
            + u64::from(self.geom_stream_pages_capacity)
                * engine_assets::STREAMING_PAGE_BYTES as u64
    }
}

/// Render-thread owner of the 64 MiB DMA `StagingRingBuffer` and unified GPU streaming stats.
pub struct GpuTransferStaging {
    pub staging: StagingRingBuffer,
    pub stats: GpuStreamStats,
}

impl GpuTransferStaging {
    pub fn new(device: Arc<VulkanDevice>) -> Result<Self> {
        let staging = StagingRingBuffer::new(device, 64 * 1024 * 1024)?;
        Ok(Self {
            staging,
            stats: GpuStreamStats::default(),
        })
    }

    /// Reclaim completed DMA allocations from the graphics timeline before staging new frame copies.
    pub fn reclaim(&mut self, completed_timeline: u64) {
        self.staging.reclaim(completed_timeline);
    }
}
