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
        ShaderTarget::cs_entry("transmission_rt", "transmission_rt", "cs_compacted"),
    ];
    compile_crate_shaders(&targets);
}
