use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs_entry("reconstruction_guides", "post/reconstruction", "cs_main"),
        ShaderTarget::cs_entry("auto_exposure_hist", "post/auto_exposure", "cs_histogram"),
        ShaderTarget::cs_entry("auto_exposure_adapt", "post/auto_exposure", "cs_adapt"),
        ShaderTarget::cs_entry("bloom_prefilter", "post/bloom_pass", "cs_prefilter_down"),
        ShaderTarget::cs_entry("bloom_down", "post/bloom_pass", "cs_downsample"),
        ShaderTarget::cs_entry("bloom_up", "post/bloom_pass", "cs_upsample"),
        ShaderTarget::cs_entry("post_taa_aces", "post/post_taa_aces", "cs_taa")
            .output_stem("post_taa"),
        ShaderTarget::cs_entry("post_tonemap", "post/post_taa_aces", "cs_tonemap"),
        ShaderTarget::cs_entry("debug_view", "post/debug_view", "cs_main"),
        ShaderTarget::cs_entry("hud", "post/hud", "cs_main"),
    ];
    compile_crate_shaders(&targets);
}
