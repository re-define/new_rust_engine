use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs_entry(
            "sky_transmittance",
            "lighting/sky_atmosphere",
            "cs_transmittance",
        ),
        ShaderTarget::cs_entry(
            "sky_multiscatter",
            "lighting/sky_atmosphere",
            "cs_multiscatter",
        ),
        ShaderTarget::cs_entry("cloud_field", "lighting/sky_atmosphere", "cs_cloud_field"),
        ShaderTarget::cs_entry("sky_view", "lighting/sky_atmosphere", "cs_skyview"),
        ShaderTarget::cs_entry("sky_aerial", "lighting/sky_atmosphere", "cs_aerial"),
        ShaderTarget::cs_entry("sky_ibl_sh", "lighting/sky_atmosphere", "cs_ibl_sh"),
        ShaderTarget::cs_entry(
            "sky_ibl_prefilter",
            "lighting/sky_atmosphere",
            "cs_ibl_prefilter",
        ),
        ShaderTarget::cs_entry("gtao", "lighting/gtao_pass", "cs_gtao"),
        ShaderTarget::cs_entry("gtao_blur", "lighting/gtao_pass", "cs_blur"),
        ShaderTarget::cs("lighting/direct/light_grid_cull"),
        ShaderTarget::cs("lighting/world_cache/world_light_grid"),
        ShaderTarget::cs_entry(
            "wc_begin",
            "lighting/world_cache/world_cache_update",
            "cs_begin",
        ),
        ShaderTarget::cs_entry(
            "wc_retire",
            "lighting/world_cache/world_cache_update",
            "cs_retire",
        ),
        ShaderTarget::cs_entry(
            "wc_defrag",
            "lighting/world_cache/world_cache_update",
            "cs_defrag",
        ),
        ShaderTarget::cs_entry(
            "wc_propagate",
            "lighting/world_cache/world_cache_update",
            "cs_propagate",
        ),
        ShaderTarget::cs_entry(
            "wc_resolve",
            "lighting/world_cache/world_cache_update",
            "cs_resolve",
        ),
        ShaderTarget::cs_entry(
            "wc_place",
            "lighting/world_cache/world_cache_trace",
            "cs_place",
        ),
        ShaderTarget::cs_entry(
            "wc_direct",
            "lighting/world_cache/world_cache_trace",
            "cs_direct",
        ),
        ShaderTarget::cs_entry("gi_place", "lighting/gi/gi", "cs_place"),
        ShaderTarget::cs_entry("gi_mark", "lighting/gi/gi", "cs_mark"),
        ShaderTarget::cs_entry("gi_spawn", "lighting/gi/gi", "cs_spawn"),
        ShaderTarget::cs_entry("gi_brdf", "lighting/gi/gi", "cs_brdf"),
        ShaderTarget::cs_entry("gi_schedule", "lighting/gi/gi", "cs_schedule"),
        ShaderTarget::cs_entry("gi_scatter", "lighting/gi/gi", "cs_scatter"),
        ShaderTarget::cs_entry(
            "gi_filter_integrate",
            "lighting/gi/gi",
            "cs_filter_integrate",
        ),
        ShaderTarget::cs_entry("rc_begin", "lighting/radiance/radiance_update", "cs_begin"),
        ShaderTarget::cs_entry("rc_mark", "lighting/radiance/radiance_update", "cs_mark"),
        ShaderTarget::cs_entry("rc_rank", "lighting/radiance/radiance_update", "cs_rank"),
        ShaderTarget::cs_entry(
            "rc_budget",
            "lighting/radiance/radiance_update",
            "cs_budget",
        ),
        ShaderTarget::cs_entry(
            "rc_compact",
            "lighting/radiance/radiance_update",
            "cs_compact",
        ),
        ShaderTarget::cs_entry(
            "rc_scatter",
            "lighting/radiance/radiance_update",
            "cs_scatter",
        ),
        ShaderTarget::cs_entry("rc_tiles", "lighting/radiance/radiance_update", "cs_tiles"),
        ShaderTarget::cs_entry(
            "rc_filter",
            "lighting/radiance/radiance_filter",
            "cs_filter",
        ),
        ShaderTarget::cs_entry(
            "field_begin",
            "lighting/radiance/radiance_update",
            "cs_begin",
        )
        .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_mark", "lighting/radiance/radiance_update", "cs_mark")
            .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry("field_rank", "lighting/radiance/radiance_update", "cs_rank")
            .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry(
            "field_budget",
            "lighting/radiance/radiance_update",
            "cs_budget",
        )
        .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry(
            "field_compact",
            "lighting/radiance/radiance_update",
            "cs_compact",
        )
        .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry(
            "field_relocate",
            "lighting/radiance/radiance_update",
            "cs_relocate",
        )
        .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry(
            "field_tiles",
            "lighting/radiance/radiance_update",
            "cs_tiles",
        )
        .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry(
            "field_filter",
            "lighting/radiance/irradiance_filter",
            "cs_filter",
        ),
        ShaderTarget::cs_entry(
            "field_integrate",
            "lighting/radiance/irradiance_filter",
            "cs_integrate",
        ),
        ShaderTarget::cs_entry(
            "field_occlusion",
            "lighting/radiance/irradiance_filter",
            "cs_occlusion",
        ),
        ShaderTarget::cs_entry(
            "field_interpolate",
            "lighting/radiance/irradiance_gather",
            "cs_interpolate",
        ),
        ShaderTarget::cs_entry(
            "field_resolve",
            "lighting/radiance/irradiance_gather",
            "cs_resolve",
        ),
        ShaderTarget::cs("lighting/world_cache/world_occluders"),
        ShaderTarget::cs_entry(
            "occlusion_scan",
            "lighting/world_cache/world_occluders",
            "cs_scan",
        ),
        ShaderTarget::cs_entry(
            "occlusion_scan_y",
            "lighting/world_cache/world_occluders",
            "cs_scan_y",
        ),
        ShaderTarget::cs_entry(
            "occlusion_scan_z",
            "lighting/world_cache/world_occluders",
            "cs_scan_z",
        ),
        ShaderTarget::cs_entry("gi_trace", "lighting/gi/gi", "cs_trace"),
        ShaderTarget::cs_entry("gi_filter", "lighting/gi/gi", "cs_filter"),
        ShaderTarget::cs_entry("gi_resolve", "lighting/gi/gi", "cs_resolve"),
        ShaderTarget::cs("lighting/direct/filter_light_visibility"),
        ShaderTarget::cs_entry(
            "temporal_direct",
            "lighting/direct/mega_filter",
            "cs_direct",
        ),
        ShaderTarget::cs_entry(
            "spatial_direct",
            "lighting/direct/mega_filter",
            "cs_direct_spatial",
        ),
        ShaderTarget::cs_entry(
            "mega_generate",
            "lighting/direct/lighting_direct",
            "cs_generate",
        ),
        ShaderTarget::cs_entry(
            "mega_visibility",
            "lighting/direct/lighting_direct",
            "cs_visibility",
        ),
        ShaderTarget::cs_entry(
            "lighting_global",
            "lighting/direct/lighting_direct",
            "cs_main",
        )
        .define("NO_LOCAL_LIGHTS", "1"),
        ShaderTarget::cs("lighting/direct/lighting_direct"),
        // Ray-query shaders (instantiated only when ray queries are supported).
        ShaderTarget::cs_entry(
            "wc_place_rt",
            "lighting/world_cache/world_cache_trace",
            "cs_place",
        )
        .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry(
            "wc_fixed_place_rt",
            "lighting/world_cache/world_cache_trace",
            "cs_place",
        )
        .define("FIXED_OPAQUE_SURFACES", "1")
        .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry(
            "wc_no_vm_place_rt",
            "lighting/world_cache/world_cache_trace",
            "cs_place",
        )
        .define("NO_INTERPRETED_MATERIALS", "1")
        .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry(
            "wc_direct_rt",
            "lighting/world_cache/world_cache_trace",
            "cs_direct",
        )
        .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry(
            "rc_trace_rays",
            "lighting/radiance/radiance_trace_rays",
            "cs_trace_rays",
        ),
        ShaderTarget::cs_entry(
            "rc_fixed_trace_rays",
            "lighting/radiance/radiance_trace_rays",
            "cs_trace_rays",
        )
        .define("FIXED_OPAQUE_SURFACES", "1"),
        ShaderTarget::cs_entry(
            "rc_no_vm_trace_rays",
            "lighting/radiance/radiance_trace_rays",
            "cs_trace_rays",
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "rc_decode_hits",
            "lighting/radiance/radiance_decode_hits",
            "cs_decode_hits",
        ),
        ShaderTarget::cs_entry(
            "rc_no_vm_decode_hits",
            "lighting/radiance/radiance_decode_hits",
            "cs_decode_hits",
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "rc_shade_hits",
            "lighting/radiance/radiance_shade_hits",
            "cs_shade_hits",
        ),
        ShaderTarget::cs_entry(
            "field_trace_rays",
            "lighting/radiance/radiance_trace_rays",
            "cs_trace_rays",
        )
        .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry(
            "field_fixed_trace_rays",
            "lighting/radiance/radiance_trace_rays",
            "cs_trace_rays",
        )
        .define("IRRADIANCE_FIELD", "1")
        .define("FIXED_OPAQUE_SURFACES", "1"),
        ShaderTarget::cs_entry(
            "field_no_vm_trace_rays",
            "lighting/radiance/radiance_trace_rays",
            "cs_trace_rays",
        )
        .define("IRRADIANCE_FIELD", "1")
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "field_decode_hits",
            "lighting/radiance/radiance_decode_hits",
            "cs_decode_hits",
        )
        .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry(
            "field_no_vm_decode_hits",
            "lighting/radiance/radiance_decode_hits",
            "cs_decode_hits",
        )
        .define("IRRADIANCE_FIELD", "1")
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "field_shade_hits",
            "lighting/radiance/radiance_shade_hits",
            "cs_shade_hits",
        )
        .define("IRRADIANCE_FIELD", "1"),
        ShaderTarget::cs_entry(
            "mega_visibility_rt",
            "lighting/direct/lighting_direct",
            "cs_visibility",
        )
        .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry(
            "mega_visibility_fixed_rt",
            "lighting/direct/lighting_direct",
            "cs_visibility",
        )
        .define("FIXED_OPAQUE_SURFACES", "1")
        .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry(
            "mega_visibility_no_vm_rt",
            "lighting/direct/lighting_direct",
            "cs_visibility",
        )
        .define("NO_INTERPRETED_MATERIALS", "1")
        .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry(
            "mega_visibility_screen_rt",
            "lighting/direct/lighting_direct",
            "cs_visibility",
        )
        .define("MEGA_SCREEN_FIRST", "1")
        .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry("lighting_rt", "lighting/direct/lighting_direct", "cs_main")
            .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry("gi_bin_count", "lighting/gi/gi_bin_rays", "cs_bin_count"),
        ShaderTarget::cs_entry("gi_bin_prefix", "lighting/gi/gi_bin_rays", "cs_bin_prefix"),
        ShaderTarget::cs_entry(
            "gi_bin_scatter",
            "lighting/gi/gi_bin_rays",
            "cs_bin_scatter",
        ),
        ShaderTarget::cs_entry("gi_eval_far", "lighting/gi/gi_eval_far", "cs_eval_far"),
        ShaderTarget::cs_entry(
            "gi_trace_primary",
            "lighting/gi/gi_trace_rays",
            "cs_trace_primary",
        ),
        ShaderTarget::cs_entry(
            "gi_trace_primary_fixed",
            "lighting/gi/gi_trace_rays",
            "cs_trace_primary",
        )
        .define("FIXED_OPAQUE_SURFACES", "1"),
        ShaderTarget::cs_entry(
            "gi_trace_primary_no_vm",
            "lighting/gi/gi_trace_rays",
            "cs_trace_primary",
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "gi_trace_resume",
            "lighting/gi/gi_trace_rays",
            "cs_trace_resume",
        ),
        ShaderTarget::cs_entry(
            "gi_trace_resume_fixed",
            "lighting/gi/gi_trace_rays",
            "cs_trace_resume",
        )
        .define("FIXED_OPAQUE_SURFACES", "1"),
        ShaderTarget::cs_entry(
            "gi_trace_resume_no_vm",
            "lighting/gi/gi_trace_rays",
            "cs_trace_resume",
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "gi_trace_bounce",
            "lighting/gi/gi_trace_rays",
            "cs_trace_bounce",
        ),
        ShaderTarget::cs_entry(
            "gi_trace_bounce_fixed",
            "lighting/gi/gi_trace_rays",
            "cs_trace_bounce",
        )
        .define("FIXED_OPAQUE_SURFACES", "1"),
        ShaderTarget::cs_entry(
            "gi_trace_bounce_no_vm",
            "lighting/gi/gi_trace_rays",
            "cs_trace_bounce",
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "gi_decode_hits",
            "lighting/gi/gi_decode_hits",
            "cs_decode_hits",
        ),
        ShaderTarget::cs_entry(
            "gi_decode_hits_no_vm",
            "lighting/gi/gi_decode_hits",
            "cs_decode_hits",
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry("gi_rt", "lighting/gi/gi", "cs_trace")
            .define("USE_RAY_QUERY", "1")
            .define("RAY_NO_SHADOW_RAY", "1")
            .define("PROBE_FAST_MATERIAL", "1"),
        ShaderTarget::cs_entry("gi_fixed_rt", "lighting/gi/gi", "cs_trace")
            .define("FIXED_OPAQUE_SURFACES", "1")
            .define("USE_RAY_QUERY", "1")
            .define("RAY_NO_SHADOW_RAY", "1")
            .define("PROBE_FAST_MATERIAL", "1"),
        ShaderTarget::cs_entry("gi_shade_rt", "lighting/gi/gi_shade_hits", "cs_shade"),
    ];
    compile_crate_shaders(&targets);
}
