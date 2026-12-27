use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs_entry("pcg_points", "particles", "cs_points"),
        ShaderTarget::cs_entry("particle_splat", "particles", "cs_splat"),
        ShaderTarget::cs_entry("particle_resolve", "particles", "cs_resolve"),
        ShaderTarget::cs("reflections"),
        ShaderTarget::cs_entry("restir_reflections", "reflections", "cs_resampled"),
        ShaderTarget::cs_entry("reflections_classify", "reflections", "cs_classify"),
        ShaderTarget::cs("transmission"),
        ShaderTarget::cs_entry("transmission_classify", "transmission", "cs_classify"),
        ShaderTarget::cs_entry("reflections_composite", "reflections", "cs_composite"),
        ShaderTarget::cs("sky_effects"),
        ShaderTarget::cs_entry("reflections_rt_trace", "reflections_rt_trace", "cs_trace"),
        ShaderTarget::cs_entry(
            "restir_reflections_rt_trace",
            "reflections_rt_trace",
            "cs_trace_resampled",
        ),
        ShaderTarget::cs_entry("reflections_rt_shade", "reflections_rt_shade", "cs_shade"),
        ShaderTarget::cs_entry("transmission_rt", "transmission", "cs_compacted")
            .define("USE_RAY_QUERY", "1"),
        // UE6 Niagara GPU VFX Compute & Hardware HDR Rasterization
        ShaderTarget::cs_entry("niagara_reset", "niagara_sim", "cs_reset"),
        ShaderTarget::cs_entry("niagara_spawn", "niagara_sim", "cs_spawn"),
        ShaderTarget::cs_entry("niagara_clear_indirect", "niagara_sim", "cs_clear_indirect"),
        ShaderTarget::cs_entry(
            "niagara_finalize_sim_args",
            "niagara_sim",
            "cs_finalize_sim_args",
        ),
        ShaderTarget::cs_entry("niagara_simulate", "niagara_sim", "cs_simulate"),
        ShaderTarget::cs_entry("niagara_alpha_prefix", "niagara_sim", "cs_alpha_prefix"),
        ShaderTarget::cs_entry("niagara_alpha_scatter", "niagara_sim", "cs_alpha_scatter"),
        ShaderTarget::raster(
            "NIAGARA_SPRITE_VERT",
            "niagara_render",
            "vs_sprite",
            "vertex",
            "niagara_sprite.vert",
            &[],
        ),
        ShaderTarget::raster(
            "NIAGARA_SPRITE_FRAG",
            "niagara_render",
            "fs_sprite",
            "fragment",
            "niagara_sprite.frag",
            &[],
        ),
        ShaderTarget::raster(
            "NIAGARA_RIBBON_VERT",
            "niagara_render",
            "vs_ribbon",
            "vertex",
            "niagara_ribbon.vert",
            &[],
        ),
        ShaderTarget::raster(
            "NIAGARA_RIBBON_FRAG",
            "niagara_render",
            "fs_ribbon",
            "fragment",
            "niagara_ribbon.frag",
            &[],
        ),
    ];
    compile_crate_shaders(&targets);
}
