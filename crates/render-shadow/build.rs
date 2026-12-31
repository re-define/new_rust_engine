use engine_shader_build::{ShaderStage, ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs_entry("vsm_check", "shadow/cluster_shadow_cull", "cs_check"),
        ShaderTarget::cs_entry("vsm_indexed", "shadow/shadow_indexed", "cs_main"),
        ShaderTarget::cs_entry("vsm_seed", "shadow/shadow_nodes", "cs_seed"),
        ShaderTarget::cs_entry("vsm_nodes", "shadow/shadow_nodes", "cs_nodes"),
        ShaderTarget::cs_entry("vsm_retry", "shadow/cluster_shadow_cull", "cs_retry"),
        ShaderTarget::cs_entry("vsm_cull", "shadow/cluster_shadow_cull", "cs_main"),
        ShaderTarget::cs_entry("vsm_clear", "shadow/vsm_populate", "cs_clear"),
        ShaderTarget::cs("shadow/vsm_invalidate"),
        ShaderTarget::cs("shadow/vsm_mark"),
        ShaderTarget::cs("shadow/vsm_allocate"),
        ShaderTarget::cs("shadow/vsm_populate"),
        ShaderTarget::cs("shadow/shadow_mask"),
        ShaderTarget::cs("shadow/ray_shadow"),
        ShaderTarget::cs_entry("ray_shadow_fixed", "shadow/ray_shadow", "cs_main")
            .define("FIXED_OPAQUE_SURFACES", "1"),
        ShaderTarget::cs_entry("ray_shadow_no_vm", "shadow/ray_shadow", "cs_main")
            .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::new(
            "cluster_shadow",
            "shadow/cluster_shadow_mesh",
            "ms_main",
            ShaderStage::Mesh,
            &[],
        ),
        ShaderTarget::new(
            "brick_shadow",
            "shadow/brick_shadow_mesh",
            "ms_main",
            ShaderStage::Mesh,
            &[],
        ),
        ShaderTarget::new(
            "brick_shadow",
            "shadow/brick_shadow_frag",
            "fs_main",
            ShaderStage::Fragment,
            &[0, 1, 2, 3, 4, 5],
        ),
        ShaderTarget::new(
            "far_coverage",
            "shadow/vsm_raster",
            "fs_far",
            ShaderStage::Fragment,
            &[],
        ),
        ShaderTarget::new(
            "far_coverage_no_vm",
            "shadow/vsm_raster",
            "fs_far",
            ShaderStage::Fragment,
            &[],
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::new(
            "vsm_raster",
            "shadow/vsm_raster",
            "fs_main",
            ShaderStage::Fragment,
            &[],
        ),
        ShaderTarget::new(
            "vsm_raster_no_vm",
            "shadow/vsm_raster",
            "fs_main",
            ShaderStage::Fragment,
            &[],
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::new(
            "vsm_brick",
            "shadow/brick_shadow_frag",
            "fs_vsm",
            ShaderStage::Fragment,
            &[0, 1, 2, 3, 4, 5],
        ),
        ShaderTarget::new(
            "shadow_depth",
            "shadow/shadow_depth",
            "vs_main",
            ShaderStage::Vertex,
            &[],
        ),
    ];
    compile_crate_shaders(&targets);
}
