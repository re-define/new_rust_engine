use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// Inject `OpCapability MeshShadingEXT`, `OpExtension "SPV_EXT_mesh_shader"`, and
/// `OpDecorate %inVar PerPrimitiveEXT` on fragment shader input variables whose `Location`
/// matches `locations` (required when pairing Slang fragment shaders with `out primitives` mesh shaders).
fn inject_per_primitive_ext(bytes: &[u8], locations: &[u32]) -> Result<Vec<u8>, String> {
    if locations.is_empty() {
        return Ok(bytes.to_vec());
    }
    if bytes.len() < 20 || !bytes.len().is_multiple_of(4) {
        return Err("invalid SPIR-V byte length".into());
    }
    let words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    if words[0] != 0x0723_0203 {
        return Err("invalid SPIR-V magic".into());
    }
    const OP_CAPABILITY: u16 = 17;
    const OP_EXTENSION: u16 = 10;
    const OP_EXT_INST_IMPORT: u16 = 11;
    const OP_MEMORY_MODEL: u16 = 14;
    const OP_DECORATE: u16 = 71;
    const OP_VARIABLE: u16 = 59;
    const CAP_MESH_SHADING_EXT: u32 = 5283;
    const DEC_LOCATION: u32 = 30;
    const DEC_PER_PRIMITIVE_EXT: u32 = 5271;
    const STORAGE_INPUT: u32 = 1;

    let mut has_cap = false;
    let mut has_ext = false;
    let mut input_vars = HashSet::new();
    let mut var_location = HashMap::<u32, u32>::new();
    let mut already_per_prim = HashSet::new();

    let mut i = 5usize;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        if wc == 0 || i + wc > words.len() {
            return Err("corrupt SPIR-V stream".into());
        }
        let args = &words[i + 1..i + wc];
        match op {
            OP_CAPABILITY if args.first() == Some(&CAP_MESH_SHADING_EXT) => has_cap = true,
            OP_EXTENSION => {
                let mut raw = Vec::new();
                'ext: for &w in args {
                    for b in w.to_le_bytes() {
                        if b == 0 {
                            break 'ext;
                        }
                        raw.push(b);
                    }
                }
                if raw == b"SPV_EXT_mesh_shader" {
                    has_ext = true;
                }
            }
            OP_VARIABLE if args.len() >= 3 && args[2] == STORAGE_INPUT => {
                input_vars.insert(args[1]);
            }
            OP_DECORATE if args.len() >= 3 && args[1] == DEC_LOCATION => {
                var_location.insert(args[0], args[2]);
            }
            OP_DECORATE if args.len() >= 2 && args[1] == DEC_PER_PRIMITIVE_EXT => {
                already_per_prim.insert(args[0]);
            }
            _ => {}
        }
        i += wc;
    }

    let mut targets: Vec<u32> = input_vars
        .into_iter()
        .filter(|id| {
            var_location
                .get(id)
                .is_some_and(|loc| locations.contains(loc))
                && !already_per_prim.contains(id)
        })
        .collect();
    targets.sort_unstable();
    if targets.is_empty() {
        return Ok(bytes.to_vec());
    }

    let mut out = Vec::with_capacity(words.len() + 16 + targets.len() * 3);
    out.extend_from_slice(&words[..5]);
    let mut cap_emitted = has_cap;
    let mut ext_emitted = has_ext;
    let mut dec_emitted = false;
    let emit_ext = |dst: &mut Vec<u32>| {
        let name = b"SPV_EXT_mesh_shader\0";
        let word_len = name.len().div_ceil(4);
        dst.push((((1 + word_len) as u32) << 16) | u32::from(OP_EXTENSION));
        for chunk in name.chunks(4) {
            let mut buf = [0u8; 4];
            buf[..chunk.len()].copy_from_slice(chunk);
            dst.push(u32::from_le_bytes(buf));
        }
    };

    i = 5;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        if !cap_emitted && op != OP_CAPABILITY {
            out.push((2u32 << 16) | u32::from(OP_CAPABILITY));
            out.push(CAP_MESH_SHADING_EXT);
            cap_emitted = true;
        }
        if !ext_emitted && matches!(op, OP_EXT_INST_IMPORT | OP_MEMORY_MODEL) {
            emit_ext(&mut out);
            ext_emitted = true;
        }
        if !dec_emitted && op == OP_DECORATE {
            for &id in &targets {
                out.push((3u32 << 16) | u32::from(OP_DECORATE));
                out.push(id);
                out.push(DEC_PER_PRIMITIVE_EXT);
            }
            dec_emitted = true;
        }
        out.extend_from_slice(&words[i..i + wc]);
        i += wc;
    }
    if !dec_emitted {
        return Err("SPIR-V missing OpDecorate section for PerPrimitiveEXT".into());
    }
    let mut patched = Vec::with_capacity(out.len() * 4);
    for w in out {
        patched.extend_from_slice(&w.to_le_bytes());
    }
    Ok(patched)
}

