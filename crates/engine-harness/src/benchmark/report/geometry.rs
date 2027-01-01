use super::super::stats::{CpuSimAccum, RenderAccum};
use super::{SummaryParams, per_frame, ratio_pct};
use crate::mib;

pub(super) fn print_geometry(
    last_stream: &engine_runtime::GpuStreamStats,
    r: &RenderAccum,
    params: &SummaryParams,
    n: f64,
) {
    print_culling_and_dag(last_stream, r, params.warmup_s, n);
    print_scene_and_bins(last_stream, r, params.size, n);
}

fn print_culling_and_dag(
    last_stream: &engine_runtime::GpuStreamStats,
    r: &RenderAccum,
    warmup_s: f32,
    n: f64,
) {
    let net_hiz_culled = r.sum_hiz_culled.saturating_sub(r.sum_hiz_recovered);
    let hiz_cull_pct = ratio_pct(net_hiz_culled, r.sum_frustum_vis);
    println!(
        "GPU candidates  : {:.3}M tris/f after HLOD (NDAG {:.3}M + indexed {:.3}M)",
        (r.clustered_candidates + r.indexed_candidates) as f64 / n / 1e6,
        r.clustered_candidates as f64 / n / 1e6,
        r.indexed_candidates as f64 / n / 1e6
    );
    println!(
        "Main submitted  : {:.3}M tris/f (NDAG {:.3}M + indexed {:.3}M), voxel bricks counted separately",
        (r.sum_eff_tris_main + r.indexed_main) as f64 / n / 1e6,
        r.sum_eff_tris_main as f64 / n / 1e6,
        r.indexed_main as f64 / n / 1e6
    );
    println!(
        "Two-Pass Hi-Z   : FrustumVis {:.0}/f | Pass1 Culled {:.0}/f | Pass2 Recovered {:.0}/f | Net Occluded {:.1}%",
        r.sum_frustum_vis as f64 / n,
        r.sum_hiz_culled as f64 / n,
        r.sum_hiz_recovered as f64 / n,
        hiz_cull_pct
    );
    let cl_net_hiz = r.sum_tri_cl_hiz.saturating_sub(r.sum_tri_cl_rec);
    let cl_hiz_pct = ratio_pct(cl_net_hiz, r.sum_tri_cl_p1 + r.sum_tri_cl_hiz);
    println!(
        "Nanite DAG+BVH8 : VK_EXT_mesh_shader={} | DAG Assets {} (NDAG Cache: {} hits / {} misses, warmup {:.2}s) | {} insts | BVH8 Nodes {:.0}/f (Hi-Z Culled {:.0}/f) | DAG Groups {:.0}/f",
        if last_stream.mesh_shader_active {
            "ACTIVE"
        } else {
            "FALLBACK"
        },
        last_stream.dag_assets_baked,
        last_stream.dag_cache_hits,
        last_stream.dag_cache_misses,
        warmup_s,
        last_stream.dag_instances_active,
        r.sum_bvh_nodes as f64 / n,
        r.sum_bvh_hiz_culled as f64 / n,
        r.sum_dag_groups as f64 / n,
    );
    let sw_early_z_pct = ratio_pct(
        r.sum_sw_early_z_rej,
        r.sum_sw_early_z_rej + r.sum_sw_traced_px,
    );
    println!(
        "Meshlet+Bricks  : TriMeshlets {:.0}/f (SW MicroTri {:.0}/f, Hi-Z Culled {:.0}/f, Rec {:.0}/f, Net {:.1}%) | VoxelClusters {:.0}/f (O(1) RootEarlyTerm {:.0}/f) -> 4x4x4 Bricks HW {:.0} + SW {:.0}/f (Depth-Bucket Early-Z {:.1}%)",
        (r.sum_tri_cl_p1 + r.sum_tri_cl_rec) as f64 / n,
        r.sum_soft_tri_cl as f64 / n,
        r.sum_tri_cl_hiz as f64 / n,
        r.sum_tri_cl_rec as f64 / n,
        cl_hiz_pct,
        r.sum_voxel_clusters as f64 / n,
        r.sum_root_early_term as f64 / n,
        r.sum_voxel_bricks as f64 / n,
        r.sum_soft_bricks as f64 / n,
        sw_early_z_pct,
    );
}

