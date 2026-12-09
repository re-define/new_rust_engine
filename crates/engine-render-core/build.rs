use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shader_dir = manifest_dir.join("../../shaders");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed={}", shader_dir.display());

    let compiler = env::var_os("SLANGC").unwrap_or_else(|| "slangc".into());
    let targets = [
        ("GEOMETRY_VIS_VERT", "geometry_vis.slang", "vs_main", "vertex", "geometry_vis.vert.spv"),
        ("GEOMETRY_VIS_FRAG", "geometry_vis.slang", "fs_main", "fragment", "geometry_vis.frag.spv"),
        ("CLUSTER_INSTANCES_COMP", "cluster_instances.slang", "cs_main", "compute", "cluster_instances.comp.spv"),
        ("CLUSTER_BVH_COMP", "cluster_bvh.slang", "cs_main", "compute", "cluster_bvh.comp.spv"),
        ("CLUSTER_OCCLUSION_COMP", "cluster_occlusion.slang", "cs_main", "compute", "cluster_occlusion.comp.spv"),
        ("CLUSTER_MESH_MESH", "cluster_mesh.slang", "ms_main", "mesh", "cluster_mesh.mesh.spv"),
        ("BRICK_MESH_MESH", "brick_mesh.slang", "ms_main", "mesh", "brick_mesh.mesh.spv"),
        ("BRICK_FRAG_FRAG", "brick_frag.slang", "fs_main", "fragment", "brick_frag.frag.spv"),
        ("CLUSTER_SHADOW_MESH", "cluster_shadow_mesh.slang", "ms_main", "mesh", "cluster_shadow.mesh.spv"),
        ("CULL_FRUSTUM_COMP", "cull_frustum.slang", "cs_main", "compute", "cull_frustum.comp.spv"),
        ("HIZ_BUILD_COMP", "hiz_build.slang", "cs_main", "compute", "hiz_build.comp.spv"),
        ("VSM_MARK_COMP", "vsm_mark.slang", "cs_main", "compute", "vsm_mark.comp.spv"),
        ("VSM_ALLOCATE_COMP", "vsm_allocate.slang", "cs_main", "compute", "vsm_allocate.comp.spv"),
        ("VSM_POPULATE_COMP", "vsm_populate.slang", "cs_main", "compute", "vsm_populate.comp.spv"),
        ("SHADOW_DEPTH_VERT", "shadow_depth.slang", "vs_main", "vertex", "shadow_depth.vert.spv"),
        ("SHADOW_MASK_COMP", "shadow_mask.slang", "cs_main", "compute", "shadow_mask.comp.spv"),
        ("LIGHTING_DIRECT_COMP", "lighting_direct.slang", "cs_main", "compute", "lighting_direct.comp.spv"),
        ("DENOISE_ATROUS_COMP", "denoise_atrous.slang", "cs_main", "compute", "denoise_atrous.comp.spv"),
        ("SKY_EFFECTS_COMP", "sky_effects.slang", "cs_main", "compute", "sky_effects.comp.spv"),
        ("POST_TAA_ACES_COMP", "post_taa_aces.slang", "cs_main", "compute", "post_taa_aces.comp.spv"),
    ];

    let mut code = String::new();
    for (const_name, file, entry, stage, out_name) in targets {
        let src = shader_dir.join(file);
        println!("cargo:rerun-if-changed={}", src.display());
        let dst = out_dir.join(out_name);
        let status = Command::new(&compiler)
            .arg(&src)
            .arg("-I")
            .arg(&shader_dir)
            .arg("-target")
            .arg("spirv")
            .arg("-profile")
            .arg("spirv_1_6")
            .arg("-matrix-layout-column-major")
            .arg("-fvk-use-scalar-layout")
            .arg("-entry")
            .arg(entry)
            .arg("-stage")
            .arg(stage)
            .arg("-o")
            .arg(&dst)
            .status()
            .expect("invoke slangc");
        assert!(status.success(), "slangc failed on {file}:{entry}");
        let escaped = dst.display().to_string().replace('\\', "\\\\");
        code.push_str(&format!(
            "pub const {const_name}: &[u8] = include_bytes!(\"{escaped}\");\n"
        ));
    }
    fs::write(out_dir.join("compiled_shaders.rs"), code).unwrap();
}
