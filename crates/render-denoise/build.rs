use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs("denoise/denoise_atrous"),
        ShaderTarget::cs_entry("temporal_shadow", "denoise/temporal", "cs_shadow"),
        ShaderTarget::cs_entry("temporal_specular", "denoise/temporal", "cs_specular"),
    ];
    compile_crate_shaders(&targets);
}
