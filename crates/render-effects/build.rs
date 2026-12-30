use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs_entry("pcg_points", "effects/particles", "cs_points"),
        ShaderTarget::cs_entry("particle_splat", "effects/particles", "cs_splat"),
        ShaderTarget::cs_entry("particle_resolve", "effects/particles", "cs_resolve"),
        ShaderTarget::cs("effects/reflections"),
        ShaderTarget::cs_entry("restir_reflections", "effects/reflections", "cs_resampled"),
        ShaderTarget::cs_entry("reflections_classify", "effects/reflections", "cs_classify"),
        ShaderTarget::cs("effects/transmission"),
        ShaderTarget::cs_entry(
            "transmission_classify",
            "effects/transmission",
            "cs_classify",
        ),
        ShaderTarget::cs_entry(
            "reflections_composite",
            "effects/reflections",
            "cs_composite",
        ),
        ShaderTarget::cs("effects/sky_effects"),
        ShaderTarget::cs_entry(
            "reflections_rt_trace",
            "effects/reflections_rt_trace",
            "cs_trace",
        ),
        ShaderTarget::cs_entry(
            "reflections_rt_trace_no_vm",
            "effects/reflections_rt_trace",
            "cs_trace",
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "reflections_rt_trace_fixed",
            "effects/reflections_rt_trace",
            "cs_trace",
        )
        .define("FIXED_OPAQUE_SURFACES", "1"),
        ShaderTarget::cs_entry(
            "restir_reflections_rt_trace",
            "effects/reflections_rt_trace",
            "cs_trace_resampled",
        ),
        ShaderTarget::cs_entry(
            "restir_reflections_rt_trace_no_vm",
            "effects/reflections_rt_trace",
            "cs_trace_resampled",
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "restir_reflections_rt_trace_fixed",
            "effects/reflections_rt_trace",
            "cs_trace_resampled",
        )
        .define("FIXED_OPAQUE_SURFACES", "1"),
        ShaderTarget::cs_entry(
            "reflections_rt_shade",
            "effects/reflections_rt_shade",
            "cs_shade",
        ),
        ShaderTarget::cs_entry(
            "reflections_rt_shade_no_vm",
            "effects/reflections_rt_shade",
            "cs_shade",
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "reflections_rt_shade_fixed",
            "effects/reflections_rt_shade",
            "cs_shade",
        )
        .define("FIXED_OPAQUE_SURFACES", "1")
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry("transmission_rt", "effects/transmission", "cs_compacted")
            .define("USE_RAY_QUERY", "1"),
        ShaderTarget::cs_entry(
            "transmission_rt_no_vm",
            "effects/transmission",
            "cs_compacted",
        )
        .define("USE_RAY_QUERY", "1")
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::cs_entry(
            "transmission_rt_fixed",
            "effects/transmission",
            "cs_compacted",
        )
        .define("USE_RAY_QUERY", "1")
        .define("FIXED_OPAQUE_SURFACES", "1")
        .define("NO_INTERPRETED_MATERIALS", "1"),
        // UE6 Niagara GPU VFX Compute & Hardware HDR Rasterization
        ShaderTarget::cs_entry("niagara_reset", "effects/niagara_sim", "cs_reset"),
        ShaderTarget::cs_entry("niagara_spawn", "effects/niagara_sim", "cs_spawn"),
        ShaderTarget::cs_entry(
            "niagara_clear_indirect",
            "effects/niagara_sim",
            "cs_clear_indirect",
        ),
        ShaderTarget::cs_entry(
            "niagara_finalize_sim_args",
            "effects/niagara_sim",
            "cs_finalize_sim_args",
        ),
        ShaderTarget::cs_entry("niagara_simulate", "effects/niagara_sim", "cs_simulate"),
        ShaderTarget::cs_entry(
            "niagara_alpha_prefix",
            "effects/niagara_sim",
            "cs_alpha_prefix",
        ),
        ShaderTarget::cs_entry(
            "niagara_alpha_scatter",
            "effects/niagara_sim",
            "cs_alpha_scatter",
        ),
        ShaderTarget::raster(
            "NIAGARA_SPRITE_VERT",
            "effects/niagara_render",
            "vs_sprite",
            "vertex",
            "niagara_sprite.vert",
            &[],
        ),
        ShaderTarget::raster(
            "NIAGARA_SPRITE_FRAG",
            "effects/niagara_render",
            "fs_sprite",
            "fragment",
            "niagara_sprite.frag",
            &[],
        ),
        ShaderTarget::raster(
            "NIAGARA_RIBBON_VERT",
            "effects/niagara_render",
            "vs_ribbon",
            "vertex",
            "niagara_ribbon.vert",
            &[],
        ),
        ShaderTarget::raster(
            "NIAGARA_RIBBON_FRAG",
            "effects/niagara_render",
            "fs_ribbon",
            "fragment",
            "niagara_ribbon.frag",
            &[],
        ),
    ];
    compile_crate_shaders(&targets);
}
