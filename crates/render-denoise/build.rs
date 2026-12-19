use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs("denoise_atrous"),
        ShaderTarget::cs_entry("temporal_shadow", "temporal", "cs_shadow"),
        ShaderTarget::cs_entry("temporal_specular", "temporal", "cs_specular"),
    ];
    compile_crate_shaders(&targets);
}
