use engine_shader_build::{ShaderTarget, compile_crate_shaders};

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
        ShaderTarget::raster(
            "CLUSTER_SHADOW_MESH",
            "shadow/cluster_shadow_mesh",
            "ms_main",
            "mesh",
            "cluster_shadow.mesh",
            &[],
        ),
        ShaderTarget::raster(
            "BRICK_SHADOW_MESH",
            "shadow/brick_shadow_mesh",
            "ms_main",
            "mesh",
            "brick_shadow.mesh",
            &[],
        ),
        ShaderTarget::raster(
            "BRICK_SHADOW_FRAG",
            "shadow/brick_shadow_frag",
            "fs_main",
            "fragment",
            "brick_shadow.frag",
            &[0, 1, 2, 3, 4, 5],
        ),
        ShaderTarget::raster(
            "FAR_COVERAGE_FRAG",
            "shadow/vsm_raster",
            "fs_far",
            "fragment",
            "far_coverage.frag",
            &[],
        ),
        ShaderTarget::raster(
            "FAR_COVERAGE_NO_VM_FRAG",
            "shadow/vsm_raster",
            "fs_far",
            "fragment",
            "far_coverage_no_vm.frag",
            &[],
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::raster(
            "VSM_RASTER_FRAG",
            "shadow/vsm_raster",
            "fs_main",
            "fragment",
            "vsm_raster.frag",
            &[],
        ),
        ShaderTarget::raster(
            "VSM_RASTER_NO_VM_FRAG",
            "shadow/vsm_raster",
            "fs_main",
            "fragment",
            "vsm_raster_no_vm.frag",
            &[],
        )
        .define("NO_INTERPRETED_MATERIALS", "1"),
        ShaderTarget::raster(
            "VSM_BRICK_FRAG",
            "shadow/brick_shadow_frag",
            "fs_vsm",
            "fragment",
            "vsm_brick.frag",
            &[0, 1, 2, 3, 4, 5],
        ),
        ShaderTarget::raster(
            "SHADOW_DEPTH_VERT",
            "shadow/shadow_depth",
            "vs_main",
            "vertex",
            "shadow_depth.vert",
            &[],
        ),
    ];
    compile_crate_shaders(&targets);
}
