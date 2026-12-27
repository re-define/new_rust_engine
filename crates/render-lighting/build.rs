use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs_entry("sky_transmittance", "sky_atmosphere", "cs_transmittance"),
        ShaderTarget::cs_entry("sky_multiscatter", "sky_atmosphere", "cs_multiscatter"),
        ShaderTarget::cs_entry("cloud_field", "sky_atmosphere", "cs_cloud_field"),
        ShaderTarget::cs_entry("sky_view", "sky_atmosphere", "cs_skyview"),
        ShaderTarget::cs_entry("sky_aerial", "sky_atmosphere", "cs_aerial"),
        ShaderTarget::cs_entry("sky_ibl_sh", "sky_atmosphere", "cs_ibl_sh"),
        ShaderTarget::cs_entry("sky_ibl_prefilter", "sky_atmosphere", "cs_ibl_prefilter"),
        ShaderTarget::cs_entry("gtao", "gtao_pass", "cs_gtao"),
        ShaderTarget::cs_entry("gtao_blur", "gtao_pass", "cs_blur"),
        ShaderTarget::cs("light_grid_cull"),
        ShaderTarget::cs("world_light_grid"),
        ShaderTarget::cs_entry("wc_begin", "world_cache_update", "cs_begin"),
        ShaderTarget::cs_entry("wc_retire", "world_cache_update", "cs_retire"),
        ShaderTarget::cs_entry("wc_defrag", "world_cache_update", "cs_defrag"),
        ShaderTarget::cs_entry("wc_propagate", "world_cache_update", "cs_propagate"),
        ShaderTarget::cs_entry("wc_resolve", "world_cache_update", "cs_resolve"),
        ShaderTarget::cs_entry("wc_place", "world_cache_trace", "cs_place"),
        ShaderTarget::cs_entry("wc_direct", "world_cache_trace", "cs_direct"),
        ShaderTarget::cs_entry("gi_place", "gi", "cs_place"),
        ShaderTarget::cs_entry("gi_mark", "gi", "cs_mark"),
        ShaderTarget::cs_entry("gi_spawn", "gi", "cs_spawn"),
        ShaderTarget::cs_entry("gi_brdf", "gi", "cs_brdf"),
        ShaderTarget::cs_entry("gi_schedule", "gi", "cs_schedule"),
        ShaderTarget::cs_entry("gi_scatter", "gi", "cs_scatter"),
        ShaderTarget::cs_entry("gi_filter_integrate", "gi", "cs_filter_integrate"),
        ShaderTarget::cs_entry("rc_begin", "radiance_update", "cs_begin"),
        ShaderTarget::cs_entry("rc_mark", "radiance_update", "cs_mark"),
        ShaderTarget::cs_entry("rc_rank", "radiance_update", "cs_rank"),
        ShaderTarget::cs_entry("rc_budget", "radiance_update", "cs_budget"),
        ShaderTarget::cs_entry("rc_compact", "radiance_update", "cs_compact"),
        ShaderTarget::cs_entry("rc_scatter", "radiance_update", "cs_scatter"),
        ShaderTarget::cs_entry("rc_tiles", "radiance_update", "cs_tiles"),
        ShaderTarget::cs_entry("rc_filter", "radiance_filter", "cs_filter"),
        ShaderTarget::cs_entry("field_begin", "radiance_update", "cs_begin").define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_mark", "radiance_update", "cs_mark").define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_rank", "radiance_update", "cs_rank").define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_budget", "radiance_update", "cs_budget").define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_compact", "radiance_update", "cs_compact").define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_relocate", "radiance_update", "cs_relocate").define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_tiles", "radiance_update", "cs_tiles").define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_filter", "irradiance_filter", "cs_filter"),
        ShaderTarget::cs_entry("field_integrate", "irradiance_filter", "cs_integrate"),
        ShaderTarget::cs_entry("field_occlusion", "irradiance_filter", "cs_occlusion"),
        ShaderTarget::cs_entry("field_interpolate", "irradiance_gather", "cs_interpolate"),
        ShaderTarget::cs_entry("field_resolve", "irradiance_gather", "cs_resolve"),
        ShaderTarget::cs("world_occluders"),
        ShaderTarget::cs_entry("occlusion_scan", "world_occluders", "cs_scan"),
        ShaderTarget::cs_entry("gi_trace", "gi", "cs_trace"),
        ShaderTarget::cs_entry("gi_filter", "gi", "cs_filter"),
        ShaderTarget::cs_entry("gi_resolve", "gi", "cs_resolve"),
        ShaderTarget::cs("filter_light_visibility"),
        ShaderTarget::cs_entry("temporal_direct", "mega_filter", "cs_direct"),
        ShaderTarget::cs_entry("spatial_direct", "mega_filter", "cs_direct_spatial"),
        ShaderTarget::cs_entry("mega_generate", "lighting_direct", "cs_generate"),
        ShaderTarget::cs_entry("mega_visibility", "lighting_direct", "cs_visibility"),
        ShaderTarget::cs("lighting_direct"),
        // Ray-query shaders (instantiated only when ray queries are supported).
        ShaderTarget::cs_entry("wc_place_rt", "world_cache_trace", "cs_place")
            .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry("wc_direct_rt", "world_cache_trace", "cs_direct")
            .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry("rc_trace_rays", "radiance_trace_rays", "cs_trace_rays"),
        ShaderTarget::cs_entry("rc_decode_hits", "radiance_decode_hits", "cs_decode_hits"),
        ShaderTarget::cs_entry("rc_shade_hits", "radiance_shade_hits", "cs_shade_hits"),
        ShaderTarget::cs_entry("field_trace_rays", "radiance_trace_rays", "cs_trace_rays")
            .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_decode_hits", "radiance_decode_hits", "cs_decode_hits")
            .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_shade_hits", "radiance_shade_hits", "cs_shade_hits")
            .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("mega_visibility_rt", "lighting_direct", "cs_visibility")
            .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry("lighting_rt", "lighting_direct", "cs_main")
            .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry("gi_rt", "gi", "cs_trace")
            .define("USE_RAY_QUERY", "1")
            .define("RAY_NO_SHADOW_RAY", "1")
            .define("PROBE_FAST_MATERIAL", "1"),
        ShaderTarget::cs_entry("gi_fixed_rt", "gi", "cs_trace")
            .define("FIXED_OPAQUE_SURFACES", "1")
            .define("USE_RAY_QUERY", "1")
            .define("RAY_NO_SHADOW_RAY", "1")
            .define("PROBE_FAST_MATERIAL", "1"),
        ShaderTarget::cs_entry("gi_shade_rt", "gi_shade_hits", "cs_shade"),
        ShaderTarget::cs_entry("gi_fixed_shade_rt", "gi_shade_hits", "cs_shade")
            .define("FIXED_OPAQUE_SURFACES", "1"),
    ];
    compile_crate_shaders(&targets);
}