fn print_scene_and_bins(
    last_stream: &engine_runtime::GpuStreamStats,
    r: &RenderAccum,
    [width, height]: [u32; 2],
    n: f64,
) {
    let [resident, selected, rejected] = per_frame(r.light_sum, n);
    println!(
        "Light selection   resident {resident:.1}/f, submitted {selected:.1}/f, over budget {rejected:.1}/f | peaks {:?}",
        r.peak_lights
    );
    let [
        pages,
        rows,
        indexed,
        aggregates,
        saved,
        warm,
        reused,
        patches,
        _,
        transition,
        _,
        detail,
    ] = per_frame(r.blocks, n);
    let [poses, triangles, plants] = per_frame(r.wind, n);
    println!(
        "Ray wind        : {poses:.2} poses/f | {triangles:.0} triangles/f | {plants:.1} placements/f"
    );
    println!(
        "Ray TLAS dyn    : {:.0}/f (peak {} / cap {}) | dropped {}",
        r.ray_dyn_sum as f64 / n,
        r.ray_dyn_peak,
        r.ray_dyn_cap,
        r.ray_dyn_dropped,
    );
    println!(
        "Static blocks   : {pages:.1} pages/f | {rows:.0} rows/f (indexed {indexed:.0}, detail {detail:.1}) | HLOD {aggregates:.1}/f saved {saved:.0} rows/f | warm {warm:.1}/f | reused {reused:.0}/f patched {patches:.1}/f | {} switches | crossfade {transition:.1} extra rows/f, {} skipped frames",
        r.blocks[8], r.blocks[10]
    );
    println!(
        "GPUScene+SVT    : DirtyPatches {:.0}/f of {:.0} live instances/f | peak traditional {} | SVT MipBias {:.2}",
        r.sum_dirty_patches as f64 / n,
        r.sum_instances as f64 / n,
        r.peak_traditional,
        last_stream.svt_residency_mip_bias,
    );
    println!(
        "DAG Tris Drawn  : Main {:.2}M tris/f | Shadow {:.2}M tris/f (VSM {:.0} + Far {:.0} meshlets + {:.0} Voxel Bricks/f)",
        (r.sum_eff_tris_main as f64 / n) / 1e6,
        (r.sum_eff_tris_shadow as f64 / n) / 1e6,
        r.sum_sh_near_cl as f64 / n,
        r.sum_sh_far_cl as f64 / n,
        r.sum_shadow_bricks as f64 / n,
    );
    let total_scr_px = (width as f64) * (height as f64);
    let shaded_pct = (r.sum_mat_pixels as f64 / n) * 100.0 / total_scr_px.max(1.0);
    println!(
        "Vis64+PixelBins : Per-Pixel Shading Bins={} | Shaded {:.0} px/f ({:.1}% screen, 100% SIMD) [PBR {:.0}k | Toon {:.0}k | Fol {:.0}k | Wat {:.0}k | Em {:.0}k | Ter {:.0}k | PBR extended {:.0}k] | Meshes {} | Materials {} | VT {}",
        if last_stream.vis64_deferred_material_active {
            "ACTIVE"
        } else {
            "OFF"
        },
        r.sum_mat_pixels as f64 / n,
        shaded_pct,
        (r.sum_bin_pixels[0] as f64 / n) / 1e3,
        (r.sum_bin_pixels[1] as f64 / n) / 1e3,
        (r.sum_bin_pixels[2] as f64 / n) / 1e3,
        (r.sum_bin_pixels[3] as f64 / n) / 1e3,
        (r.sum_bin_pixels[4] as f64 / n) / 1e3,
        (r.sum_bin_pixels[5] as f64 / n) / 1e3,
        (r.sum_bin_pixels[engine_render_api::layout::MATERIAL_PBR_EXTENDED] as f64 / n) / 1e3,
        last_stream.pooled_meshes,
        last_stream.pooled_materials,
        last_stream.virtual_textures_registered,
    );
}

