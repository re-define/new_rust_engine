use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs_entry("pcg_points", "particles", "cs_points"),
        ShaderTarget::cs_entry("particle_splat", "particles", "cs_splat"),
        ShaderTarget::cs_entry("particle_resolve", "particles", "cs_resolve"),
        ShaderTarget::cs("reflections"),
        ShaderTarget::cs_entry("restir_reflections", "reflections", "cs_resampled"),
        ShaderTarget::cs("transmission"),
        ShaderTarget::cs_entry("reflections_composite", "reflections", "cs_composite"),
        ShaderTarget::cs("sky_effects"),
        ShaderTarget::cs("reflections_rt"),
        ShaderTarget::cs_entry("restir_reflections_rt", "reflections_rt", "cs_resampled"),
        ShaderTarget::cs("transmission_rt"),
    ];
    compile_crate_shaders(&targets);
}
