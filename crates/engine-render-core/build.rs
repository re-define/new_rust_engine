use std::env;
use std::fs;
use std::path::PathBuf;

#[path = "src/layout.rs"]
#[allow(dead_code)]
mod layout;

#[path = "src/lighting_luts/blue_noise.rs"]
mod blue_noise;

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=src/lighting_luts/blue_noise.rs");

    std::thread::scope(|scope| {
        scope.spawn(|| {
            // Changing a shader should not re-bake millions of noise ranks.
            let atlas = out_dir.join("stbn.rgba8");
            let stamp = out_dir.join("stbn.source");
            let key = format!(
                "{}x{}:{}",
                layout::NOISE_TILE_SIDE,
                layout::NOISE_FRAMES_PER_ROW,
                include_str!("src/lighting_luts/blue_noise.rs")
            );
            let size = 4 * u64::from(layout::NOISE_ATLAS_SIDE).pow(2);
            if fs::metadata(&atlas).is_ok_and(|m| m.len() == size)
                && fs::read_to_string(&stamp).is_ok_and(|s| s == key)
            {
                return;
            }
            fs::write(atlas, blue_noise::bake()).expect("write sampling atlas");
            fs::write(stamp, key).expect("write sampling source stamp");
        });

        // Core only owns the shared ray-scene vertex skinning shader; every other
        // shader belongs to its owning `render-*` crate.
        engine_shader_build::compile_crate_shaders(&[engine_shader_build::ShaderTarget::cs(
            "ray_skin",
        )]);
    });
}