pub(super) fn print_residency(
    last: &engine_runtime::RenderThreadMetrics,
    r: &RenderAccum,
    cpu: &CpuSimAccum,
    n: f64,
) {
    let last_stream = &last.gpu_stream;
    let last_skel_foliage = last.skeletal_foliage_entities;
    let vsm_hit_pct = ratio_pct(r.sum_vsm_hits, r.sum_vsm_req);
    println!(
        "VSM Clipmaps    : Req {:.1}/f | Cache Hit {:.1}% | Dirty Updates {:.1}/f | Physical Pool {}/256",
        r.sum_vsm_req as f64 / n,
        vsm_hit_pct,
        r.sum_vsm_dirty as f64 / n,
        r.last_vsm_pool
    );
    println!(
        "Nanite Skinning : 12-Bone Hierarchical Dual-Frame Foliage {} instances | GPU Zero-Flatten Assemblies {} insts ({} shared part slots)",
        last_skel_foliage, last_stream.assembly_instances_active, last_stream.assembly_parts_shared,
    );
    println!(
        "Page activity   [NDAG requests, uploads, pending, VT requests, uploads, resident, misses, evictions] mean={:.2?} peak={:?} peakMipBias={:.3}",
        per_frame(r.page_sums, n),
        r.page_peaks,
        r.peak_bias,
    );
    let pool_bytes = last_stream.geom_pool_bytes();
    println!(
        "GPU Streaming   : BC7/BC5 SVT Tiles {}/{} (hits {}, mipBias {:.2}) | NDAG v13 GeomPages Root {}/{} + Stream {}/{} (active {}, streamed {}, retired {}, evicted {}, ioPend {}, VRAM slots {:.1}/{:.1} MiB, stream payload {:.1} MiB)",
        last_stream.svt_tiles_resident,
        last_stream.svt_tiles_capacity,
        last_stream.svt_cache_hits,
        last_stream.svt_residency_mip_bias,
        last_stream.geom_root_pages_resident,
        last_stream.geom_root_pages_capacity,
        last_stream.geom_stream_pages_resident,
        last_stream.geom_stream_pages_capacity,
        last_stream.geom_active_used_pages,
        last_stream.geom_total_pages_streamed,
        last_stream.geom_total_pages_retired,
        last_stream.geom_total_pages_evicted,
        last_stream.geom_io_pending,
        mib(last_stream.geom_resident_vram_bytes),
        mib(pool_bytes),
        mib(last_stream.geom_total_streamable_bytes),
    );
    println!(
        "RVT Physical    : Volumes {} | Writers {} | Resident {}/{} tiles | Baked {}/f | Dirty {} | Evicted {} | Invalidations {}",
        last_stream.rvt_volumes,
        last_stream.rvt_writers,
        last_stream.rvt_stats.pages_resident,
        last_stream.rvt_stats.physical_capacity,
        last_stream.rvt_stats.pages_baked_this_frame,
        last_stream.rvt_stats.pages_dirty_pending,
        last_stream.rvt_stats.pages_evicted_this_frame,
        last_stream.rvt_stats.dirty_invalidations_total,
    );
    let [clusters, immediate, split, visible, triangles, occluded] = r.last_tessellation;
    println!(
        "Nanite Tess     : Clusters {clusters} | Imm Tris {immediate} | Split Patches {split} | Vis Patches {visible} | Patch Tris {triangles} | HZB Occluded {occluded}"
    );
    println!(
        "Streaming/Sim   : Migrations {} | Chunks Loaded {} / Unloaded {} | Physics Contacts {}",
        cpu.stream.sum_migrations,
        cpu.stream.sum_chunks_loaded,
        cpu.stream.sum_chunks_unloaded,
        cpu.sum_contacts
    );
}

pub(super) fn print_higen(
    engine: &engine_runtime::EngineRuntime,
    last_stream: &engine_runtime::GpuStreamStats,
) {
    let hg = engine.higen_stats();
    println!(
        "HiGen / FastGeo : enabled={} resident_cells={} generated={} cleaned={} placements={} | FastGeo pages={} instances={} colliders={} | Material VM pooled_programs={}",
        hg.enabled,
        hg.resident_cells,
        hg.total_generated_cells,
        hg.total_cleaned_cells,
        hg.total_placements_generated,
        engine.world.fast_geo_page_count(),
        engine.world.fast_geo_instance_count(),
        engine.world.fast_geo_collider_count(),
        last_stream.pooled_programs,
    );
}
