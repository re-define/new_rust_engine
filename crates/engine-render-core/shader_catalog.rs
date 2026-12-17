//! The single list of built-in shader entries. The build script emits both
//! the SPIR-V bindings and the typed compute pipeline table from these groups.
//! Raster stages can be shared by multiple depth and color configurations.
use std::fmt::Write;

#[derive(Clone, Copy)]
struct Kernel {
    name: &'static str,
    field: &'static str,
    source: &'static str,
    entry: &'static str,
    output: &'static str,
    precise: bool,
}

const fn cs(name: &'static str) -> Kernel {
    entry(name, name, "cs_main")
}

const fn entry(name: &'static str, source: &'static str, entry: &'static str) -> Kernel {
    Kernel {
        name,
        field: name,
        source,
        entry,
        output: name,
        precise: false,
    }
}

impl Kernel {
    const fn precise(mut self) -> Self {
        self.precise = true;
        self
    }
    const fn field(mut self, field: &'static str) -> Self {
        self.field = field;
        self
    }
    const fn output(mut self, output: &'static str) -> Self {
        self.output = output;
        self
    }
}

const COMPUTE: &[Kernel] = &[
    cs("gpu_scene_scatter"),
    cs("cull_frustum"),
    cs("hiz_build"),
    cs("cluster_instances"),
    cs("cluster_bvh"),
    cs("cluster_occlusion"),
    // Both variants write the depth bits used in the Vis64 atomic comparison.
    cs("cluster_soft_rast").precise(),
    entry("cluster_soft_rast_audit", "cluster_soft_rast", "cs_audit").precise(),
    cs("brick_depth_prefix"),
    cs("brick_depth_scatter"),
    cs("brick_soft_rast"),
    cs("material_bin_count"),
    entry("material_bin_count_audit", "material_bin_count", "cs_audit"),
    cs("material_bin_reserve"),
    cs("material_bin_scatter"),
    entry("vsm_check", "cluster_shadow_cull", "cs_check"),
    entry("vsm_indexed", "shadow_indexed", "cs_main"),
    entry("vsm_seed", "shadow_nodes", "cs_seed"),
    entry("vsm_nodes", "shadow_nodes", "cs_nodes"),
    entry("vsm_retry", "cluster_shadow_cull", "cs_retry"),
    entry("vsm_cull", "cluster_shadow_cull", "cs_main"),
    entry("vsm_clear", "vsm_populate", "cs_clear"),
    cs("vsm_invalidate"),
    cs("vsm_mark"),
    cs("vsm_allocate"),
    cs("vsm_populate"),
    cs("shadow_mask"),
    entry("sky_transmittance", "sky_atmosphere", "cs_transmittance"),
    entry("sky_multiscatter", "sky_atmosphere", "cs_multiscatter"),
    entry("cloud_field", "sky_atmosphere", "cs_cloud_field"),
    entry("sky_view", "sky_atmosphere", "cs_skyview"),
    entry("sky_aerial", "sky_atmosphere", "cs_aerial"),
    entry("sky_ibl_sh", "sky_atmosphere", "cs_ibl_sh"),
    entry("sky_ibl_prefilter", "sky_atmosphere", "cs_ibl_prefilter"),
    entry("gtao", "gtao_pass", "cs_gtao"),
    entry("gtao_blur", "gtao_pass", "cs_blur"),
    cs("light_grid_cull"),
    cs("world_light_grid"),
    entry("wc_begin", "world_cache_update", "cs_begin"),
    entry("wc_retire", "world_cache_update", "cs_retire"),
    entry("wc_defrag", "world_cache_update", "cs_defrag"),
    entry("wc_propagate", "world_cache_update", "cs_propagate"),
    entry("wc_resolve", "world_cache_update", "cs_resolve"),
    entry("wc_place", "world_cache_trace", "cs_place"),
    entry("wc_direct", "world_cache_trace", "cs_direct"),
    entry("gi_place", "gi", "cs_place"),
    entry("gi_mark", "gi", "cs_mark"),
    entry("gi_spawn", "gi", "cs_spawn"),
    entry("gi_brdf", "gi", "cs_brdf"),
    entry("gi_schedule", "gi", "cs_schedule"),
    entry("gi_scatter", "gi", "cs_scatter"),
    entry("gi_integrate", "gi", "cs_integrate"),
    entry("rc_begin", "radiance_update", "cs_begin"),
    entry("rc_mark", "radiance_update", "cs_mark"),
    entry("rc_rank", "radiance_update", "cs_rank"),
    entry("rc_budget", "radiance_update", "cs_budget"),
    entry("rc_compact", "radiance_update", "cs_compact"),
    entry("rc_scatter", "radiance_update", "cs_scatter"),
    entry("rc_tiles", "radiance_update", "cs_tiles"),
    entry("rc_filter", "radiance_filter", "cs_filter"),
    entry("rc_publish", "radiance_filter", "cs_publish"),
    entry("field_begin", "irradiance_update", "cs_begin"),
    entry("field_mark", "irradiance_update", "cs_mark"),
    entry("field_rank", "irradiance_update", "cs_rank"),
    entry("field_budget", "irradiance_update", "cs_budget"),
    entry("field_compact", "irradiance_update", "cs_compact"),
    entry("field_relocate", "irradiance_update", "cs_relocate"),
    entry("field_tiles", "irradiance_update", "cs_tiles"),
    entry("field_filter", "irradiance_filter", "cs_filter"),
    entry("field_publish", "irradiance_filter", "cs_publish"),
    entry("field_integrate", "irradiance_filter", "cs_integrate"),
    entry("field_occlusion", "irradiance_filter", "cs_occlusion"),
    entry("field_interpolate", "irradiance_gather", "cs_interpolate"),
    entry("field_resolve", "irradiance_gather", "cs_resolve"),
    cs("world_occluders"),
    entry("occlusion_scan", "world_occluders", "cs_scan"),
    entry("reconstruction_guides", "reconstruction", "cs_main"),
    entry("gi_trace", "gi", "cs_trace"),
    entry("gi_filter", "gi", "cs_filter"),
    entry("gi_resolve", "gi", "cs_resolve"),
    entry("pcg_points", "particles", "cs_points"),
    entry("particle_splat", "particles", "cs_splat"),
    entry("particle_resolve", "particles", "cs_resolve"),
    cs("filter_light_visibility"),
    entry("material_resolve_pbr", "material_resolve", "cs_pbr"),
    entry(
        "material_resolve_pbr_extended",
        "material_resolve",
        "cs_pbr_extended",
    ),
    entry("material_resolve_toon", "material_resolve", "cs_toon"),
    entry("material_resolve_foliage", "material_resolve", "cs_foliage"),
    entry("material_resolve_water", "material_resolve", "cs_water"),
    entry("material_resolve_emitter", "material_resolve", "cs_emitter"),
    entry("material_resolve_terrain", "material_resolve", "cs_terrain"),
    entry("temporal_shadow", "temporal", "cs_shadow"),
    entry("temporal_direct", "mega_filter", "cs_direct"),
    entry("temporal_specular", "temporal", "cs_specular"),
    entry("spatial_direct", "mega_filter", "cs_direct_spatial"),
    entry("mega_generate", "lighting_direct", "cs_generate"),
    entry("mega_visibility", "lighting_direct", "cs_visibility"),
    cs("lighting_direct"),
    cs("denoise_atrous"),
    entry("vol_fog_inject", "volumetric_fog", "cs_inject"),
    entry("vol_fog_integrate", "volumetric_fog", "cs_integrate"),
    cs("reflections"),
    entry("restir_reflections", "reflections", "cs_resampled").field("resampled_reflections"),
    cs("transmission"),
    entry("reflections_composite", "reflections", "cs_composite"),
    cs("sky_effects"),
    entry("auto_exposure_hist", "auto_exposure", "cs_histogram"),
    entry("auto_exposure_adapt", "auto_exposure", "cs_adapt"),
    entry("bloom_prefilter", "bloom_pass", "cs_prefilter_down"),
    entry("bloom_down", "bloom_pass", "cs_downsample"),
    entry("bloom_up", "bloom_pass", "cs_upsample"),
    entry("post_taa_aces", "post_taa_aces", "cs_taa").output("post_taa"),
    entry("post_tonemap", "post_taa_aces", "cs_tonemap"),
];

