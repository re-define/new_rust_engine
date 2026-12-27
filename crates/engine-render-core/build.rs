use std::env;
use std::fs;
use std::path::PathBuf;

use engine_gpu_abi as layout;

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

        // Core owns the persistent GPU-driven TLAS patch/clear/compact shaders, Per-Page CLAS /
        // Cluster-BLAS / Deformed MegaGeometry kernels; feature passes live in `render-*` crates.
        engine_shader_build::compile_crate_shaders_with_struct_checks(&[
            engine_shader_build::ShaderTarget::cs_entry(
                "ray_scene_patch",
                "ray_scene_update",
                "cs_patch_slots",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "ray_scene_clear",
                "ray_scene_update",
                "cs_clear_slots",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "ray_scene_compact",
                "ray_scene_update",
                "cs_compact_tlas",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "ray_scene_ptlas_emit",
                "ray_scene_update",
                "cs_ptlas_emit",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "clas_clear_pages",
                "clas_page_build",
                "cs_clas_clear_pages",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "clas_prepare",
                "clas_page_build",
                "cs_clas_prepare",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "clas_prepare_templates",
                "clas_page_build",
                "cs_clas_prepare_templates",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "clas_plan_move",
                "clas_page_build",
                "cs_clas_plan_move",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "blas_select",
                "ray_blas_assemble",
                "cs_blas_select",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "blas_plan_move",
                "ray_blas_assemble",
                "cs_blas_plan_move",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "deform_select",
                "ray_mega_deform",
                "cs_deform_select",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "deform_skin",
                "ray_mega_deform",
                "cs_deform_skin",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "deform_publish",
                "ray_mega_deform",
                "cs_deform_publish",
            ),
            engine_shader_build::ShaderTarget::cs("reset_indirect"),
        ]);
    });
}
