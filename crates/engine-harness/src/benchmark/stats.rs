mod sim;

use super::queues::FeedbackWindow;
use anyhow::Result;
use engine_runtime::{GpuStreamStats, RenderThreadMetrics};
pub(super) use sim::CpuSimAccum;
use std::{fs::File, io::BufWriter};

fn add_u32<const N: usize>(dst: &mut [u64; N], src: [u32; N]) {
    for (sum, count) in dst.iter_mut().zip(src) {
        *sum += u64::from(count);
    }
}

fn max_u32(dst: &mut [u32], src: &[u32]) {
    debug_assert_eq!(dst.len(), src.len());
    for (peak, &count) in dst.iter_mut().zip(src) {
        *peak = (*peak).max(count);
    }
}

fn traversal_counters(dag: engine_runtime::DagTraversalStats) -> [(&'static str, u32); 14] {
    [
        ("cell_frustum", dag.cell_frustum),
        ("cell_hiz", dag.cell_hiz),
        ("complex", dag.complex),
        ("deferred", dag.deferred),
        ("fused_groups", dag.fused_groups),
        ("overflow", dag.overflow),
        ("range_clusters", dag.range_clusters),
        ("ranges", dag.ranges),
        ("recovered", dag.recovered),
        ("requests", dag.requests),
        ("shadow_ranges", dag.shadow_ranges),
        ("shadow_shared", dag.shadow_shared),
        ("shadow_spill", dag.shadow_spill),
        ("simple", dag.simple),
    ]
}

#[derive(Default)]
pub(super) struct RenderAccum {
    pub(super) feedback: Option<FeedbackWindow>,
    pub(super) last_vsm_pool: u32,
    pub(super) last_tessellation: [u32; 6],
    pub(super) sum_rt: f64,
    pub(super) sum_rhi: f64,
    pub(super) sum_gpu_wait: f64,
    pub(super) clustered_candidates: u64,
    pub(super) indexed_candidates: u64,
    pub(super) indexed_main: u64,
    pub(super) sum_frustum_vis: u64,
    pub(super) sum_hiz_culled: u64,
    pub(super) sum_hiz_recovered: u64,
    pub(super) world_cache: [u64; 16],
    pub(super) specular_reuse: [u64; 4],
    pub(super) direct_history: [u64; 4],
    pub(super) gather_history: [u64; 4],
    pub(super) mega_work: [u64; 4],
    pub(super) mega_traversal: [u64; 4],
    pub(super) mega_guidance: [u64; 4],
    pub(super) directional: [u64; 9],
    pub(super) peak_radiance_pages: [u32; 2],
    pub(super) radiance_pages: [u64; 4],
    pub(super) irradiance: [u64; 15],
    pub(super) probe_directions: [u64; 7],
    pub(super) gi_traversal: [u64; 8],
    pub(super) hit_lighting: [u64; 5],
    pub(super) probe_recovery: [u64; 2],
    pub(super) adaptive_allocation: [u64; 3],
    pub(super) probe_coverage: [u64; 3],
    pub(super) radiance: [u64; 6],
    pub(super) merged: u64,
    pub(super) disoccluded: u64,
    pub(super) light_work: [u64; 4],
    pub(super) sum_vsm_req: u64,
    pub(super) sum_vsm_hits: u64,
    pub(super) sum_vsm_dirty: u64,
    pub(super) sum_bvh_nodes: u64,
    pub(super) sum_dag_groups: u64,
    pub(super) sum_tri_cl_p1: u64,
    pub(super) sum_tri_cl_hiz: u64,
    pub(super) sum_tri_cl_rec: u64,
    pub(super) sum_soft_tri_cl: u64,
    pub(super) sum_bvh_hiz_culled: u64,
    pub(super) sum_instances: u64,
    pub(super) blocks: [u64; 12],
    pub(super) wind: [u64; 3],
    pub(super) ray_dyn_sum: u64,
    pub(super) ray_dyn_peak: u32,
    pub(super) ray_dyn_cap: u32,
    pub(super) ray_dyn_dropped: u64,
    pub(super) light_sum: [u64; 3],
    pub(super) peak_lights: [u32; 3],
    pub(super) peak_traditional: u32,
    pub(super) sum_dirty_patches: u64,
    pub(super) sum_voxel_bricks: u64,
    pub(super) sum_soft_bricks: u64,
    pub(super) sum_voxel_clusters: u64,
    pub(super) sum_root_early_term: u64,
    pub(super) sum_sw_early_z_rej: u64,
    pub(super) sum_sw_traced_px: u64,
    pub(super) sum_eff_tris_main: u64,
    pub(super) sum_eff_tris_shadow: u64,
    pub(super) sum_sh_near_cl: u64,
    pub(super) sum_sh_far_cl: u64,
    pub(super) sum_shadow_bricks: u64,
    traversal: [u64; 14],
    pub(super) dag_peaks: [[u32; 2]; 6],
    pub(super) dag_overflow_frames: u32,
    pub(super) dag_worst_overflow: u32,
    pub(super) shadow_peaks: [u32; 4],
    pub(super) shadow_drops: [u64; 4],
    pub(super) overflow_frames: u32,
    pub(super) shadow_requests: u64,
    pub(super) prefetched: u64,
    pub(super) shadow_installs: u64,
    pub(super) probe_failures: u64,
    pub(super) vt_probe_failures: u64,
    pub(super) peak_bias: f32,
    pub(super) page_peaks: [u32; 8],
    pub(super) page_sums: [u64; 8],
    pub(super) sum_mat_pixels: u64,
    pub(super) raster_work: [u64; 14],
    pub(super) fixed_opaque_frames: u32,
    pub(super) peak_tiles: u32,
    pub(super) peak_ready: u64,
    pub(super) sum_bin_pixels: [u64; engine_render_api::layout::MATERIAL_BIN_COUNT],
}

impl RenderAccum {
    pub(super) fn checked(warmup: &RenderThreadMetrics, frames: u32) -> Result<Self> {
        Ok(Self {
            feedback: Some(FeedbackWindow::new(warmup, frames)?),
            ..Default::default()
        })
    }

    pub(super) fn traversal(&self) -> impl Iterator<Item = (&'static str, u64)> {
        traversal_counters(Default::default())
            .into_iter()
            .map(|(label, _)| label)
            .zip(self.traversal)
    }

    /// Feed the same render result to all consumers. With one outstanding
    /// frame this excludes the final warm-up and includes the reply at flush.
    pub(super) fn record(
        &mut self,
        metrics: &RenderThreadMetrics,
        first_frame: u64,
        index: u32,
        raster_audit: bool,
        memory: &mut Option<crate::memory_report::Report<BufWriter<File>>>,
    ) -> Result<()> {
        let expected = first_frame + u64::from(index);
        anyhow::ensure!(
            metrics.frame_id == expected && metrics.gpu_memory.frame_id == expected,
            "expected render frame {expected}, got {} with memory frame {}",
            metrics.frame_id,
            metrics.gpu_memory.frame_id
        );
        if let Some(report) = memory {
            report.record(metrics)?;
        }
        self.sum_rt += metrics.rt_ms as f64;
        self.sum_rhi += metrics.rhi.last_submit_ms as f64;
        self.sum_gpu_wait += metrics.gpu_wait_ms as f64;
        self.record_scene(&metrics.gpu_stream, raster_audit);
        self.record_feedback(metrics, raster_audit)
    }

    /// Only the feedback packet and cluster arguments come from the retired slot.
    /// A drain submission must never contribute its own RT, TLAS or streaming work.
    pub(super) fn record_feedback(
        &mut self,
        metrics: &RenderThreadMetrics,
        raster_audit: bool,
    ) -> Result<()> {
        if let Some(window) = &mut self.feedback
            && !window.accept(metrics)?
        {
            return Ok(());
        }
        let gs = &metrics.gpu_stream;
        self.record_visibility(gs);
        for (peak, load) in self.dag_peaks.iter_mut().zip(&gs.traversal.queue_demand) {
            max_u32(peak, load);
        }
        self.dag_overflow_frames += u32::from(gs.traversal.overflow != 0);
        self.dag_worst_overflow = self.dag_worst_overflow.max(gs.traversal.overflow);
        max_u32(&mut self.shadow_peaks, &gs.shadow_jobs);
        add_u32(&mut self.shadow_drops, gs.shadow_jobs_dropped);
        self.overflow_frames += u32::from(gs.shadow_retried);
        self.sum_mat_pixels += u64::from(gs.material_pixels_binned);
        if raster_audit {
            add_u32(&mut self.raster_work, gs.raster_work);
        }
        add_u32(&mut self.sum_bin_pixels, gs.material_bin_pixels);
        self.last_vsm_pool = gs.vsm_pool_used;
        self.last_tessellation = [
            gs.tess_clusters,
            gs.tess_immediate_tris,
            gs.tess_split_patches,
            gs.tess_visible_patches,
            gs.tess_patch_tris,
            gs.tess_occluded_patches,
        ];
        Ok(())
    }

    fn record_visibility(&mut self, gs: &GpuStreamStats) {
        self.indexed_main += u64::from(gs.effective_indexed_tris_main);
        self.sum_frustum_vis += gs.frustum_visible as u64;
        self.sum_hiz_culled += gs.hiz_culled_pass1 as u64;
        self.sum_hiz_recovered += gs.hiz_recovered_pass2 as u64;
        add_u32(&mut self.light_work, gs.light_work);
        add_u32(&mut self.world_cache, gs.world_cache);
        max_u32(&mut self.peak_radiance_pages, &gs.radiance_pages[2..]);
        add_u32(&mut self.irradiance, gs.irradiance_field);
        add_u32(&mut self.radiance_pages, gs.radiance_pages);
        add_u32(&mut self.hit_lighting, gs.hit_lighting);
        add_u32(&mut self.gi_traversal, gs.gi_traversal);
        add_u32(&mut self.probe_directions, gs.probe_directions);
        add_u32(&mut self.probe_recovery, gs.probe_recovery);
        add_u32(&mut self.adaptive_allocation, gs.adaptive_allocation);
        add_u32(&mut self.probe_coverage, gs.probe_coverage);
        add_u32(&mut self.directional, gs.directional);
        add_u32(&mut self.mega_work, gs.mega_work);
        add_u32(&mut self.mega_traversal, gs.mega_traversal);
        add_u32(&mut self.mega_guidance, gs.mega_guidance);
        add_u32(&mut self.direct_history, gs.direct_history);
        add_u32(&mut self.gather_history, gs.gather_history);
        add_u32(&mut self.specular_reuse, gs.reflection_resampling);
        self.merged += u64::from(gs.radiance_merged);
        self.disoccluded += u64::from(gs.gi_disoccluded);
        add_u32(&mut self.radiance, gs.radiance);
        self.sum_vsm_req += gs.vsm_pages_requested as u64;
        self.sum_vsm_hits += gs.vsm_cache_hits as u64;
        self.sum_vsm_dirty += gs.vsm_dirty_updates as u64;
        add_u32(
            &mut self.traversal,
            traversal_counters(gs.traversal).map(|(_, value)| value),
        );
        self.sum_bvh_nodes += gs.bvh_nodes_visited as u64;
        self.sum_dag_groups += gs.dag_groups_selected as u64;
        self.sum_tri_cl_p1 += gs.tri_clusters_pass1 as u64;
        self.sum_tri_cl_hiz += gs.tri_clusters_hiz_culled as u64;
        self.sum_tri_cl_rec += gs.tri_clusters_recovered as u64;
        self.sum_soft_tri_cl += gs.soft_tri_clusters_rendered as u64;
        self.sum_bvh_hiz_culled += gs.bvh_nodes_hiz_culled as u64;
        self.sum_voxel_bricks += gs.voxel_bricks_rendered as u64;
        self.sum_soft_bricks += gs.soft_bricks_rendered as u64;
        self.sum_voxel_clusters += gs.voxel_clusters_visible as u64;
        self.sum_root_early_term += gs.root_early_term_clusters as u64;
        self.sum_sw_early_z_rej += gs.sw_bricks_early_z_rejected as u64;
        self.sum_sw_traced_px += gs.sw_bricks_traced_pixels as u64;
        self.sum_eff_tris_main += gs.effective_cluster_tris_main as u64;
        self.sum_eff_tris_shadow += gs.effective_cluster_tris_shadow as u64;
        self.sum_sh_near_cl += gs.shadow_near_clusters as u64;
        self.sum_sh_far_cl += gs.shadow_far_clusters as u64;
        self.sum_shadow_bricks += gs.shadow_bricks as u64;
    }

    fn record_scene(&mut self, gs: &GpuStreamStats, raster_audit: bool) {
        self.clustered_candidates += gs.candidate_triangles.clustered;
        self.indexed_candidates += gs.candidate_triangles.indexed;
        self.sum_instances += u64::from(gs.gpu_scene_instances);
        add_u32(&mut self.light_sum, gs.lights);
        max_u32(&mut self.peak_lights, &gs.lights);
        add_u32(&mut self.wind, gs.ray_wind);
        let [dyn_emitted, dyn_cap, dyn_drop] = gs.ray_dyn_instances;
        self.ray_dyn_sum += u64::from(dyn_emitted);
        self.ray_dyn_peak = self.ray_dyn_peak.max(dyn_emitted);
        self.ray_dyn_cap = self.ray_dyn_cap.max(dyn_cap);
        self.ray_dyn_dropped += u64::from(dyn_drop);
        let b = gs.static_blocks;
        add_u32(
            &mut self.blocks,
            [
                b.pages,
                b.rows,
                b.indexed_rows,
                b.aggregated_pages,
                b.merged_rows_saved,
                b.warmed_pages,
                b.reused_rows,
                b.patched_rows,
                b.switches,
                b.transition_rows,
                b.skipped_transitions,
                b.detail_rows,
            ],
        );
        self.peak_traditional = self.peak_traditional.max(
            gs.gpu_scene_instances
                .saturating_sub(gs.dag_instances_active),
        );
        self.sum_dirty_patches += gs.gpu_scene_dirty_patches as u64;
        if raster_audit {
            self.fixed_opaque_frames += u32::from(gs.fixed_opaque_surfaces);
        }
        self.shadow_requests += u64::from(gs.geom_shadow_requests);
        self.prefetched += u64::from(gs.geom_prefetched_pages);
        self.shadow_installs += u64::from(gs.geom_shadow_installs);
        self.probe_failures += u64::from(gs.geom_feedback_probe_failures);
        self.peak_tiles = self.peak_tiles.max(gs.svt_io.pending);
        self.peak_ready = self.peak_ready.max(gs.svt_io.ready_bytes);
        self.vt_probe_failures += u64::from(gs.svt_feedback_probe_failures);
        self.peak_bias = self.peak_bias.max(gs.svt_residency_mip_bias);
        let demand = [
            gs.geom_feedback_requests,
            gs.geom_pages_uploaded_this_frame,
            gs.geom_io_pending,
            gs.svt_feedback_requests,
            gs.svt_tiles_uploaded_this_frame,
            gs.svt_tiles_resident,
            gs.svt_cache_misses,
            gs.svt_tiles_evicted,
        ];
        add_u32(&mut self.page_sums, demand);
        max_u32(&mut self.page_peaks, &demand);
    }
}