// Compiled into the binary but instantiated only on a ray-capable device.
const RAYS: &[Kernel] = &[
    entry("wc_place_rt", "world_cache_rt", "cs_place"),
    entry("wc_direct_rt", "world_cache_rt", "cs_direct"),
    entry("rc_trace", "radiance_trace", "cs_trace"),
    entry("field_trace", "irradiance_trace", "cs_trace"),
    entry("mega_visibility_rt", "lighting_rt", "cs_visibility"),
    cs("lighting_rt"),
    entry("fog_rt", "fog_rt", "cs_inject"),
    cs("ray_shadow"),
    entry("gi_rt", "gi_rt", "cs_trace"),
    entry("gi_fixed_rt", "gi_fixed_rt", "cs_trace"),
    cs("ray_skin"),
    cs("reflections_rt"),
    entry("restir_reflections_rt", "reflections_rt", "cs_resampled")
        .field("resampled_reflections_rt"),
    cs("transmission_rt"),
];

pub struct Target {
    pub symbol: String,
    pub source: &'static str,
    pub entry: &'static str,
    pub stage: &'static str,
    pub output: String,
    pub per_primitive: &'static [u32],
    pub precise: bool,
}

fn raster(
    symbol: &str,
    source: &'static str,
    entry: &'static str,
    stage: &'static str,
    output: &str,
    per_primitive: &'static [u32],
) -> Target {
    Target {
        symbol: symbol.into(),
        source,
        entry,
        stage,
        output: format!("{output}.spv"),
        per_primitive,
        precise: false,
    }
}

