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
                "raytracing/ray_scene_update",
                "cs_patch_slots",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "ray_scene_clear",
                "raytracing/ray_scene_update",
                "cs_clear_slots",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "ray_scene_compact",
                "raytracing/ray_scene_update",
                "cs_compact_tlas",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "ray_scene_ptlas_emit",
                "raytracing/ray_scene_update",
                "cs_ptlas_emit",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "clas_clear_pages",
                "raytracing/clas_page_build",
                "cs_clas_clear_pages",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "clas_prepare",
                "raytracing/clas_page_build",
                "cs_clas_prepare",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "clas_prepare_templates",
                "raytracing/clas_page_build",
                "cs_clas_prepare_templates",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "clas_plan_move",
                "raytracing/clas_page_build",
                "cs_clas_plan_move",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "blas_select",
                "raytracing/ray_blas_assemble",
                "cs_blas_select",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "blas_plan_move",
                "raytracing/ray_blas_assemble",
                "cs_blas_plan_move",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "deform_select",
                "raytracing/ray_mega_deform",
                "cs_deform_select",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "deform_skin",
                "raytracing/ray_mega_deform",
                "cs_deform_skin",
            ),
            engine_shader_build::ShaderTarget::cs_entry(
                "deform_publish",
                "raytracing/ray_mega_deform",
                "cs_deform_publish",
            ),
            engine_shader_build::ShaderTarget::cs("core/reset_indirect"),
        ]);
    });
}