#[path = "src/layout.rs"]
mod layout;

type Target<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str, &'a [u32]);

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shader_dir = manifest_dir.join("../../shaders");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed={}", shader_dir.display());
    println!("cargo:rerun-if-changed=build.rs");

    let compiler = env::var_os("SLANGC").unwrap_or_else(|| "slangc".into());
    println!("cargo:rerun-if-changed=src/layout.rs");
    println!("cargo:rerun-if-env-changed=SLANGC");
    let constants = [
        ("VIS_DIRECT_PRIM_BITS", layout::VIS_DIRECT_PRIM_BITS),
        ("VIS_INDEXED_PRIM_BITS", layout::VIS_INDEXED_PRIM_BITS),
        ("LG_FAR_METRES", layout::LIGHT_GRID_FAR_METRES),
        ("LG_DIM_X", layout::LIGHT_GRID[0]),
        ("LG_DIM_Y", layout::LIGHT_GRID[1]),
        ("LG_DIM_Z", layout::LIGHT_GRID[2]),
        ("LG_STRIDE", layout::LIGHT_CELL_WORDS),
        ("LG_INDEX_BITS", layout::LIGHT_INDEX_BITS),
        ("LG_MAX_LIGHTS", layout::MAX_LIGHTS),
        ("LG_GLOBAL_WORDS", layout::GLOBAL_LIGHT_WORDS),
        ("VF_W", layout::FOG_TILE[0]),
        ("VF_H", layout::FOG_TILE[1]),
        ("VF_SIDE", layout::FOG_ATLAS_SIDE),
        ("VSM_LEVELS", layout::VSM_PAGE_WIDTHS.len() as u32),
        ("FAR_RECEIVER_SIDE", layout::FAR_RECEIVER_SIDE),
        ("MATERIAL_BIN_COUNT", layout::MATERIAL_BIN_COUNT as u32),
        ("GEOM_ROOT_BANK_PAGES", layout::GEOM_ROOT_BANK_PAGES),
        ("GEOM_MAX_STREAM_PAGES", layout::GEOM_MAX_STREAM_PAGES),
        ("DAG_CELL_WIDTH", layout::DAG_CELL_WIDTH),
        ("DAG_ROW_GROUPS", layout::DAG_ROW_GROUPS),
        ("DAG_TRI_LIMIT", layout::DAG_TRI_LIMIT),
        ("DAG_BRICK_LIMIT", layout::DAG_BRICK_LIMIT),
        ("DAG_FANOUT", layout::DAG_FANOUT),
        ("DAG_RANGE_WIDTH", layout::DAG_RANGE_WIDTH),
        ("DAG_BRICK_JOINT_SHIFT", layout::DAG_BRICK_JOINT_SHIFT),
        ("FAR_SHADOW_RES", layout::FAR_SHADOW_RES),
    ];
    let header: String = constants
        .into_iter()
        .chain(layout::cluster_args::SLANG.iter().copied())
        .chain(layout::feedback::SLANG.iter().copied())
        .chain(layout::culling::SLANG.iter().copied())
        .chain(layout::draw_flags::SLANG.iter().copied())
        .map(|(name, value)| format!("static const uint {name} = {value}u;\n"))
        .collect();
    fs::write(out_dir.join("engine_layout.slang"), header).expect("write shared GPU layout");
    #[rustfmt::skip]
    let targets: &[Target<'_>] = &[
        ("GEOMETRY_VIS_VERT", "geometry_vis.slang", "vs_main", "vertex", "geometry_vis.vert.spv", &[]),
        ("GEOMETRY_VIS_FRAG", "geometry_vis.slang", "fs_main", "fragment", "geometry_vis.frag.spv", &[]),
        ("GPU_SCENE_SCATTER_COMP", "gpu_scene_scatter.slang", "cs_main", "compute", "gpu_scene_scatter.comp.spv", &[]),
        ("CLUSTER_INSTANCES_COMP", "cluster_instances.slang", "cs_main", "compute", "cluster_instances.comp.spv", &[]),
        ("CLUSTER_BVH_COMP", "cluster_bvh.slang", "cs_main", "compute", "cluster_bvh.comp.spv", &[]),
        ("CLUSTER_OCCLUSION_COMP", "cluster_occlusion.slang", "cs_main", "compute", "cluster_occlusion.comp.spv", &[]),
        ("CLUSTER_MESH_MESH", "cluster_mesh.slang", "ms_main", "mesh", "cluster_mesh.mesh.spv", &[]),
        ("CLUSTER_SOFT_RAST_COMP", "cluster_soft_rast.slang", "cs_main", "compute", "cluster_soft_rast.comp.spv", &[]),
        ("VIS_TRI_FRAG", "vis_tri_frag.slang", "fs_main", "fragment", "vis_tri.frag.spv", &[1]),
        ("BRICK_MESH_MESH", "brick_mesh.slang", "ms_main", "mesh", "brick_mesh.mesh.spv", &[]),
        ("BRICK_FRAG_FRAG", "brick_frag.slang", "fs_main", "fragment", "brick_frag.frag.spv", &[0, 1, 2, 3, 4, 5, 6, 7]),
        ("BRICK_DEPTH_PREFIX_COMP", "brick_depth_prefix.slang", "cs_main", "compute", "brick_depth_prefix.comp.spv", &[]),
        ("BRICK_DEPTH_SCATTER_COMP", "brick_depth_scatter.slang", "cs_main", "compute", "brick_depth_scatter.comp.spv", &[]),
        ("BRICK_SOFT_RAST_COMP", "brick_soft_rast.slang", "cs_main", "compute", "brick_soft_rast.comp.spv", &[]),
        ("CLUSTER_SHADOW_MESH", "cluster_shadow_mesh.slang", "ms_main", "mesh", "cluster_shadow.mesh.spv", &[]),
        ("BRICK_SHADOW_MESH", "brick_shadow_mesh.slang", "ms_main", "mesh", "brick_shadow.mesh.spv", &[]),
        ("BRICK_SHADOW_FRAG", "brick_shadow_frag.slang", "fs_main", "fragment", "brick_shadow.frag.spv", &[0, 1, 2, 3, 4, 5]),
        ("MATERIAL_BIN_COUNT_COMP", "material_bin_count.slang", "cs_main", "compute", "material_bin_count.comp.spv", &[]),
        ("MATERIAL_BIN_RESERVE_COMP", "material_bin_reserve.slang", "cs_main", "compute", "material_bin_reserve.comp.spv", &[]),
        ("MATERIAL_BIN_SCATTER_COMP", "material_bin_scatter.slang", "cs_main", "compute", "material_bin_scatter.comp.spv", &[]),
        ("MATERIAL_RESOLVE_PBR_COMP", "material_resolve.slang", "cs_pbr", "compute", "material_resolve_pbr.comp.spv", &[]),
        ("MATERIAL_RESOLVE_TOON_COMP", "material_resolve.slang", "cs_toon", "compute", "material_resolve_toon.comp.spv", &[]),
        ("MATERIAL_RESOLVE_FOLIAGE_COMP", "material_resolve.slang", "cs_foliage", "compute", "material_resolve_foliage.comp.spv", &[]),
        ("MATERIAL_RESOLVE_WATER_COMP", "material_resolve.slang", "cs_water", "compute", "material_resolve_water.comp.spv", &[]),
        ("MATERIAL_RESOLVE_EMITTER_COMP", "material_resolve.slang", "cs_emitter", "compute", "material_resolve_emitter.comp.spv", &[]),
        ("MATERIAL_RESOLVE_TERRAIN_COMP", "material_resolve.slang", "cs_terrain", "compute", "material_resolve_terrain.comp.spv", &[]),
        ("CULL_FRUSTUM_COMP", "cull_frustum.slang", "cs_main", "compute", "cull_frustum.comp.spv", &[]),
        ("HIZ_BUILD_COMP", "hiz_build.slang", "cs_main", "compute", "hiz_build.comp.spv", &[]),
        ("VSM_CHECK_COMP", "cluster_shadow_cull.slang", "cs_check", "compute", "vsm_check.comp.spv", &[]),
        ("VSM_INDEXED_COMP", "shadow_indexed.slang", "cs_main", "compute", "vsm_indexed.comp.spv", &[]),
        ("VSM_SEED_COMP", "shadow_nodes.slang", "cs_seed", "compute", "vsm_seed.comp.spv", &[]),
        ("VSM_NODES_COMP", "shadow_nodes.slang", "cs_nodes", "compute", "vsm_nodes.comp.spv", &[]),
        ("VSM_RETRY_COMP", "cluster_shadow_cull.slang", "cs_retry", "compute", "vsm_retry.comp.spv", &[]),
        ("VSM_CULL_COMP", "cluster_shadow_cull.slang", "cs_main", "compute", "vsm_cull.comp.spv", &[]),
        ("VSM_CLEAR_COMP", "vsm_populate.slang", "cs_clear", "compute", "vsm_clear.comp.spv", &[]),
        ("FAR_COVERAGE_FRAG", "vsm_raster.slang", "fs_far", "fragment", "far_coverage.frag.spv", &[]),
        ("VSM_RASTER_FRAG", "vsm_raster.slang", "fs_main", "fragment", "vsm_raster.frag.spv", &[]),
        ("VSM_BRICK_FRAG", "brick_shadow_frag.slang", "fs_vsm", "fragment", "vsm_brick.frag.spv", &[0, 1, 2, 3, 4, 5]),
        ("VSM_INVALIDATE_COMP", "vsm_invalidate.slang", "cs_main", "compute", "vsm_invalidate.comp.spv", &[]),
        ("VSM_MARK_COMP", "vsm_mark.slang", "cs_main", "compute", "vsm_mark.comp.spv", &[]),
        ("VSM_ALLOCATE_COMP", "vsm_allocate.slang", "cs_main", "compute", "vsm_allocate.comp.spv", &[]),
        ("VSM_POPULATE_COMP", "vsm_populate.slang", "cs_main", "compute", "vsm_populate.comp.spv", &[]),
        ("SHADOW_DEPTH_VERT", "shadow_depth.slang", "vs_main", "vertex", "shadow_depth.vert.spv", &[]),
        ("SHADOW_MASK_COMP", "shadow_mask.slang", "cs_main", "compute", "shadow_mask.comp.spv", &[]),
        ("SKY_TRANSMITTANCE_COMP", "sky_atmosphere.slang", "cs_transmittance", "compute", "sky_transmittance.comp.spv", &[]),
        ("SKY_MULTISCATTER_COMP", "sky_atmosphere.slang", "cs_multiscatter", "compute", "sky_multiscatter.comp.spv", &[]),
        ("CLOUD_FIELD_COMP", "sky_atmosphere.slang", "cs_cloud_field", "compute", "cloud_field.comp.spv", &[]),
        ("SKY_VIEW_COMP", "sky_atmosphere.slang", "cs_skyview", "compute", "sky_view.comp.spv", &[]),
        ("SKY_AERIAL_COMP", "sky_atmosphere.slang", "cs_aerial", "compute", "sky_aerial.comp.spv", &[]),
        ("SKY_IBL_SH_COMP", "sky_atmosphere.slang", "cs_ibl_sh", "compute", "sky_ibl_sh.comp.spv", &[]),
        ("SKY_IBL_PREFILTER_COMP", "sky_atmosphere.slang", "cs_ibl_prefilter", "compute", "sky_ibl_prefilter.comp.spv", &[]),
        ("GTAO_COMP", "gtao_pass.slang", "cs_gtao", "compute", "gtao.comp.spv", &[]),
        ("GTAO_BLUR_COMP", "gtao_pass.slang", "cs_blur", "compute", "gtao_blur.comp.spv", &[]),
        ("WORLD_LIGHT_GRID_COMP","world_light_grid.slang","cs_main","compute","world_light_grid.comp.spv",&[]),
        ("LIGHT_GRID_CULL_COMP", "light_grid_cull.slang", "cs_main", "compute", "light_grid_cull.comp.spv", &[]),
        ("MEGA_GENERATE_COMP", "lighting_direct.slang", "cs_generate", "compute", "mega_generate.comp.spv", &[]),
        ("RESTIR_DIRECT_COMP", "restir_direct.slang", "cs_main", "compute", "restir_direct.comp.spv", &[]),
        ("MEGA_VISIBILITY_COMP", "lighting_direct.slang", "cs_visibility", "compute", "mega_visibility.comp.spv", &[]),
        ("MEGA_VISIBILITY_RT_COMP", "lighting_rt.slang", "cs_visibility", "compute", "mega_visibility_rt.comp.spv", &[]),
        ("LIGHTING_RT_COMP", "lighting_rt.slang", "cs_main", "compute", "lighting_rt.comp.spv", &[]),
        ("FOG_RT_COMP", "fog_rt.slang", "cs_inject", "compute", "fog_rt.comp.spv", &[]),
        ("RAY_SHADOW_COMP", "ray_shadow.slang", "cs_main", "compute", "ray_shadow.comp.spv", &[]),
        ("WC_BEGIN_COMP", "world_cache_update.slang", "cs_begin", "compute", "wc_begin.comp.spv", &[]),
        ("WC_RETIRE_COMP", "world_cache_update.slang", "cs_retire", "compute", "wc_retire.comp.spv", &[]),
        ("WC_PROPAGATE_COMP", "world_cache_update.slang", "cs_propagate", "compute", "wc_propagate.comp.spv", &[]),
        ("WC_RESOLVE_COMP", "world_cache_update.slang", "cs_resolve", "compute", "wc_resolve.comp.spv", &[]),
        ("WC_PLACE_COMP", "world_cache_trace.slang", "cs_place", "compute", "wc_place.comp.spv", &[]),
        ("WC_PLACE_RT_COMP", "world_cache_rt.slang", "cs_place", "compute", "wc_place_rt.comp.spv", &[]),
        ("WC_DIRECT_COMP", "world_cache_trace.slang", "cs_direct", "compute", "wc_direct.comp.spv", &[]),
        ("WC_DIRECT_RT_COMP", "world_cache_rt.slang", "cs_direct", "compute", "wc_direct_rt.comp.spv", &[]),
        ("GI_PLACE_COMP", "gi.slang", "cs_place", "compute", "gi_place.comp.spv", &[]),
        ("GI_MARK_COMP", "gi.slang", "cs_mark", "compute", "gi_mark.comp.spv", &[]),
        ("GI_SPAWN_COMP", "gi.slang", "cs_spawn", "compute", "gi_spawn.comp.spv", &[]),
        ("GI_SCHEDULE_COMP", "gi.slang", "cs_schedule", "compute", "gi_schedule.comp.spv", &[]),
        ("GI_RESAMPLE_COMP", "restir_probes.slang", "cs_main", "compute", "gi_resample.comp.spv", &[]),
        ("GI_SCATTER_COMP", "gi.slang", "cs_scatter", "compute", "gi_scatter.comp.spv", &[]),
        ("GI_INTEGRATE_COMP", "gi.slang", "cs_integrate", "compute", "gi_integrate.comp.spv", &[]),
        ("RC_BEGIN_COMP", "radiance_update.slang", "cs_begin", "compute", "rc_begin.comp.spv", &[]),
        ("RC_MARK_COMP", "radiance_update.slang", "cs_mark", "compute", "rc_mark.comp.spv", &[]),
        ("RC_RANK_COMP", "radiance_update.slang", "cs_rank", "compute", "rc_rank.comp.spv", &[]),
        ("RC_BUDGET_COMP", "radiance_update.slang", "cs_budget", "compute", "rc_budget.comp.spv", &[]),
        ("RC_COMPACT_COMP", "radiance_update.slang", "cs_compact", "compute", "rc_compact.comp.spv", &[]),
        ("RC_TRACE_COMP", "radiance_trace.slang", "cs_trace", "compute", "rc_trace.comp.spv", &[]),
        ("WORLD_OCCLUDERS_COMP", "world_occluders.slang", "cs_main", "compute", "world_occluders.comp.spv", &[]),
        ("OCCLUSION_SCAN_COMP", "world_occluders.slang", "cs_scan", "compute", "occlusion_scan.comp.spv", &[]),
        ("COMMIT_LIGHT_GUIDE_COMP", "light_guide_update.slang", "cs_main", "compute", "commit_light_guide.comp.spv", &[]),
        ("RECONSTRUCTION_GUIDES_COMP", "reconstruction.slang", "cs_main", "compute", "reconstruction_guides.comp.spv", &[]),
        ("GI_TRACE_COMP", "gi.slang", "cs_trace", "compute", "gi_trace.comp.spv", &[]),
        ("GI_FILTER_COMP", "gi.slang", "cs_filter", "compute", "gi_filter.comp.spv", &[]),
        ("GI_RESOLVE_COMP", "gi.slang", "cs_resolve", "compute", "gi_resolve.comp.spv", &[]),
        ("GI_RT_COMP", "gi_rt.slang", "cs_trace", "compute", "gi_rt.comp.spv", &[]),
        ("PCG_POINTS_COMP", "particles.slang", "cs_points", "compute", "pcg_points.comp.spv", &[]),
        ("PARTICLE_SPLAT_COMP", "particles.slang", "cs_splat", "compute", "particle_splat.comp.spv", &[]),
        ("PARTICLE_RESOLVE_COMP", "particles.slang", "cs_resolve", "compute", "particle_resolve.comp.spv", &[]),
        ("RAY_SKIN_COMP", "ray_skin.slang", "cs_main", "compute", "ray_skin.comp.spv", &[]),
        ("LIGHTING_DIRECT_COMP", "lighting_direct.slang", "cs_main", "compute", "lighting_direct.comp.spv", &[]),
        ("FILTER_LIGHT_VISIBILITY_COMP", "filter_light_visibility.slang", "cs_main", "compute", "filter_light_visibility.comp.spv", &[]),
        ("SPATIAL_DIRECT_COMP", "temporal.slang", "cs_direct_spatial", "compute", "spatial_direct.comp.spv", &[]),
        ("TEMPORAL_SHADOW_COMP", "temporal.slang", "cs_shadow", "compute", "temporal_shadow.comp.spv", &[]),
        ("TEMPORAL_DIRECT_COMP", "temporal.slang", "cs_direct", "compute", "temporal_direct.comp.spv", &[]),
        ("TEMPORAL_SPECULAR_COMP", "temporal.slang", "cs_specular", "compute", "temporal_specular.comp.spv", &[]),
        ("DENOISE_ATROUS_COMP", "denoise_atrous.slang", "cs_main", "compute", "denoise_atrous.comp.spv", &[]),
        ("VOL_FOG_INJECT_COMP", "volumetric_fog.slang", "cs_inject", "compute", "vol_fog_inject.comp.spv", &[]),
        ("VOL_FOG_INTEGRATE_COMP", "volumetric_fog.slang", "cs_integrate", "compute", "vol_fog_integrate.comp.spv", &[]),
        ("TRANSMISSION_RT_COMP", "transmission_rt.slang", "cs_main", "compute", "transmission_rt.comp.spv", &[]),
        ("TRANSMISSION_COMP", "transmission.slang", "cs_main", "compute", "transmission.comp.spv", &[]),
        ("RESTIR_REFLECTIONS_COMP", "reflections.slang", "cs_resampled", "compute", "restir_reflections.comp.spv", &[]),
        ("RESTIR_REFLECTIONS_RT_COMP", "reflections_rt.slang", "cs_resampled", "compute", "restir_reflections_rt.comp.spv", &[]),
        ("REFLECTIONS_RT_COMP", "reflections_rt.slang", "cs_main", "compute", "reflections_rt.comp.spv", &[]),
        ("REFLECTIONS_COMPOSITE_COMP", "reflections.slang", "cs_composite", "compute", "reflections_composite.comp.spv", &[]),
        ("REFLECTIONS_COMP", "reflections.slang", "cs_main", "compute", "reflections.comp.spv", &[]),
        ("SKY_EFFECTS_COMP", "sky_effects.slang", "cs_main", "compute", "sky_effects.comp.spv", &[]),
        ("AUTO_EXPOSURE_HIST_COMP", "auto_exposure.slang", "cs_histogram", "compute", "auto_exposure_hist.comp.spv", &[]),
        ("AUTO_EXPOSURE_ADAPT_COMP", "auto_exposure.slang", "cs_adapt", "compute", "auto_exposure_adapt.comp.spv", &[]),
        ("BLOOM_PREFILTER_COMP", "bloom_pass.slang", "cs_prefilter_down", "compute", "bloom_prefilter.comp.spv", &[]),
        ("BLOOM_DOWN_COMP", "bloom_pass.slang", "cs_downsample", "compute", "bloom_down.comp.spv", &[]),
        ("BLOOM_UP_COMP", "bloom_pass.slang", "cs_upsample", "compute", "bloom_up.comp.spv", &[]),
        ("POST_TAA_ACES_COMP", "post_taa_aces.slang", "cs_taa", "compute", "post_taa.comp.spv", &[]),
        ("POST_TONEMAP_COMP", "post_taa_aces.slang", "cs_tonemap", "compute", "post_tonemap.comp.spv", &[]),
    ];

    // Each shader variant has a distinct output. Compile the heavy material
    // and ray variants concurrently, then generate Rust bindings in source order.
    let mut outputs = std::collections::HashSet::new();
    assert!(
        targets.iter().all(|t| outputs.insert(t.4)),
        "duplicate SPIR-V output"
    );
    let compile = |&(_, file, entry, stage, out_name, per_prim_locs): &Target<'_>| {
        let src = shader_dir.join(file);
        println!("cargo:rerun-if-changed={}", src.display());
        let dst = out_dir.join(out_name);
        let status = Command::new(&compiler)
            .arg(&src)
            .arg("-I")
            .arg(&shader_dir)
            .arg("-I")
            .arg(&out_dir)
            .arg("-target")
            .arg("spirv")
            .arg("-profile")
            .arg("spirv_1_6")
            .arg("-matrix-layout-column-major")
            .arg("-fvk-use-scalar-layout")
            .arg("-entry")
            .arg(entry)
            .arg("-stage")
            .arg(stage)
            .arg("-o")
            .arg(&dst)
            .status()
            .expect("invoke slangc");
        assert!(status.success(), "slangc failed on {file}:{entry}");
        if !per_prim_locs.is_empty() {
            let raw = fs::read(&dst).expect("read compiled SPIR-V");
            let patched = inject_per_primitive_ext(&raw, per_prim_locs)
                .unwrap_or_else(|e| panic!("PerPrimitiveEXT patch failed for {file}: {e}"));
            fs::write(&dst, patched).expect("write patched SPIR-V");
        }
    };
    let workers = env::var("NUM_JOBS")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 6);
    std::thread::scope(|scope| {
        for i in 0..workers {
            let tasks = targets.iter().skip(i).step_by(workers);
            scope.spawn(move || tasks.for_each(compile));
        }
    });
    let mut code = String::new();
    for &(const_name, _, _, _, out_name, _) in targets {
        let dst = out_dir.join(out_name);
        let escaped = dst.display().to_string().replace('\\', "\\\\");
        code.push_str(&format!(
            "pub const {const_name}: &[u8] = include_bytes!(\"{escaped}\");\n"
        ));
    }
    fs::write(out_dir.join("compiled_shaders.rs"), code).unwrap();
}