pub fn catalog() -> (Vec<Target>, String) {
    #[rustfmt::skip]
    let mut targets = vec![
        raster("GEOMETRY_VIS_VERT", "geometry_vis", "vs_main", "vertex", "geometry_vis.vert", &[]),
        raster("GEOMETRY_VIS_FRAG", "geometry_vis", "fs_main", "fragment", "geometry_vis.frag", &[]),
        raster("CLUSTER_MESH_MESH", "cluster_mesh", "ms_main", "mesh", "cluster_mesh.mesh", &[]),
        raster("VIS_TRI_FRAG", "vis_tri_frag", "fs_main", "fragment", "vis_tri.frag", &[1]),
        raster("VIS_TRI_AUDIT_FRAG", "vis_tri_frag", "fs_audit", "fragment", "vis_tri_audit.frag", &[1]),
        raster("VIS_OPAQUE_FRAG", "vis_tri_frag", "fs_opaque", "fragment", "vis_opaque.frag", &[1]),
        raster("VIS_OPAQUE_AUDIT_FRAG", "vis_tri_frag", "fs_opaque_audit", "fragment", "vis_opaque_audit.frag", &[1]),
        raster("BRICK_MESH_MESH", "brick_mesh", "ms_main", "mesh", "brick_mesh.mesh", &[]),
        raster("BRICK_FRAG_FRAG", "brick_frag", "fs_main", "fragment", "brick_frag.frag", &[0, 1, 2, 3, 4, 5, 6, 7]),
        raster("CLUSTER_SHADOW_MESH", "cluster_shadow_mesh", "ms_main", "mesh", "cluster_shadow.mesh", &[]),
        raster("BRICK_SHADOW_MESH", "brick_shadow_mesh", "ms_main", "mesh", "brick_shadow.mesh", &[]),
        raster("BRICK_SHADOW_FRAG", "brick_shadow_frag", "fs_main", "fragment", "brick_shadow.frag", &[0, 1, 2, 3, 4, 5]),
        raster("FAR_COVERAGE_FRAG", "vsm_raster", "fs_far", "fragment", "far_coverage.frag", &[]),
        raster("VSM_RASTER_FRAG", "vsm_raster", "fs_main", "fragment", "vsm_raster.frag", &[]),
        raster("VSM_BRICK_FRAG", "brick_shadow_frag", "fs_vsm", "fragment", "vsm_brick.frag", &[0, 1, 2, 3, 4, 5]),
        raster("SHADOW_DEPTH_VERT", "shadow_depth", "vs_main", "vertex", "shadow_depth.vert", &[]),
    ];

    let mut table = String::from("declare_pipelines! {\n");
    for (group, kernels) in [("compute", COMPUTE), ("rays", RAYS)] {
        writeln!(table, "{group} {{").unwrap();
        for k in kernels {
            let symbol = format!("{}_COMP", k.name.to_ascii_uppercase());
            writeln!(table, "{} => {symbol},", k.field).unwrap();
            targets.push(Target {
                symbol,
                source: k.source,
                entry: k.entry,
                stage: "compute",
                output: format!("{}.comp.spv", k.output),
                per_primitive: &[],
                precise: k.precise,
            });
        }
        table.push_str("}\n");
    }
    table.push_str("}\n");
    (targets, table)
}
